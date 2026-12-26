//! Test doubles for service boundaries (enable the `test-double` feature).

use crate::audio::{AudioControl, AudioError};
use aster_core::AudioState;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum MockAudioCall {
    SetVolume(f64),
    SetMuted(bool),
}

struct MockAudioInner {
    calls: Mutex<Vec<MockAudioCall>>,
    available: Mutex<bool>,
    fail: Mutex<Option<String>>,
}

/// Controllable in-memory audio control for controller/UI tests.
pub struct MockAudioControl {
    inner: Arc<MockAudioInner>,
}

pub struct MockAudioHandle {
    inner: Arc<MockAudioInner>,
}

impl MockAudioControl {
    pub fn new(available: bool) -> (Self, MockAudioHandle) {
        let inner = Arc::new(MockAudioInner {
            calls: Mutex::new(Vec::new()),
            available: Mutex::new(available),
            fail: Mutex::new(None),
        });
        (
            Self {
                inner: Arc::clone(&inner),
            },
            MockAudioHandle { inner },
        )
    }
}

impl MockAudioHandle {
    pub fn calls(&self) -> Vec<MockAudioCall> {
        self.inner.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn set_available(&self, available: bool) {
        if let Ok(mut guard) = self.inner.available.lock() {
            *guard = available;
        }
    }

    pub fn set_fail(&self, message: Option<String>) {
        if let Ok(mut guard) = self.inner.fail.lock() {
            *guard = message;
        }
    }

    pub fn clear_calls(&self) {
        if let Ok(mut guard) = self.inner.calls.lock() {
            guard.clear();
        }
    }
}

impl AudioControl for MockAudioControl {
    fn set_volume(&self, volume: f64) -> Result<(), AudioError> {
        if !volume.is_finite() || !(0.0..=4.0).contains(&volume) {
            return Err(AudioError::InvalidValue(format!("invalid volume {volume}")));
        }
        if let Ok(fail) = self.inner.fail.lock() {
            if let Some(message) = fail.as_ref() {
                return Err(AudioError::Unavailable(message.clone()));
            }
        }
        if !self.inner.available.lock().map(|a| *a).unwrap_or(false) {
            return Err(AudioError::Unavailable("mock audio unavailable".into()));
        }
        self.inner
            .calls
            .lock()
            .map_err(|_| AudioError::Unavailable("poisoned".into()))?
            .push(MockAudioCall::SetVolume(volume));
        Ok(())
    }

    fn set_muted(&self, muted: bool) -> Result<(), AudioError> {
        if let Ok(fail) = self.inner.fail.lock() {
            if let Some(message) = fail.as_ref() {
                return Err(AudioError::Unavailable(message.clone()));
            }
        }
        if !self.inner.available.lock().map(|a| *a).unwrap_or(false) {
            return Err(AudioError::Unavailable("mock audio unavailable".into()));
        }
        self.inner
            .calls
            .lock()
            .map_err(|_| AudioError::Unavailable("poisoned".into()))?
            .push(MockAudioCall::SetMuted(muted));
        Ok(())
    }

    fn is_available(&self) -> bool {
        let fail = self.inner.fail.lock().map(|f| f.is_some()).unwrap_or(true);
        !fail && self.inner.available.lock().map(|a| *a).unwrap_or(false)
    }
}

/// Convenience helper for constructing mock audio state snapshots.
pub fn mock_audio_state(available: bool, volume: f64, muted: bool) -> AudioState {
    let now = aster_core::now_ms();
    AudioState {
        health: if available {
            aster_core::Health::available(now)
        } else {
            aster_core::Health::unavailable(
                "mock_audio_unavailable",
                "mock audio backend unavailable",
                now,
            )
        },
        sink: available.then(|| aster_core::AudioSink {
            name: "mock_sink".into(),
            description: "Mock Output".into(),
        }),
        volume,
        muted,
    }
}
