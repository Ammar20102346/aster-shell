//! Unix-socket JSON Lines IPC server for `aster-shell`.
//!
//! Security posture: socket in the user's private runtime dir with mode 0600,
//! `SO_PEERCRED` UID check, 1 MiB line cap, bounded connections, request
//! timeouts, bounded event queues (slow subscribers disconnected) and a
//! method allowlist handled by the controller (there is no shell/exec method).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aster_core::CancelToken;
use aster_core::ipc::{
    ErrorCode, EventMessage, IpcError, MAX_REQUEST_LINE_BYTES, PROTOCOL_VERSION, Request, RequestId,
    Response,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, Semaphore};

use crate::controller::{BroadcastEvent, ControllerMsg};

const MAX_CONNECTIONS: usize = 64;
const REQUEST_REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
pub enum IpcServerError {
    #[error("another aster-shell instance is already listening on {0}")]
    AlreadyRunning(PathBuf),
    #[error("I/O error creating IPC socket {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl IpcServerError {
    fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub struct IpcServerHandle {
    pub socket_path: PathBuf,
    pub join: tokio::task::JoinHandle<()>,
}

impl IpcServerHandle {
    pub async fn wait(self) {
        let _ = self.join.await;
    }
}

struct SocketGuard {
    path: PathBuf,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Bind the IPC socket and start the accept loop. Fails if another live
/// listener owns the socket; removes a stale socket file otherwise.
pub fn start_ipc_server(
    socket_path: PathBuf,
    command_tx: mpsc::Sender<ControllerMsg>,
    events_tx: broadcast::Sender<BroadcastEvent>,
    cancel: CancelToken,
) -> Result<IpcServerHandle, IpcServerError> {
    let parent = socket_path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| IpcServerError::io(parent, e))?;
    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));

    if socket_path.exists() {
        match std::os::unix::net::UnixStream::connect(&socket_path) {
            Ok(_) => return Err(IpcServerError::AlreadyRunning(socket_path)),
            Err(_) => {
                // Stale socket (or non-socket file): remove before binding.
                fs::remove_file(&socket_path).map_err(|e| IpcServerError::io(&socket_path, e))?;
            }
        }
    }
    let listener = UnixListener::bind(&socket_path).map_err(|e| IpcServerError::io(&socket_path, e))?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| IpcServerError::io(&socket_path, e))?;

    let guard = Arc::new(SocketGuard {
        path: socket_path.clone(),
    });
    let path_for_task = socket_path.clone();
    let join = tokio::spawn(async move {
        let _guard = guard;
        let semaphore = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let accepted = tokio::select! {
                _ = cancel.cancelled() => break,
                res = listener.accept() => res,
            };
            let (stream, _addr) = match accepted {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::warn!(target: "ipc", error = %err, socket = %path_for_task.display(), "IPC accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            };
            // Reject peers from another UID before reading any request.
            match peer_uid(&stream) {
                Ok(uid) if uid == unsafe { libc::getuid() } => {}
                Ok(uid) => {
                    tracing::warn!(target: "ipc", uid, "rejected IPC connection from different UID");
                    drop(stream);
                    continue;
                }
                Err(err) => {
                    tracing::warn!(target: "ipc", error = %err, "could not query IPC peer credentials");
                    drop(stream);
                    continue;
                }
            }
            let permit = tokio::select! {
                _ = cancel.cancelled() => break,
                permit = semaphore.clone().acquire_owned() => match permit {
                    Ok(p) => p,
                    Err(_) => break,
                },
            };
            let command_tx = command_tx.clone();
            let events_tx = events_tx.clone();
            let conn_cancel = cancel.child();
            tokio::spawn(async move {
                let _permit = permit;
                if let Err(err) = handle_connection(stream, command_tx, events_tx, conn_cancel).await {
                    tracing::debug!(target: "ipc", error = %err, "IPC connection closed with error");
                }
            });
        }
        tracing::info!(target: "ipc", socket = %path_for_task.display(), "IPC server stopped");
    });

    Ok(IpcServerHandle { socket_path, join })
}

fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    let cred = stream.peer_cred()?;
    Ok(cred.uid())
}

enum ReadLineError {
    TooLong,
    Io(std::io::Error),
}

/// Read one newline-terminated UTF-8 line with a hard byte bound.
async fn read_line_bounded<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ReadLineError> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(ReadLineError::Io)?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
            if buf.len() + pos > max_bytes {
                return Err(ReadLineError::TooLong);
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            return Err(ReadLineError::TooLong);
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

async fn write_json_line<W: tokio::io::AsyncWrite + Unpin>(stream: &mut W, value: &impl serde::Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_string(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(line.as_bytes()))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "IPC write timed out"))??;
    Ok(())
}

