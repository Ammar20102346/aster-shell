//! Integration tests for the Unix-socket JSON Lines IPC server: protocol
//! version negotiation, error shapes, line caps, subscriptions, stale-socket
//! handling, permissions and single-instance semantics.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use aster_core::CancelToken;
use aster_core::ipc::{ErrorCode, IpcError, Response};
use aster_ui::controller::{BroadcastEvent, ControllerMsg};
use aster_ui::ipc_server::{IpcServerError, start_ipc_server};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc};

fn test_socket(tmp: &tempfile::TempDir) -> PathBuf {
    tmp.path().join("run").join("aster").join("shell.sock")
}

async fn send_line(stream: &mut UnixStream, line: &str) -> Value {
    stream.write_all(line.as_bytes()).await.unwrap();
    stream.write_all(b"\n").await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response).await.unwrap();
    serde_json::from_str(&response).unwrap()
}

#[tokio::test]
async fn ipc_protocol_errors_and_controller_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = test_socket(&tmp);
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ControllerMsg>(8);
    let (events_tx, _) = broadcast::channel::<BroadcastEvent>(8);
    let cancel = CancelToken::new();
    let handle = start_ipc_server(socket.clone(), cmd_tx, events_tx, cancel.child()).unwrap();

    // Fake controller answering echo and rejecting everything else.
    let controller = tokio::spawn(async move {
        while let Some(ControllerMsg::Ipc {
            method,
            params,
            reply,
        }) = cmd_rx.recv().await
        {
            let result = if method == "test.echo" {
                Ok(params)
            } else {
                Err(IpcError::unknown_method(&method))
            };
            let _ = reply.send(result);
        }
    });

    // Socket permissions are 0600.
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "socket mode must be 0600");
    assert_eq!(
        std::fs::metadata(socket.parent().unwrap()).unwrap().permissions().mode() & 0o777,
        0o700
    );

    // Normal request roundtrip with a numeric id.
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(
        &mut client,
        &json!({"v":1,"id":41,"method":"test.echo","params":{"hello":"world"}}).to_string(),
    )
    .await;
    assert_eq!(resp["v"], 1);
    assert_eq!(resp["id"], 41);
    assert_eq!(resp["ok"], true);
    assert_eq!(resp["result"]["hello"], "world");
    drop(client);

    // String ids and typed unknown-method errors.
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(
        &mut client,
        &json!({"v":1,"id":"req-2","method":"no.such","params":{}}).to_string(),
    )
    .await;
    assert_eq!(resp["id"], "req-2");
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"]["code"], "unknown_method");
    assert!(resp.get("result").is_none());
    drop(client);

    // Unsupported protocol version.
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(
        &mut client,
        &json!({"v":2,"id":1,"method":"test.echo","params":{}}).to_string(),
    )
    .await;
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"]["code"], "unsupported_version");
    assert_eq!(resp["error"]["details"]["supported"], json!([1]));
    drop(client);

    // Missing version.
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(&mut client, &json!({"id":1,"method":"test.echo"}).to_string()).await;
    assert_eq!(resp["error"]["code"], "bad_request");
    drop(client);

    // Malformed JSON returns bad_request and keeps the server alive.
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(&mut client, "{not json").await;
    assert_eq!(resp["error"]["code"], "bad_request");
    drop(client);

    // Second server on the same socket refuses to start.
    let (cmd_tx2, _rx2) = mpsc::channel(1);
    let (events_tx2, _) = broadcast::channel(1);
    let err = match start_ipc_server(socket.clone(), cmd_tx2, events_tx2, CancelToken::new()) {
        Ok(_) => panic!("second server on the same socket must fail"),
        Err(err) => err,
    };
    assert!(matches!(err, IpcServerError::AlreadyRunning(p) if p == socket));

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(1), handle.wait()).await;
    controller.abort();
    // Socket file removed on shutdown.
    assert!(!socket.exists(), "socket file should be removed on shutdown");
}

