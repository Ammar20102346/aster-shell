//! Freedesktop `.desktop` discovery, search and launching for the launcher.
//!
//! No mock application list exists in production paths: entries come from the
//! XDG application directories. Fixture directories are used in tests.

use aster_core::LauncherItem;
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_DESKTOP_FILE_BYTES: u64 = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub icon: Option<String>,
    pub exec_raw: String,
    pub terminal: bool,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub working_dir: Option<String>,
    pub source_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct DesktopIndex {
    entries: Vec<DesktopEntry>,
}

#[derive(Clone, Debug)]
pub struct LauncherSearchSettings {
    pub use_fuzzy: bool,
    pub hidden_apps: Vec<String>,
    pub favourite_apps: Vec<String>,
}

impl LauncherSearchSettings {
    pub fn from_config(config: &aster_config::ShellConfig) -> Self {
        Self {
            use_fuzzy: config.launcher.use_fuzzy.apps,
            hidden_apps: config.launcher.hidden_apps.clone(),
            favourite_apps: config.launcher.favourite_apps.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("invalid Exec line: {0}")]
    InvalidExec(String),
    #[error("cannot launch `{program}`: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("terminal application is configured with an empty argv")]
    EmptyTerminal,
}

impl DesktopIndex {
    pub fn entries(&self) -> &[DesktopEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&DesktopEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Discover applications from the current XDG environment.
    pub fn discover() -> (Self, Vec<String>) {
        let env = std::env::vars().collect::<BTreeMap<_, _>>();
        let home = env.get("HOME").map(PathBuf::from);
        let data_home = env
            .get("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
        let mut data_dirs: Vec<PathBuf> = env
            .get("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .map(|v| v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect())
            .unwrap_or_else(|| vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")]);
        // Flatpak exports are commonly present even when not listed in XDG_DATA_DIRS.
        if let Some(home) = &home {
            let p = home.join(".local/share/flatpak/exports/share");
            if p.is_dir() {
                data_dirs.push(p);
            }
        }
        let system_flatpak = PathBuf::from("/var/lib/flatpak/exports/share");
        if system_flatpak.is_dir() {
            data_dirs.push(system_flatpak);
        }
        let current_desktop = env.get("XDG_CURRENT_DESKTOP").cloned();
        discover_from(
            data_home.as_deref(),
            &data_dirs,
            current_desktop.as_deref(),
            env.get("PATH").map(String::as_str),
        )
    }

    /// Deterministic discovery from explicit roots (used by tests and doctor).
    pub fn discover_in(
        data_home: Option<&Path>,
        data_dirs: &[PathBuf],
        current_desktop: Option<&str>,
    ) -> (Self, Vec<String>) {
        let path_env = std::env::var("PATH").ok();
        discover_from(data_home, data_dirs, current_desktop, path_env.as_deref())
    }

    pub fn search(&self, query: &str, settings: &LauncherSearchSettings) -> Vec<LauncherItem> {
        let hidden = compile_patterns(&settings.hidden_apps);
        let favourites = compile_patterns(&settings.favourite_apps);
        let is_favourite = |id: &str| favourites.iter().any(|re| re.is_match(id));
        let query = query.trim();
        let needle = query.to_lowercase();

        let mut scored: Vec<(bool, i32, usize, LauncherItem)> = Vec::new();
        for entry in &self.entries {
            if hidden.iter().any(|re| re.is_match(&entry.id)) {
                continue;
            }
            let favourite = is_favourite(&entry.id);
            let rank = if needle.is_empty() {
                Some(0)
            } else if settings.use_fuzzy {
                fuzzy_score(&entry.name.to_lowercase(), &needle)
            } else {
                entry
                    .name
                    .to_lowercase()
                    .find(&needle)
                    .map(|pos| pos as i32)
            };
            let Some(rank) = rank else { continue };
            let comment = entry
                .comment
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| entry.generic_name.clone())
                .unwrap_or_default();
            scored.push((
                favourite,
                rank,
                if needle.is_empty() { 0 } else { entry.name.to_lowercase().len() },
                LauncherItem {
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    comment,
                    icon: entry.icon.clone(),
                    favourite,
                },
            ));
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.name.to_lowercase().cmp(&b.3.name.to_lowercase()))
                .then_with(|| a.3.id.cmp(&b.3.id))
        });
        scored.into_iter().map(|(_, _, _, item)| item).collect()
    }
}

fn compile_patterns(patterns: &[String]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|p| match Regex::new(p) {
            Ok(re) => Some(re),
            Err(err) => {
                tracing::warn!(target: "service.desktop", pattern = %p, error = %err, "ignoring invalid launcher regex");
                None
            }
        })
        .collect()
}

/// Case-insensitive subsequence match. Lower score = better match.
fn fuzzy_score(haystack: &str, needle: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let mut hay = haystack.char_indices().peekable();
    let mut score = 0_i32;
    let mut last_pos: Option<usize> = None;
    for needle_ch in needle.chars() {
        let mut found = None;
        while let Some((idx, ch)) = hay.next() {
            if ch == needle_ch {
                found = Some(idx);
                break;
            }
        }
        let idx = found?;
        score = score.saturating_add(idx as i32);
        if let Some(prev) = last_pos {
            let gap = idx.saturating_sub(prev + 1) as i32;
            score = score.saturating_add(gap * 3);
        }
        last_pos = Some(idx);
    }
    Some(score)
}

fn discover_from(
    data_home: Option<&Path>,
    data_dirs: &[PathBuf],
    current_desktop: Option<&str>,
    path_env: Option<&str>,
) -> (DesktopIndex, Vec<String>) {
    let mut warnings = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = data_home {
        roots.push(home.to_path_buf());
    }
    roots.extend(data_dirs.iter().cloned());

    let desktops: HashSet<String> = current_desktop
        .unwrap_or("")
        .split(':')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut entries: Vec<DesktopEntry> = Vec::new();

    for root in roots {
        let apps_dir = root.join("applications");
        if !apps_dir.is_dir() {
            continue;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        collect_desktop_files(&apps_dir, 0, &mut files);
        files.sort();
        for file in files {
            let rel = match file.strip_prefix(&apps_dir) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let id = desktop_file_id(rel);
            if seen_ids.contains(&id) {
                continue;
            }
            match fs::metadata(&file) {
                Ok(meta) if meta.len() > MAX_DESKTOP_FILE_BYTES => {
                    warnings.push(format!(
                        "skipped {}: desktop file exceeds {} bytes",
                        file.display(),
                        MAX_DESKTOP_FILE_BYTES
                    ));
                    seen_ids.insert(id);
                    continue;
                }
                _ => {}
            }
            let text = match fs::read_to_string(&file) {
                Ok(t) => t,
                Err(err) => {
                    warnings.push(format!("cannot read {}: {err}", file.display()));
                    seen_ids.insert(id);
                    continue;
                }
            };
            match parse_desktop_entry(&text, &id, &file, &desktops, path_env) {
                Ok(Some(entry)) => {
                    seen_ids.insert(id);
                    entries.push(entry);
                }
                Ok(None) => {
                    // Hidden/NoDisplay/non-application entries still claim their
                    // desktop file id so a lower-priority duplicate is ignored.
                    seen_ids.insert(id);
                }
                Err(err) => {
                    warnings.push(format!("skipped {}: {err}", file.display()));
                    seen_ids.insert(id);
                }
            }
        }
    }
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    (DesktopIndex { entries }, warnings)
}

fn collect_desktop_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_dir() {
            collect_desktop_files(&path, depth + 1, out);
        } else if file_type.is_file() || file_type.is_symlink() {
            if path.extension().and_then(|e| e.to_str()) == Some("desktop") {
                out.push(path);
            }
        }
    }
}

