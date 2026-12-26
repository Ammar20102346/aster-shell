//! XDG path resolution preserving the audited Aster path contract.

use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigPaths {
    /// `$XDG_CONFIG_HOME/aster`
    pub config_dir: PathBuf,
    /// `$XDG_CONFIG_HOME/aster/shell.json`
    pub shell_config: PathBuf,
    /// `$XDG_CONFIG_HOME/aster/monitors`
    pub monitors_dir: PathBuf,
    /// `$XDG_STATE_HOME/aster`
    pub state_dir: PathBuf,
    /// `$XDG_STATE_HOME/aster/scheme.json`
    pub scheme_state: PathBuf,
    /// `$XDG_CACHE_HOME/aster`
    pub cache_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/aster`
    pub runtime_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/aster/shell.sock`
    pub socket_path: PathBuf,
}

impl ConfigPaths {
    pub fn from_env() -> Self {
        let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home.join(".config"));
        let state_home = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home.join(".local/state"));
        let cache_home = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| home.join(".cache"));
        let runtime_base = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| {
                // Safe fallback for unusual sessions: per-user directory.
                let uid = unsafe { libc::getuid() };
                env::temp_dir().join(format!("aster-runtime-{uid}"))
            });
        Self::from_roots(config_home, state_home, cache_home, runtime_base)
    }

    pub fn from_roots(
        config_home: PathBuf,
        state_home: PathBuf,
        cache_home: PathBuf,
        runtime_base: PathBuf,
    ) -> Self {
        let config_dir = config_home.join("aster");
        let state_dir = state_home.join("aster");
        let cache_dir = cache_home.join("aster");
        let runtime_dir = runtime_base.join("aster");
        Self {
            shell_config: config_dir.join("shell.json"),
            monitors_dir: config_dir.join("monitors"),
            scheme_state: state_dir.join("scheme.json"),
            socket_path: runtime_dir.join("shell.sock"),
            config_dir,
            state_dir,
            cache_dir,
            runtime_dir,
        }
    }

    pub fn with_config_dir(mut self, config_dir: Option<PathBuf>) -> Self {
        if let Some(dir) = config_dir {
            self.shell_config = dir.join("shell.json");
            self.monitors_dir = dir.join("monitors");
            self.config_dir = dir;
        }
        self
    }

    pub fn with_socket(mut self, socket: Option<PathBuf>) -> Self {
        if let Some(socket) = socket {
            if let Some(parent) = socket.parent() {
                self.runtime_dir = parent.to_path_buf();
            }
            self.socket_path = socket;
        }
        self
    }

    pub fn monitor_config(&self, output: &str) -> PathBuf {
        self.monitors_dir.join(output).join("shell.json")
    }
}
