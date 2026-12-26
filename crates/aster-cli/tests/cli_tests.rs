//! CLI integration tests: config validate/set exit codes and JSON IPC client
//! behaviour against a fake shell socket.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_aster"))
}

fn isolated_env(cmd: &mut Command, tmp: &Path) -> std::path::PathBuf {
    let config_home = tmp.join("config");
    let state_home = tmp.join("state");
    let cache_home = tmp.join("cache");
    let runtime = tmp.join("run");
    fs::create_dir_all(config_home.join("aster")).unwrap();
    cmd.env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_CACHE_HOME", &cache_home)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("HOME", tmp);
    runtime.join("aster").join("shell.sock")
}

fn run_stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn config_validate_exit_codes_and_json() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = cli();
    let socket = isolated_env(&mut cmd, tmp.path());
    let shell_json = tmp.path().join("config/aster/shell.json");
    fs::write(&shell_json, r#"{"osd":{"hideDelay":1234}}"#).unwrap();

    let out = cli()
        .args(["--json", "config", "validate"])
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", run_stderr(&out));
    let value: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(value["valid"], true);

    // Unknown keys are warnings, still valid.
    fs::write(&shell_json, r#"{"osd":{"hideDelay":1234},"bogus":1}"#).unwrap();
    let out = cli()
        .args(["--json", "config", "validate"])
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let value: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(value["diagnostics"][0]["code"], "unknown_key");
    assert_eq!(value["diagnostics"][0]["path"], "/bogus");

    // Invalid value -> exit 5.
    fs::write(&shell_json, r#"{"osd":{"hideDelay":-1}}"#).unwrap();
    let out = cli()
        .args(["--json", "config", "validate"])
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    let value: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(value["valid"], false);
    assert_eq!(value["diagnostics"][0]["code"], "out_of_range");
    assert_eq!(value["diagnostics"][0]["path"], "/osd/hideDelay");
    let _ = socket;
    let _ = &mut cmd;
}

#[test]
fn config_set_is_atomic_and_validates_before_writing() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("config/aster")).unwrap();
    let shell_json = tmp.path().join("config/aster/shell.json");
    fs::write(&shell_json, r#"{"osd":{"hideDelay":1000},"unknown":{"keep":true}}"#).unwrap();
    let envs = [
        ("XDG_CONFIG_HOME", tmp.path().join("config")),
        ("XDG_STATE_HOME", tmp.path().join("state")),
        ("XDG_CACHE_HOME", tmp.path().join("cache")),
        ("XDG_RUNTIME_DIR", tmp.path().join("run")),
        ("HOME", tmp.path().to_path_buf()),
    ];
    let out = cli()
        .args(["--json", "config", "set", "bar.persistent", "false"])
        .envs(envs.clone())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", run_stderr(&out));
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&shell_json).unwrap()).unwrap();
    assert_eq!(raw.pointer("/bar/persistent"), Some(&serde_json::json!(false)));
    assert_eq!(raw.pointer("/osd/hideDelay"), Some(&serde_json::json!(1000)));
    assert_eq!(raw.pointer("/unknown/keep"), Some(&serde_json::json!(true)));

    // Invalid update is rejected without touching the file.
    let before = fs::read_to_string(&shell_json).unwrap();
    let out = cli()
        .args(["--json", "config", "set", "osd.hideDelay", "-50"])
        .envs(envs.clone())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    let value: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "config_invalid");
    assert_eq!(fs::read_to_string(&shell_json).unwrap(), before);
}

fn spawn_fake_shell(socket: &Path, response: serde_json::Value) -> std::thread::JoinHandle<serde_json::Value> {
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: serde_json::Value = serde_json::from_str(&line).unwrap();
        let mut reply = response.clone();
        reply["id"] = request["id"].clone();
        let mut bytes = serde_json::to_vec(&reply).unwrap();
        bytes.push(b'\n');
        stream.write_all(&bytes).unwrap();
        request
    })
}

#[test]
fn cli_state_roundtrip_and_typed_error_exit_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("shell.sock");
    let handle = spawn_fake_shell(
        &socket,
        serde_json::json!({"v":1,"ok":true,"result":{"panel":"none","compositor":"hyprland"}}),
    );
    let out = cli()
        .args(["--json", "--socket", socket.to_str().unwrap(), "state"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {}", run_stderr(&out));
    let value: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(value["panel"], "none");
    let request = handle.join().unwrap();
    assert_eq!(request["v"], 1);
    assert_eq!(request["method"], "state.get");
    assert_eq!(request["params"], serde_json::json!({}));

    // Typed error mapping: unsupported_capability -> exit 3.
    let socket2 = tmp.path().join("shell2.sock");
    let handle = spawn_fake_shell(
        &socket2,
        serde_json::json!({"v":1,"ok":false,"error":{"code":"unsupported_capability","message":"nope"}}),
    );
    let out = cli()
        .args(["--json", "--socket", socket2.to_str().unwrap(), "panel", "toggle", "launcher"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let err: serde_json::Value = serde_json::from_str(&run_stderr(&out)).unwrap();
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "unsupported_capability");
    let request = handle.join().unwrap();
    assert_eq!(request["method"], "shell.panel.toggle");
    assert_eq!(request["params"]["panel"], "launcher");

    // Unsupported version -> exit 2.
    let socket3 = tmp.path().join("shell3.sock");
    let handle = spawn_fake_shell(
        &socket3,
        serde_json::json!({"v":1,"ok":false,"error":{"code":"invalid_params","message":"bad"}}),
    );
    let out = cli()
        .args(["--json", "--socket", socket3.to_str().unwrap(), "audio", "set", "0.4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let _ = handle.join().unwrap();

    // Missing shell socket -> exit 3 with actionable JSON error.
    let out = cli()
        .args(["--json", "--socket", "/tmp/definitely-not-running-aster.sock", "state"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let err: serde_json::Value = serde_json::from_str(&run_stderr(&out)).unwrap();
    assert_eq!(err["error"]["code"], "service_unavailable");
}

#[test]
fn doctor_without_shell_reports_failure_json_and_nonzero_exit() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("config/aster")).unwrap();
    fs::write(tmp.path().join("config/aster/shell.json"), "{}").unwrap();
    let out = cli()
        .args(["--json", "doctor"])
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_RUNTIME_DIR", tmp.path().join("run"))
        .env("HOME", tmp.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "stderr: {}", run_stderr(&out));
    let report: serde_json::Value = serde_json::from_str(&run_stdout(&out)).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["checks"]["config"]["status"], "ok");
    assert_eq!(report["checks"]["shell_ipc"]["status"], "fail");
    assert_eq!(report["checks"]["compositor"]["status"], "fail");
}