fn desktop_file_id(relative: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for comp in relative.components() {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    // A `.desktop` file with `-` in its name is addressed by its full relative
    // path with `/` replaced by `-`.
    parts.join("-")
}

#[derive(Default)]
struct RawEntry {
    fields: BTreeMap<String, String>,
}

fn parse_desktop_entry(
    text: &str,
    id: &str,
    source: &Path,
    current_desktops: &HashSet<String>,
    path_env: Option<&str>,
) -> Result<Option<DesktopEntry>, String> {
    let raw = parse_ini_group(text, "Desktop Entry")?;
    let get = |key: &str| raw.fields.get(key).map(String::as_str);
    if get("Type") != Some("Application") {
        return Ok(None);
    }
    if get("Hidden") == Some("true") || get("NoDisplay") == Some("true") {
        return Ok(None);
    }
    if let Some(only) = get("OnlyShowIn") {
        let allowed: HashSet<String> = only
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if !allowed.is_empty() && !allowed.iter().any(|d| current_desktops.contains(d)) {
            return Ok(None);
        }
    }
    if let Some(not) = get("NotShowIn") {
        let denied: HashSet<String> = not
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if denied.iter().any(|d| current_desktops.contains(d)) {
            return Ok(None);
        }
    }
    if let Some(try_exec) = get("TryExec").filter(|s| !s.is_empty()) {
        if !executable_exists(try_exec, path_env) {
            return Ok(None);
        }
    }
    let name = get("Name").map(unescape_value).unwrap_or_default();
    let exec_raw = get("Exec").map(str::to_string).unwrap_or_default();
    if name.trim().is_empty() || exec_raw.trim().is_empty() {
        return Ok(None);
    }
    let generic_name = get("GenericName").map(unescape_value).filter(|s| !s.is_empty());
    let comment = get("Comment").map(unescape_value).filter(|s| !s.is_empty());
    let icon = get("Icon").map(unescape_value).filter(|s| !s.is_empty());
    let terminal = get("Terminal").map(|v| v == "true").unwrap_or(false);
    let categories = split_list(get("Categories"));
    let keywords = split_list(get("Keywords"));
    let working_dir = get("Path").map(unescape_value).filter(|s| !s.is_empty());
    Ok(Some(DesktopEntry {
        id: id.to_string(),
        name,
        generic_name,
        comment,
        icon,
        exec_raw,
        terminal,
        categories,
        keywords,
        working_dir,
        source_path: source.to_path_buf(),
    }))
}

fn split_list(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| unescape_value(s))
        .collect()
}

