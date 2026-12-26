//! Audio service: real PulseAudio-protocol client speaking to pipewire-pulse
//! (native libpulse). State is driven by subscription events; there is no
//! polling of volume/mute. A single supervisor thread reconnects on failure
//! with capped exponential backoff and publishes full `AudioState` snapshots.

use aster_core::{AudioSink, AudioState, CancelToken, Health, HealthState, now_ms};
use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::introspect::SinkInfo;
use pulse::context::subscribe::InterestMaskSet;
use pulse::context::{Context, FlagSet, State as ContextState};
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::volume::{ChannelVolumes, Volume};
use std::borrow::Borrow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const BACKOFF_START: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(20);

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("audio service is unavailable: {0}")]
    Unavailable(String),
    #[error("invalid audio value: {0}")]
    InvalidValue(String),
}

/// Control surface exposed to the controller/UI. Implementations must be
/// cheap and non-blocking.
pub trait AudioControl: Send + Sync {
    /// Linear volume where 1.0 is 100%.
    fn set_volume(&self, volume: f64) -> Result<(), AudioError>;
    fn set_muted(&self, muted: bool) -> Result<(), AudioError>;
    fn is_available(&self) -> bool;
}

#[derive(Clone, Copy, Debug)]
enum AudioCommand {
    SetVolume(f64),
    SetMuted(bool),
}

struct PulseAudioHandle {
    tx: Mutex<std::sync::mpsc::Sender<AudioCommand>>,
    available: Arc<AtomicBool>,
}

fn validate_volume(volume: f64) -> Result<f64, AudioError> {
    if !volume.is_finite() || volume < 0.0 || volume > 4.0 {
        return Err(AudioError::InvalidValue(format!(
            "volume must be finite and within 0.0..=4.0 (got {volume})"
        )));
    }
    Ok(volume)
}

impl AudioControl for PulseAudioHandle {
    fn set_volume(&self, volume: f64) -> Result<(), AudioError> {
        let volume = validate_volume(volume)?;
        if !self.available.load(Ordering::SeqCst) {
            return Err(AudioError::Unavailable(
                "PulseAudio/PipeWire audio server is not connected".into(),
            ));
        }
        let guard = self
            .tx
            .lock()
            .map_err(|_| AudioError::Unavailable("audio command lock poisoned".into()))?;
        guard
            .send(AudioCommand::SetVolume(volume))
            .map_err(|_| AudioError::Unavailable("audio service thread has stopped".into()))
    }

    fn set_muted(&self, muted: bool) -> Result<(), AudioError> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(AudioError::Unavailable(
                "PulseAudio/PipeWire audio server is not connected".into(),
            ));
        }
        let guard = self
            .tx
            .lock()
            .map_err(|_| AudioError::Unavailable("audio command lock poisoned".into()))?;
        guard
            .send(AudioCommand::SetMuted(muted))
            .map_err(|_| AudioError::Unavailable("audio service thread has stopped".into()))
    }

    fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }
}

/// Spawn the audio supervisor and return its control handle. The task stops
/// when `cancel` fires or when `events` is dropped.
pub fn spawn_pulse_audio(
    events: mpsc::Sender<AudioState>,
    cancel: CancelToken,
) -> Arc<dyn AudioControl> {
    spawn_pulse_audio_with_server(events, cancel, None)
}

/// Same as [`spawn_pulse_audio`] but with an explicit PulseAudio server
/// address; used by tests to exercise the unavailable path without touching
/// the live session bus/server.
pub fn spawn_pulse_audio_with_server(
    events: mpsc::Sender<AudioState>,
    cancel: CancelToken,
    server: Option<String>,
) -> Arc<dyn AudioControl> {
    let (tx, rx) = std::sync::mpsc::channel::<AudioCommand>();
    let available = Arc::new(AtomicBool::new(false));
    let handle = Arc::new(PulseAudioHandle {
        tx: Mutex::new(tx),
        available: Arc::clone(&available),
    });
    let available_thread = Arc::clone(&available);
    let spawn_result = std::thread::Builder::new()
        .name("aster-audio".into())
        .spawn(move || supervisor_loop(rx, events, cancel, server, available_thread));
    if let Err(err) = spawn_result {
        tracing::error!(target: "service.audio", error = %err, "failed to spawn audio supervisor thread");
    }
    handle
}