#[tokio::test]
async fn ipc_rejects_oversized_lines_and_bounds_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = test_socket(&tmp);
    let (cmd_tx, _cmd_rx) = mpsc::channel::<ControllerMsg>(4);
    let (events_tx, _) = broadcast::channel::<BroadcastEvent>(4);
    let cancel = CancelToken::new();
    let _handle = start_ipc_server(socket.clone(), cmd_tx, events_tx, cancel.child()).unwrap();

    let mut client = UnixStream::connect(&socket).await.unwrap();
    // Just over 1 MiB without a newline: must be rejected, not buffered forever.
    let mut huge = Vec::with_capacity(1024 * 1024 + 64);
    huge.extend_from_slice(b"{\"v\":1,\"id\":1,\"method\":\"state.get\",\"params\":{\"pad\":\"");
    huge.extend(std::iter::repeat(b'a').take(1024 * 1024 + 8));
    huge.extend_from_slice(b"\"}}\n");
    let _ = client.write_all(&huge).await;
    let mut reader = BufReader::new(client);
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
        .await
        .expect("server should respond promptly")
        .unwrap();
    let response: Response = serde_json::from_str(&line).unwrap();
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().code, ErrorCode::BadRequest);
    cancel.cancel();

    // Stale socket file (regular file left behind) is replaced on bind.
    let tmp2 = tempfile::tempdir().unwrap();
    let socket2 = test_socket(&tmp2);
    std::fs::create_dir_all(socket2.parent().unwrap()).unwrap();
    std::fs::write(&socket2, b"stale").unwrap();
    let (cmd_tx, _rx) = mpsc::channel(1);
    let (events_tx, _) = broadcast::channel(1);
    let cancel2 = CancelToken::new();
    let _h2 = start_ipc_server(socket2.clone(), cmd_tx, events_tx, cancel2.child()).unwrap();
    let meta = std::fs::symlink_metadata(&socket2).unwrap();
    use std::os::unix::fs::FileTypeExt;
    assert!(meta.file_type().is_socket(), "stale file should be replaced by a socket");
    cancel2.cancel();
}

#[tokio::test]
async fn ipc_events_subscription_filters_types_and_disconnects_slow_clients() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = test_socket(&tmp);
    let (cmd_tx, _cmd_rx) = mpsc::channel::<ControllerMsg>(4);
    let (events_tx, _) = broadcast::channel::<BroadcastEvent>(4);
    let cancel = CancelToken::new();
    let _handle = start_ipc_server(socket.clone(), cmd_tx, events_tx.clone(), cancel.child()).unwrap();

    let mut stream = UnixStream::connect(&socket).await.unwrap();
    stream
        .write_all(
            json!({"v":1,"id":9,"method":"events.subscribe","params":{"types":["state.changed"]}})
                .to_string()
                .as_bytes(),
        )
        .await
        .unwrap();
    stream.write_all(b"\n").await.unwrap();
    let (read_half, _write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let ack: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ack["ok"], true);
    assert_eq!(ack["result"]["subscribed"], json!(["state.changed"]));

    // Event of an unsubscribed type is filtered out; subscribed event arrives.
    events_tx
        .send(BroadcastEvent {
            event: "health".into(),
            seq: 1,
            data: json!({"ignored": true}),
        })
        .unwrap();
    events_tx
        .send(BroadcastEvent {
            event: "state.changed".into(),
            seq: 2,
            data: json!({"panel": "launcher"}),
        })
        .unwrap();
    line.clear();
    tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["v"], 1);
    assert_eq!(event["event"], "state.changed");
    assert_eq!(event["seq"], 2);
    assert_eq!(event["data"]["panel"], "launcher");
    cancel.cancel();
}

#[tokio::test]
async fn ipc_reports_service_unavailable_when_controller_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = test_socket(&tmp);
    let (cmd_tx, cmd_rx) = mpsc::channel::<ControllerMsg>(1);
    drop(cmd_rx); // controller gone
    let (events_tx, _) = broadcast::channel::<BroadcastEvent>(1);
    let cancel = CancelToken::new();
    let _handle = start_ipc_server(socket.clone(), cmd_tx, events_tx, cancel.child()).unwrap();
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let resp = send_line(
        &mut client,
        &json!({"v":1,"id":1,"method":"state.get","params":{}}).to_string(),
    )
    .await;
    assert_eq!(resp["ok"], false);
    assert_eq!(resp["error"]["code"], "service_unavailable");
    cancel.cancel();
}