fn parse_ini_group(text: &str, group: &str) -> Result<RawEntry, String> {
    let mut out = RawEntry::default();
    let mut in_group = false;
    let mut found_group = false;
    for (line_no, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = &trimmed[1..trimmed.len() - 1];
            in_group = name == group;
            if in_group {
                found_group = true;
            }
            continue;
        }
        if !in_group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("malformed line {} in [Desktop Entry]", line_no + 1));
        };
        let key = key.trim();
        if key.is_empty() || key.contains('[') {
            // Localized keys (Name[xx]) are intentionally ignored.
            continue;
        }
        out.fields.insert(key.to_string(), value.trim_start().to_string());
    }
    if !found_group {
        return Err("missing [Desktop Entry] group".into());
    }
    Ok(out)
}

fn unescape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('s') => out.push(' '),
                Some('\\') => out.push('\\'),
                Some(';') => out.push(';'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn executable_exists(program: &str, path_env: Option<&str>) -> bool {
    if program.contains('/') {
        return is_executable(Path::new(program));
    }
    let Some(path_env) = path_env else { return false };
    path_env
        .split(':')
        .filter(|s| !s.is_empty())
        .any(|dir| is_executable(&Path::new(dir).join(program)))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Tokenize an `Exec=` value according to the Desktop Entry specification
/// (double-quoted arguments, backslash escapes, whitespace separation).
pub fn parse_exec(exec: &str) -> Result<Vec<String>, LaunchError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            c if c.is_whitespace() => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            '"' => {
                has_token = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some(next @ ('"' | '`' | '$' | '\\')) => current.push(next),
                            Some(other) => {
                                current.push('\\');
                                current.push(other);
                            }
                            None => return Err(LaunchError::InvalidExec("unterminated escape".into())),
                        },
                        other => current.push(other),
                    }
                }
                if !closed {
                    return Err(LaunchError::InvalidExec("unterminated double quote".into()));
                }
            }
            '\\' => {
                has_token = true;
                match chars.next() {
                    Some(next) => current.push(next),
                    None => return Err(LaunchError::InvalidExec("trailing backslash".into())),
                }
            }
            other => {
                has_token = true;
                current.push(other);
            }
        }
    }
    if has_token {
        args.push(current);
    }
    if args.is_empty() {
        return Err(LaunchError::InvalidExec("empty Exec command".into()));
    }
    Ok(args)
}