enum SessionExit {
    Cancelled,
    Failed { code: &'static str, reason: String },
}

fn supervisor_loop(
    cmd_rx: std::sync::mpsc::Receiver<AudioCommand>,
    events: mpsc::Sender<AudioState>,
    cancel: CancelToken,
    server: Option<String>,
    available: Arc<AtomicBool>,
) {
    let mut backoff = BACKOFF_START;
    let mut reported_failure: Option<String> = None;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        match run_session(&cmd_rx, &events, &cancel, server.as_deref(), &available) {
            SessionExit::Cancelled => break,
            SessionExit::Failed { code, reason } => {
                available.store(false, Ordering::SeqCst);
                if reported_failure.as_deref() != Some(&reason) {
                    tracing::warn!(target: "service.audio", code, error = %reason, "audio service unavailable");
                    reported_failure = Some(reason.clone());
                }
                let state = AudioState::unavailable(code, reason, now_ms());
                if events.blocking_send(state).is_err() {
                    break;
                }
                let jitter = now_ms() % 100;
                let wait = backoff + Duration::from_millis(jitter);
                let start = Instant::now();
                while start.elapsed() < wait {
                    if cancel.is_cancelled() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
    available.store(false, Ordering::SeqCst);
}

enum InnerEvent {
    StateChanged,
    Dirty,
    ServerInfo { default_sink: Option<String> },
    SinkInfo {
        sink: AudioSink,
        volume: f64,
        muted: bool,
        channels: u8,
    },
    SinkMissing,
    SinkError,
}

fn run_session(
    cmd_rx: &std::sync::mpsc::Receiver<AudioCommand>,
    events: &mpsc::Sender<AudioState>,
    cancel: &CancelToken,
    server: Option<&str>,
    available: &AtomicBool,
) -> SessionExit {
    let Some(mut mainloop) = Mainloop::new() else {
        return SessionExit::Failed {
            code: "pulse_init_failed",
            reason: "could not allocate PulseAudio mainloop".into(),
        };
    };
    let Some(mut context) = Context::new(&mainloop, "aster-shell") else {
        return SessionExit::Failed {
            code: "pulse_init_failed",
            reason: "could not allocate PulseAudio context".into(),
        };
    };

    let (inner_tx, inner_rx) = std::sync::mpsc::channel::<InnerEvent>();
    {
        let tx = inner_tx.clone();
        context.set_state_callback(Some(Box::new(move || {
            let _ = tx.send(InnerEvent::StateChanged);
        })));
    }
    {
        let tx = inner_tx.clone();
        context.set_subscribe_callback(Some(Box::new(move |_facility, _op, _| {
            let _ = tx.send(InnerEvent::Dirty);
        })));
    }

    if let Err(err) = context.connect(server, FlagSet::NOAUTOSPAWN, None) {
        return SessionExit::Failed {
            code: "pulse_connect_failed",
            reason: format!("PulseAudio/PipeWire connection failed: {err:?}"),
        };
    }

    // Wait for the context to become ready.
    let wait_start = Instant::now();
    loop {
        if cancel.is_cancelled() {
            let _ = context.disconnect();
            return SessionExit::Cancelled;
        }
        match mainloop.iterate(false) {
            IterateResult::Quit(_) | IterateResult::Err(_) => {
                return SessionExit::Failed {
                    code: "pulse_iterate_failed",
                    reason: "PulseAudio mainloop failed while connecting".into(),
                };
            }
            IterateResult::Success(_) => {}
        }
        match context.get_state() {
            ContextState::Ready => break,
            ContextState::Failed | ContextState::Terminated => {
                return SessionExit::Failed {
                    code: "pulse_connect_failed",
                    reason: "PulseAudio/PipeWire server refused the connection (is pipewire-pulse running?)"
                        .into(),
                };
            }
            _ => {}
        }
        if wait_start.elapsed() > CONNECT_TIMEOUT {
            let _ = context.disconnect();
            return SessionExit::Failed {
                code: "pulse_connect_timeout",
                reason: "timed out connecting to the PulseAudio/PipeWire server".into(),
            };
        }
        std::thread::sleep(Duration::from_millis(4));
    }

    let _subscribe_op = context.subscribe(
        InterestMaskSet::SINK | InterestMaskSet::SERVER | InterestMaskSet::CARD,
        |_| {},
    );

    let since_ms = now_ms();
    let mut default_sink: Option<String> = None;
    let mut sink: Option<AudioSink>;
    let mut volume = 0.0_f64;
    let mut muted = false;
    let mut channels: u8 = 2;
    let mut last_published: Option<AudioState> = None;
    let mut dirty_deadline: Option<Instant> = Some(Instant::now());
    available.store(false, Ordering::SeqCst);

    let publish = |events: &mpsc::Sender<AudioState>,
                   last: &mut Option<AudioState>,
                   available: &AtomicBool,
                   healthy: bool,
                   code: &str,
                   reason: &str,
                   sink: &Option<AudioSink>,
                   volume: f64,
                   muted: bool|
     -> bool {
        let now = now_ms();
        let health = if healthy {
            available.store(true, Ordering::SeqCst);
            Health {
                state: HealthState::Available,
                code: None,
                reason: None,
                since_ms,
                retry_at_ms: None,
                last_success_ms: Some(now),
            }
        } else {
            available.store(false, Ordering::SeqCst);
            Health {
                state: HealthState::Unavailable,
                code: Some(code.into()),
                reason: Some(reason.into()),
                since_ms: now,
                retry_at_ms: None,
                last_success_ms: None,
            }
        };
        let state = AudioState {
            health,
            sink: sink.clone(),
            volume,
            muted,
        };
        if last.as_ref() == Some(&state) {
            return true;
        }
        let sent = events.blocking_send(state.clone()).is_ok();
        *last = Some(state);
        sent
    };

    loop {
        if cancel.is_cancelled() {
            let _ = context.disconnect();
            return SessionExit::Cancelled;
        }
        if matches!(
            context.get_state(),
            ContextState::Failed | ContextState::Terminated
        ) {
            let _ = context.disconnect();
            return SessionExit::Failed {
                code: "pulse_disconnected",
                reason: "PulseAudio/PipeWire connection was lost".into(),
            };
        }

        // Commands from the controller.
        while let Ok(cmd) = cmd_rx.try_recv() {
            let Some(name) = default_sink.clone() else {
                continue;
            };
            match cmd {
                AudioCommand::SetVolume(value) => {
                    // `AudioState.volume` uses the same 0..=1 slider scale as
                    // wpctl/pactl (pa_volume_t 65536 = 100%). Do NOT use
                    // VolumeLinear here: that applies Pulse's cubic amplitude
                    // conversion (0.42 would become 75%).
                    let mut cv = ChannelVolumes::default();
                    let raw = (value.clamp(0.0, 4.0) * Volume::NORMAL.0 as f64)
                        .round()
                        .clamp(0.0, u32::MAX as f64) as u32;
                    cv.set(channels.max(1), Volume(raw));
                    let _op = context.introspect().set_sink_volume_by_name(&name, &cv, None);
                    dirty_deadline = Some(Instant::now() + Duration::from_millis(8));
                }
                AudioCommand::SetMuted(value) => {
                    let _op = context.introspect().set_sink_mute_by_name(&name, value, None);
                    dirty_deadline = Some(Instant::now() + Duration::from_millis(8));
                }
            }
        }

        match mainloop.iterate(false) {
            IterateResult::Quit(_) | IterateResult::Err(_) => {
                return SessionExit::Failed {
                    code: "pulse_iterate_failed",
                    reason: "PulseAudio mainloop iteration failed".into(),
                };
            }
            IterateResult::Success(_) => {}
        }

        while let Ok(event) = inner_rx.try_recv() {
            match event {
                InnerEvent::StateChanged => {}
                InnerEvent::Dirty => {
                    dirty_deadline = Some(Instant::now() + REFRESH_DEBOUNCE);
                }
                InnerEvent::ServerInfo {
                    default_sink: new_default,
                } => {
                    let changed = default_sink != new_default;
                    default_sink = new_default;
                    if let Some(name) = default_sink.clone() {
                        request_sink_info(&context, &inner_tx, &name);
                    } else {
                        sink = None;
                        if !publish(
                            events,
                            &mut last_published,
                            available,
                            false,
                            "no_default_sink",
                            "no default audio output is configured",
                            &sink,
                            volume,
                            muted,
                        ) {
                            return SessionExit::Cancelled;
                        }
                    }
                    if changed {
                        tracing::debug!(target: "service.audio", sink = ?default_sink, "default audio sink changed");
                    }
                }
                InnerEvent::SinkInfo {
                    sink: new_sink,
                    volume: new_volume,
                    muted: new_muted,
                    channels: new_channels,
                } => {
                    sink = Some(new_sink);
                    volume = new_volume;
                    muted = new_muted;
                    channels = new_channels;
                    if !publish(
                        events,
                        &mut last_published,
                        available,
                        true,
                        "",
                        "",
                        &sink,
                        volume,
                        muted,
                    ) {
                        return SessionExit::Cancelled;
                    }
                }
                InnerEvent::SinkMissing => {
                    sink = None;
                    if !publish(
                        events,
                        &mut last_published,
                        available,
                        false,
                        "no_default_sink",
                        "default audio output disappeared",
                        &sink,
                        volume,
                        muted,
                    ) {
                        return SessionExit::Cancelled;
                    }
                }
                InnerEvent::SinkError => {
                    tracing::warn!(target: "service.audio", "PulseAudio sink introspection failed");
                }
            }
        }

        if let Some(deadline) = dirty_deadline {
            if Instant::now() >= deadline {
                dirty_deadline = None;
                request_server_info(&context, &inner_tx);
            }
        }

        // Wakeup delay for the command channel; events themselves arrive via
        // the PulseAudio socket handled by `iterate(false)` above.
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn request_server_info(context: &Context, inner_tx: &std::sync::mpsc::Sender<InnerEvent>) {
    let tx = inner_tx.clone();
    let _op = context.introspect().get_server_info(move |info| {
        let _ = tx.send(InnerEvent::ServerInfo {
            default_sink: info.default_sink_name.as_ref().map(|s| s.to_string()),
        });
    });
}

fn request_sink_info(
    context: &Context,
    inner_tx: &std::sync::mpsc::Sender<InnerEvent>,
    name: &str,
) {
    let tx = inner_tx.clone();
    let mut seen_item = false;
    let _op = context
        .introspect()
        .get_sink_info_by_name(name, move |result| match result {
            ListResult::Item(info) => {
                seen_item = true;
                let _ = tx.send(sink_event(info));
            }
            ListResult::End => {
                if !seen_item {
                    let _ = tx.send(InnerEvent::SinkMissing);
                }
            }
            ListResult::Error => {
                let _ = tx.send(InnerEvent::SinkError);
            }
        });
}

fn sink_event(info: &SinkInfo<'_>) -> InnerEvent {
    let name = info.name.as_ref().map(|s| s.to_string()).unwrap_or_default();
    let description = info
        .description
        .as_ref()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| name.clone());
    let volume = info.volume.avg().0 as f64 / Volume::NORMAL.0 as f64;
    let channel_slice: &[pulse::channelmap::Position] = info.channel_map.borrow();
    let channels = channel_slice.len().clamp(1, 32) as u8;
    InnerEvent::SinkInfo {
        sink: AudioSink { name, description },
        volume,
        muted: info.mute,
        channels,
    }
}
