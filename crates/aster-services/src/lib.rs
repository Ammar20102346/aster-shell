//! System services used by the shell: PipeWire/PulseAudio volume, desktop
//! entries and launcher indexing. Services are event-driven and cancellable;
//! test doubles live behind the `test-double` feature.

pub mod audio;
pub mod desktop;

#[cfg(any(test, feature = "test-double"))]
pub mod testing;

pub use audio::{AudioControl, AudioError, spawn_pulse_audio, spawn_pulse_audio_with_server};
pub use desktop::{
    DesktopEntry, DesktopIndex, LauncherSearchSettings, LaunchError, launch_entry,
};