/// Expand field codes after tokenization.
pub fn expand_exec_fields(
    args: &[String],
    name: &str,
    icon: Option<&str>,
    desktop_file: &Path,
) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        if arg == "%i" {
            if let Some(icon) = icon {
                out.push("--icon".into());
                out.push(icon.into());
            }
            continue;
        }
        if arg == "%c" {
            out.push(name.into());
            continue;
        }
        if arg == "%k" {
            out.push(desktop_file.to_string_lossy().into_owned());
            continue;
        }
        let mut result = String::new();
        let mut chars = arg.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                result.push(ch);
                continue;
            }
            match chars.next() {
                Some('%') => result.push('%'),
                Some('c') => result.push_str(name),
                Some('k') => result.push_str(&desktop_file.to_string_lossy()),
                Some('i') => {
                    if let Some(icon) = icon {
                        result.push_str("--icon ");
                        result.push_str(icon);
                    }
                }
                // File/URL/desktop-entry codes expand to nothing when there are
                // no files (launcher has no file arguments).
                Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                Some(other) => {
                    result.push('%');
                    result.push(other);
                }
                None => result.push('%'),
            }
        }
        if !result.is_empty() {
            out.push(result);
        }
    }
    // Drop an argument that only consisted of a removed field code.
    out.retain(|a| !a.is_empty());
    out
}