async fn handle_connection(
    stream: UnixStream,
    command_tx: mpsc::Sender<ControllerMsg>,
    events_tx: broadcast::Sender<BroadcastEvent>,
    cancel: CancelToken,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    loop {
        let line = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            line = read_line_bounded(&mut reader, MAX_REQUEST_LINE_BYTES) => line,
        };
        let line = match line {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(()),
            Err(ReadLineError::TooLong) => {
                let response = Response::err(
                    RequestId::Num(0),
                    IpcError::new(
                        ErrorCode::BadRequest,
                        format!("request line exceeds {MAX_REQUEST_LINE_BYTES} bytes"),
                    ),
                );
                let _ = write_json_line(&mut write_half, &response).await;
                return Ok(());
            }
            Err(ReadLineError::Io(err)) => return Err(err),
        };
        if line.trim().is_empty() {
            continue;
        }
        let request: Request = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(err) => {
                let response = Response::err(
                    RequestId::Num(0),
                    IpcError::new(ErrorCode::BadRequest, format!("invalid JSON request: {err}")),
                );
                let _ = write_json_line(&mut write_half, &response).await;
                continue;
            }
        };

        // Version negotiation
        match request.v {
            Some(v) if v == PROTOCOL_VERSION => {}
            Some(v) => {
                let response = Response::err(
                    request.id.clone(),
                    IpcError::new(
                        ErrorCode::UnsupportedVersion,
                        format!("unsupported protocol version {v}; supported: [{PROTOCOL_VERSION}]"),
                    )
                    .with_details(serde_json::json!({ "supported": [PROTOCOL_VERSION] })),
                );
                let _ = write_json_line(&mut write_half, &response).await;
                continue;
            }
            None => {
                let response = Response::err(
                    request.id.clone(),
                    IpcError::new(
                        ErrorCode::BadRequest,
                        format!("missing protocol version field `v` (expected {PROTOCOL_VERSION})"),
                    ),
                );
                let _ = write_json_line(&mut write_half, &response).await;
                continue;
            }
        }

        if request.method == "events.subscribe" {
            return handle_subscription(request, &events_tx, &mut write_half, &cancel).await;
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        let msg = ControllerMsg::Ipc {
            method: request.method.clone(),
            params: request.params.clone(),
            reply: reply_tx,
        };
        if command_tx.send(msg).await.is_err() {
            let response = Response::err(
                request.id.clone(),
                IpcError::new(
                    ErrorCode::ServiceUnavailable,
                    "controller is not accepting requests",
                ),
            );
            let _ = write_json_line(&mut write_half, &response).await;
            return Ok(());
        }
        let response = match tokio::time::timeout(REQUEST_REPLY_TIMEOUT, reply_rx).await {
            Ok(Ok(Ok(result))) => Response::ok(request.id.clone(), result),
            Ok(Ok(Err(error))) => Response::err(request.id.clone(), error),
            Ok(Err(_)) => Response::err(
                request.id.clone(),
                IpcError::new(ErrorCode::ServiceUnavailable, "controller dropped the request"),
            ),
            Err(_) => Response::err(
                request.id.clone(),
                IpcError::new(
                    ErrorCode::Timeout,
                    format!(
                        "request timed out after {} ms",
                        REQUEST_REPLY_TIMEOUT.as_millis()
                    ),
                ),
            ),
        };
        write_json_line(&mut write_half, &response).await?;
    }
}

async fn handle_subscription(
    request: Request,
    events_tx: &broadcast::Sender<BroadcastEvent>,
    write_half: &mut tokio::net::unix::OwnedWriteHalf,
    cancel: &CancelToken,
) -> std::io::Result<()> {
    let types: Vec<String> = match request.params.get("types") {
        Some(serde_json::Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => {
                        let response = Response::err(
                            request.id.clone(),
                            IpcError::invalid_params("`types` must be an array of strings"),
                        );
                        let _ = write_json_line(write_half, &response).await;
                        return Ok(());
                    }
                }
            }
            out
        }
        Some(serde_json::Value::Null) | None => Vec::new(),
        Some(_) => {
            let response = Response::err(
                request.id.clone(),
                IpcError::invalid_params("`types` must be an array of strings"),
            );
            let _ = write_json_line(write_half, &response).await;
            return Ok(());
        }
    };
    let subscribed = if types.is_empty() {
        vec![
            "state.changed".to_string(),
            "config.changed".to_string(),
            "health".to_string(),
        ]
    } else {
        types
    };
    let ack = Response::ok(
        request.id.clone(),
        serde_json::json!({
            "subscribed": subscribed,
            "protocol_version": PROTOCOL_VERSION,
        }),
    );
    write_json_line(write_half, &ack).await?;
    let mut rx = events_tx.subscribe();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            recv = rx.recv() => match recv {
                Ok(event) => {
                    if !subscribed.iter().any(|t| t == &event.event) {
                        continue;
                    }
                    let message = EventMessage {
                        v: PROTOCOL_VERSION,
                        event: event.event,
                        seq: event.seq,
                        data: event.data,
                    };
                    write_json_line(write_half, &message).await?;
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(target: "ipc", skipped, subscriber = %request.id, "disconnecting slow IPC event subscriber");
                    return Ok(());
                }
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }
}