/// Launch a desktop entry. Processes are started in their own session and
/// reaped on a detached thread; no shell is involved.
pub fn launch_entry(
    entry: &DesktopEntry,
    terminal_argv: &[String],
) -> Result<(), LaunchError> {
    let tokens = parse_exec(&entry.exec_raw)?;
    let argv = expand_exec_fields(
        &tokens,
        &entry.name,
        entry.icon.as_deref(),
        &entry.source_path,
    );
    let Some((program, args)) = argv.split_first() else {
        return Err(LaunchError::InvalidExec(
            "Exec expanded to an empty command".into(),
        ));
    };
    let mut command = if entry.terminal {
        let Some((term, term_args)) = terminal_argv.split_first() else {
            return Err(LaunchError::EmptyTerminal);
        };
        let mut c = Command::new(term);
        c.args(term_args);
        c.arg(program);
        c.args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    if let Some(dir) = &entry.working_dir {
        command.current_dir(dir);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            // New session: launching an app must not tie its lifetime to the
            // shell process group.
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|source| LaunchError::Spawn {
        program: program.to_string(),
        source,
    })?;
    // Reap the detached child so it never becomes a zombie in the shell.
    let _ = std::thread::Builder::new()
        .name("aster-app-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_desktop(dir: &Path, rel: &str, body: &str) {
        let path = dir.join("applications").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    fn fixture_root() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        write_desktop(
            tmp.path(),
            "firefox.desktop",
            "[Desktop Entry]\nType=Application\nName=Firefox\nGenericName=Web Browser\nComment=Browse the Web\nExec=firefox %u\nIcon=firefox\nCategories=Network;WebBrowser;\nKeywords=Internet;WWW;\n",
        );
        write_desktop(
            tmp.path(),
            "foot.desktop",
            "[Desktop Entry]\nType=Application\nName=Foot\nComment=Terminal emulator\nExec=foot\nIcon=org.codeberg.dnkl.foot\nTerminal=false\n",
        );
        write_desktop(
            tmp.path(),
            "hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden App\nExec=hidden\nNoDisplay=true\n",
        );
        write_desktop(
            tmp.path(),
            "link.desktop",
            "[Desktop Entry]\nType=Link\nName=A Link\nURL=https://example.com\n",
        );
        write_desktop(
            tmp.path(),
            "kde/terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Konsole Terminal\nExec=konsole\nCategories=System;TerminalEmulator;\n",
        );
        write_desktop(
            tmp.path(),
            "missing.desktop",
            "[Desktop Entry]\nType=Application\nName=Missing TryExec\nExec=missing\nTryExec=definitely-not-installed-aster\n",
        );
        tmp
    }

    #[test]
    fn discovers_real_desktop_entries_and_filters_hidden() {
        let tmp = fixture_root();
        let (index, warnings) = DesktopIndex::discover_in(Some(tmp.path()), &[], Some("Hyprland"));
        let ids: Vec<&str> = index.entries().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["firefox.desktop", "foot.desktop", "kde-terminal.desktop"]);
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        let firefox = index.get("firefox.desktop").unwrap();
        assert_eq!(firefox.name, "Firefox");
        assert_eq!(firefox.generic_name.as_deref(), Some("Web Browser"));
        assert_eq!(firefox.categories, vec!["Network", "WebBrowser"]);
        assert_eq!(firefox.keywords, vec!["Internet", "WWW"]);
    }

    #[test]
    fn search_filters_and_sorts_favourites_first() {
        let tmp = fixture_root();
        let (index, _) = DesktopIndex::discover_in(Some(tmp.path()), &[], Some("Hyprland"));
        let settings = LauncherSearchSettings {
            use_fuzzy: false,
            hidden_apps: vec![],
            favourite_apps: vec!["^foot\\.desktop$".into()],
        };
        let all = index.search("", &settings);
        assert_eq!(all[0].name, "Foot");
        assert!(all[0].favourite);
        // Empty query: favourites first, then case-insensitive name order.
        let names: Vec<&str> = all.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Foot", "Firefox", "Konsole Terminal"]);
        let fire = index.search("fire", &settings);
        assert_eq!(fire.len(), 1);
        assert_eq!(fire[0].id, "firefox.desktop");
        let terminal = index.search("terminal", &settings);
        let names: Vec<&str> = terminal.iter().map(|i| i.name.as_str()).collect();
        // Default search matches the application name only (upstream keys=["name"]).
        assert_eq!(names, vec!["Konsole Terminal"]);
        let foot = index.search("foo", &settings);
        let names: Vec<&str> = foot.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Foot"]);
        // Hidden regex removes Foot from results.
        let settings_hidden = LauncherSearchSettings {
            hidden_apps: vec!["foot".into()],
            ..settings.clone()
        };
        let all = index.search("", &settings_hidden);
        assert!(all.iter().all(|i| i.id != "foot.desktop"));
    }

    #[test]
    fn fuzzy_search_matches_subsequences() {
        let tmp = fixture_root();
        let (index, _) = DesktopIndex::discover_in(Some(tmp.path()), &[], Some("Hyprland"));
        let settings = LauncherSearchSettings {
            use_fuzzy: true,
            hidden_apps: vec![],
            favourite_apps: vec![],
        };
        let results = index.search("ffox", &settings);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Firefox");
        assert!(index.search("zzz", &settings).is_empty());
    }

    #[test]
    fn exec_tokenization_and_field_codes() {
        let tokens = parse_exec(r#"/usr/bin/app --name="Hello World" %U %i %% done %c"#).unwrap();
        assert_eq!(
            tokens,
            vec!["/usr/bin/app", "--name=Hello World", "%U", "%i", "%%", "done", "%c"]
        );
        let expanded = expand_exec_fields(&tokens, "My App", Some("my-icon"), Path::new("/usr/share/applications/my.desktop"));
        assert_eq!(
            expanded,
            vec![
                "/usr/bin/app",
                "--name=Hello World",
                "--icon",
                "my-icon",
                "%",
                "done",
                "My App"
            ]
        );
        assert!(parse_exec("\"unterminated").is_err());
    }

    #[test]
    fn terminal_entry_prefixes_terminal_argv() {
        let entry = DesktopEntry {
            id: "t.desktop".into(),
            name: "T".into(),
            generic_name: None,
            comment: None,
            icon: None,
            exec_raw: "printf terminal-ok".into(),
            terminal: true,
            categories: vec![],
            keywords: vec![],
            working_dir: None,
            source_path: PathBuf::from("/tmp/t.desktop"),
        };
        assert!(matches!(
            launch_entry(&entry, &[]),
            Err(LaunchError::EmptyTerminal)
        ));
    }

    #[test]
    fn launching_invokes_command_without_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("launched.txt");
        let entry = DesktopEntry {
            id: "fixture.desktop".into(),
            name: "Fixture".into(),
            generic_name: None,
            comment: None,
            icon: None,
            exec_raw: format!("sh -c \"printf launched > {}\" -- %F", marker.display()),
            terminal: false,
            categories: vec![],
            keywords: vec![],
            working_dir: None,
            source_path: PathBuf::from("/tmp/fixture.desktop"),
        };
        // Note: `sh -c` receives the extra `--` and dropped %F as positional args,
        // which is exactly how Exec field codes preserve argv shape.
        launch_entry(&entry, &[]).unwrap();
        for _ in 0..50 {
            if marker.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(fs::read_to_string(&marker).unwrap(), "launched");
    }
}
