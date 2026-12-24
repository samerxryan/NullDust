//! Startup items: Windows Run keys / Startup folders and macOS LaunchAgents, with safe toggling.
//! Mirrors `electron/services/startup.ts`.

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::models::StartupItem;
use crate::state::AppState;
use crate::util::{locale_cmp, run_command, RunResult};

fn run(file: &str, args: &[String], timeout_ms: u64) -> RunResult {
    run_command(file, args, Duration::from_millis(timeout_ms))
}

/* ---------- impact heuristics ---------- */

fn heavy_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bteams\b|msteams|discord|spotify|steam|epic ?games|\bEA(desktop| app)?\b|\borigin\b|battle\.net|onedrive|dropbox|google ?drive|googledrivefs|adobe|creative ?cloud|\bzoom\b|slack|skype|\bopera\b|edgeautolaunch|msedge|docker|ubisoft|riot|telegram|whatsapp|icloud|nvidia ?broadcast|razer|logi ?options").unwrap()
    })
}

fn light_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)update|updater|helper|crashpad|notifier|securityhealth|\bctfmon\b|\bagent\b|\btray\b|launchd?helper|keystone|bluetooth|audio|realtek|synaptics").unwrap()
    })
}

fn impact_of(name: &str, command: &str) -> &'static str {
    let hay = format!("{name} {command}");
    if heavy_re().is_match(&hay) {
        "high"
    } else if light_re().is_match(&hay) {
        "low"
    } else {
        "medium"
    }
}

fn rank(impact: &str) -> u8 {
    match impact {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

/* ---------- public API ---------- */

#[cfg(windows)]
fn platform_list(state: &AppState) -> Vec<StartupItem> {
    win::list_windows(state)
}

#[cfg(target_os = "macos")]
fn platform_list(state: &AppState) -> Vec<StartupItem> {
    mac::list_mac(state)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_list(_state: &AppState) -> Vec<StartupItem> {
    Vec::new()
}

#[cfg(windows)]
fn platform_set(state: &AppState, id: &str, enabled: bool) -> Result<(), String> {
    win::set_windows(state, id, enabled)
}

#[cfg(target_os = "macos")]
fn platform_set(state: &AppState, id: &str, enabled: bool) -> Result<(), String> {
    mac::set_mac(state, id, enabled)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_set(_state: &AppState, _id: &str, _enabled: bool) -> Result<(), String> {
    Err("Startup items are not supported on this system".to_string())
}

pub fn list_startup(state: &AppState) -> Vec<StartupItem> {
    let mut items = platform_list(state);
    items.sort_by(|a, b| rank(&a.impact).cmp(&rank(&b.impact)).then_with(|| locale_cmp(&a.name, &b.name)));
    items
}

pub fn set_startup(state: &AppState, id: &Value, enabled: &Value) -> Result<Vec<StartupItem>, String> {
    let Some(id) = id.as_str() else { return Err("Invalid request".to_string()) };
    if id.chars().count() > 600 {
        return Err("Invalid request".to_string());
    }
    let Some(enabled) = enabled.as_bool() else { return Err("Invalid request".to_string()) };
    platform_set(state, id, enabled)?;
    Ok(list_startup(state))
}

/* ====================================================================== */
/* Windows                                                                 */
/* ====================================================================== */

#[cfg(windows)]
pub(crate) mod win {
    use std::collections::HashMap;
    use std::fs;
    use std::time::Duration;

    use serde_json::Value;

    use super::{impact_of, run};
    use crate::models::StartupItem;
    use crate::services::registry::{query_key, Hive, RegPath};
    use crate::state::{AppState, WinTarget};
    use crate::util::{
        env_expand, env_nonempty, home_string, join, powershell_path, run_command_with_env, system_root,
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
    const UAC_CANCELLED: i32 = 1223;

    struct WinSource {
        prefix: &'static str,
        run_key: &'static str,
        approved_subkey: String,
        location: &'static str,
        elevated: bool,
    }

    fn sources() -> Vec<WinSource> {
        vec![
            WinSource {
                prefix: "hkcu-run",
                run_key: RUN,
                approved_subkey: format!("{APPROVED}\\Run"),
                location: "Registry (current user)",
                elevated: false,
            },
            WinSource {
                prefix: "hklm-run",
                run_key: RUN,
                approved_subkey: format!("{APPROVED}\\Run"),
                location: "Registry (all users)",
                elevated: true,
            },
            WinSource {
                prefix: "hklm-run32",
                run_key: RUN32,
                approved_subkey: format!("{APPROVED}\\Run32"),
                location: "Registry (all users)",
                elevated: true,
            },
        ]
    }

    /// 02/06 = enabled, 03/07 = disabled: the low bit means "off".
    fn approved_states(hive: Hive, subkey: &str) -> HashMap<String, bool> {
        let mut states: HashMap<String, bool> = HashMap::new();
        if let Some(key) = query_key(&RegPath::new(hive, subkey)) {
            for (name, v) in &key.values {
                if let Some(bytes) = v.as_bytes() {
                    if bytes.len() >= 2 {
                        states.insert(name.to_lowercase(), (bytes[0] & 1) == 0);
                    }
                }
            }
        }
        states
    }

    /// A name read through the registry API may contain replacement characters or stray whitespace.
    fn is_lossless(name: &str) -> bool {
        !name.contains('\u{FFFD}')
            && !name.contains('?')
            && !(name.len() >= 2 && name.starts_with('(') && name.ends_with(')'))
            && name.trim() == name
            && !name.chars().any(|c| (c as u32) < 0x20)
    }

    fn strip_run_ext(name: &str) -> String {
        let lower = name.to_lowercase();
        for ext in [".lnk", ".url", ".bat", ".cmd", ".exe"] {
            if lower.ends_with(ext) {
                return name[..name.len() - ext.len()].to_string();
            }
        }
        name.to_string()
    }

    fn strip_hex_suffix(s: &str) -> Option<usize> {
        let b = s.as_bytes();
        let mut i = b.len();
        while i > 0 && (b[i - 1] as char).is_ascii_hexdigit() {
            i -= 1;
        }
        let hex_len = b.len() - i;
        if hex_len >= 16 && i > 0 && b[i - 1] == b'_' {
            Some(i - 1)
        } else {
            None
        }
    }

    fn first_exe_name(command: &str) -> Option<String> {
        let b = command.as_bytes();
        if b.len() < 4 {
            return None;
        }
        let idx = (0..=b.len() - 4).find(|&i| b[i..i + 4].eq_ignore_ascii_case(b".exe"))?;
        let mut start = idx;
        while start > 0 {
            let c = b[start - 1];
            if c == b'\\' || c == b'/' || c == b'"' {
                break;
            }
            start -= 1;
        }
        if start < idx {
            Some(command[start..idx].to_string())
        } else {
            None
        }
    }

    /// Turns "MicrosoftEdgeAutoLaunch_45AF..." or "electron.app.Notion" into something readable.
    fn pretty_name(value_name: &str, command: &str) -> String {
        let mut name = value_name.to_string();
        if let Some(idx) = strip_hex_suffix(&name) {
            name.truncate(idx);
        }
        const ELECTRON: &str = "electron.app.";
        if name.to_lowercase().starts_with(ELECTRON) {
            name = name[ELECTRON.len()..].to_string();
        }
        if name.eq_ignore_ascii_case("MicrosoftEdgeAutoLaunch") {
            name = "Microsoft Edge".to_string();
        } else if name.eq_ignore_ascii_case("GoogleChromeAutoLaunch") {
            name = "Google Chrome".to_string();
        }
        if name.trim().is_empty() {
            name = first_exe_name(command).unwrap_or_else(|| value_name.to_string());
        }
        name
    }

    pub(crate) fn resolve_shortcut(full: &str) -> Option<(String, String)> {
        let script = "$ErrorActionPreference='Stop'; $s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:NULLDUST_PATH); [pscustomobject]@{ t = [string]$s.TargetPath; a = [string]$s.Arguments } | ConvertTo-Json -Compress";
        let ps = powershell_path();
        let args: Vec<String> = vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-Command".into(),
            script.into(),
        ];
        let res = run_command_with_env(&ps, &args, &[("NULLDUST_PATH", full)], Duration::from_millis(8000));
        if !res.ok {
            return None;
        }
        let v: Value = serde_json::from_str(res.stdout.trim()).ok()?;
        let t = v.get("t").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let a = v.get("a").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if t.is_empty() {
            None
        } else {
            Some((t, a))
        }
    }

    fn hive_prefix(h: Hive) -> &'static str {
        match h {
            Hive::Hkcu => "HKCU",
            Hive::Hklm => "HKLM",
        }
    }

    fn hive_from_prefix(s: &str) -> Hive {
        if s == "HKCU" {
            Hive::Hkcu
        } else {
            Hive::Hklm
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list_folder(
        dir: &str,
        approved_subkey: &str,
        prefix: &str,
        location: &str,
        elevated: bool,
        items: &mut Vec<StartupItem>,
        state: &AppState,
    ) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        let hive = if elevated { Hive::Hklm } else { Hive::Hkcu };
        let states = approved_states(hive, approved_subkey);
        for file in names {
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let full = join(dir, &[&file]);
            let mut command = full.clone();
            if file.to_lowercase().ends_with(".lnk") {
                if let Some((target, args)) = resolve_shortcut(&full) {
                    command = if !args.is_empty() { format!("\"{target}\" {args}") } else { target };
                }
            }
            let name = strip_run_ext(&file);
            let id = format!("win:{prefix}:{file}");
            let can_toggle = is_lossless(&file);
            if can_toggle {
                let mut s = state.startup.lock().unwrap_or_else(|e| e.into_inner());
                s.win_targets.insert(
                    id.clone(),
                    WinTarget {
                        approved_hive: hive_prefix(hive),
                        approved_subkey: approved_subkey.to_string(),
                        value_name: file.clone(),
                        elevated,
                    },
                );
            }
            items.push(StartupItem {
                id,
                name: name.clone(),
                command: command.clone(),
                location: location.to_string(),
                enabled: states.get(&file.to_lowercase()).copied().unwrap_or(true),
                impact: impact_of(&name, &command).to_string(),
                can_toggle,
                needs_admin: elevated,
            });
        }
    }

    pub(super) fn list_windows(state: &AppState) -> Vec<StartupItem> {
        {
            let mut s = state.startup.lock().unwrap_or_else(|e| e.into_inner());
            s.win_targets.clear();
        }
        let mut items: Vec<StartupItem> = Vec::new();
        for src in sources() {
            let hive = if src.prefix.starts_with("hkcu") { Hive::Hkcu } else { Hive::Hklm };
            let states = approved_states(hive, &src.approved_subkey);
            let Some(kd) = query_key(&RegPath::new(hive, src.run_key)) else { continue };
            for (value_name, v) in &kd.values {
                let Some(raw) = v.as_str() else { continue };
                if raw.is_empty() {
                    continue;
                }
                let command = env_expand(raw);
                let id = format!("win:{}:{}", src.prefix, value_name);
                let can_toggle = is_lossless(value_name);
                if can_toggle {
                    let mut s = state.startup.lock().unwrap_or_else(|e| e.into_inner());
                    s.win_targets.insert(
                        id.clone(),
                        WinTarget {
                            approved_hive: hive_prefix(hive),
                            approved_subkey: src.approved_subkey.clone(),
                            value_name: (*value_name).clone(),
                            elevated: src.elevated,
                        },
                    );
                }
                items.push(StartupItem {
                    id,
                    name: pretty_name(value_name, &command),
                    command: command.clone(),
                    location: src.location.to_string(),
                    enabled: states.get(&value_name.to_lowercase()).copied().unwrap_or(true),
                    impact: impact_of(value_name, &command).to_string(),
                    can_toggle,
                    needs_admin: src.elevated,
                });
            }
        }

        let appdata = env_nonempty("APPDATA").unwrap_or_else(|| join(&home_string(), &["AppData", "Roaming"]));
        let program_data = env_nonempty("ProgramData").unwrap_or_else(|| "C:\\ProgramData".to_string());
        let folder_tail = ["Microsoft", "Windows", "Start Menu", "Programs", "Startup"];
        list_folder(
            &join(&appdata, &folder_tail),
            &format!("{APPROVED}\\StartupFolder"),
            "folder",
            "Startup folder",
            false,
            &mut items,
            state,
        );
        list_folder(
            &join(&program_data, &folder_tail),
            &format!("{APPROVED}\\StartupFolder"),
            "folder-all",
            "Startup folder (all users)",
            true,
            &mut items,
            state,
        );
        items
    }

    /// Quotes one argument so CommandLineToArgvW reads it back unchanged.
    fn win_arg(a: &str) -> String {
        if !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || c == '"') {
            return a.to_string();
        }
        let mut out = String::new();
        out.push('"');
        let chars: Vec<char> = a.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '\\' {
                let mut j = i;
                while j < chars.len() && chars[j] == '\\' {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '"' {
                    for _ in 0..(j - i) * 2 {
                        out.push('\\');
                    }
                    out.push('"');
                    i = j + 1;
                } else if j == chars.len() {
                    for _ in 0..(j - i) * 2 {
                        out.push('\\');
                    }
                    i = j;
                } else {
                    for _ in 0..(j - i) {
                        out.push('\\');
                    }
                    i = j;
                }
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        out.push('"');
        out
    }

    /// PowerShell single-quoted literal; PowerShell also treats typographic single quotes as quotes.
    fn ps_literal(s: &str) -> String {
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                out.push(c);
            }
            out.push(c);
        }
        out.push('\'');
        out
    }

    enum Elevated {
        Done,
        Cancelled,
    }

    /// Runs one program elevated (UAC prompt) and waits for it.
    fn run_elevated(file: &str, args: &[String]) -> Elevated {
        let arg_line = args.iter().map(|a| win_arg(a)).collect::<Vec<_>>().join(" ");
        let script = format!(
            "$ErrorActionPreference = 'Stop'; try {{ $p = Start-Process -FilePath {} -ArgumentList {} -Verb RunAs -WindowStyle Hidden -PassThru }} catch {{ exit {UAC_CANCELLED} }}; $null = $p.Handle; $p.WaitForExit(); exit 0",
            ps_literal(file),
            ps_literal(&arg_line)
        );
        let powershell = powershell_path();
        let ps_args: Vec<String> = vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script];
        let res = run(&powershell, &ps_args, 180_000);
        if res.code == Some(UAC_CANCELLED) {
            Elevated::Cancelled
        } else {
            Elevated::Done
        }
    }

    fn reg_view() -> Vec<String> {
        if env_nonempty("PROCESSOR_ARCHITEW6432").is_some() {
            vec!["/reg:64".to_string()]
        } else {
            Vec::new()
        }
    }

    pub(super) fn set_windows(state: &AppState, id: &str, enabled: bool) -> Result<(), String> {
        let empty = state.startup.lock().unwrap_or_else(|e| e.into_inner()).win_targets.is_empty();
        if empty {
            list_windows(state);
        }
        let target = state
            .startup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .win_targets
            .get(id)
            .cloned()
            .ok_or_else(|| "This item cannot be changed from NullDust".to_string())?;

        // Same 12-byte value Task Manager writes; deleting it would also mean "enabled".
        let mut data = String::from(if enabled { "02" } else { "03" });
        data.push_str(&"0".repeat(22));
        let approved_key = format!("{}\\{}", target.approved_hive, target.approved_subkey);
        let mut args: Vec<String> = vec![
            "add".into(),
            approved_key,
            "/v".into(),
            target.value_name.clone(),
            "/t".into(),
            "REG_BINARY".into(),
            "/d".into(),
            data,
            "/f".into(),
        ];
        args.extend(reg_view());
        let reg_exe = join(&system_root(), &["System32", "reg.exe"]);
        let mut cancelled = false;
        if target.elevated {
            cancelled = matches!(run_elevated(&reg_exe, &args), Elevated::Cancelled);
        } else {
            let _ = run(&reg_exe, &args, 15_000);
        }

        // the registry is the source of truth: whatever the exit codes said, check what is actually stored now
        let now = approved_states(hive_from_prefix(target.approved_hive), &target.approved_subkey)
            .get(&target.value_name.to_lowercase())
            .copied()
            .unwrap_or(true);
        if now == enabled {
            return Ok(());
        }
        if cancelled {
            return Err("Permission was not given in the Windows prompt, so nothing changed".to_string());
        }
        Err(if target.elevated {
            "Windows did not allow the change. Try again and choose Yes in the permission prompt.".to_string()
        } else {
            "Windows did not allow the change".to_string()
        })
    }
}

/* ====================================================================== */
/* macOS                                                                   */
/* ====================================================================== */

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::sync::OnceLock;
    use std::time::Duration;

    use regex::Regex;
    use serde_json::Value;

    use super::{impact_of, run};
    use crate::models::StartupItem;
    use crate::state::{AppState, MacTarget};
    use crate::util::{base_name, home_string, join, mtime_ms};

    fn safe_label() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,200}$").unwrap())
    }

    fn safe_plist() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 ._-]{0,200}\.plist$").unwrap())
    }

    fn uid() -> u32 {
        unsafe { libc::getuid() }
    }

    fn read_plist(file: &str) -> Option<serde_json::Map<String, Value>> {
        let res = run("/usr/bin/plutil", &["-convert".into(), "json".into(), "-o".into(), "-".into(), file.into()], 8000);
        if !res.ok {
            return None;
        }
        match serde_json::from_str::<Value>(&res.stdout) {
            Ok(Value::Object(m)) => Some(m),
            _ => None,
        }
    }

    fn loaded_labels() -> HashSet<String> {
        let res = run("/bin/launchctl", &["list".into()], 15_000);
        let mut labels = HashSet::new();
        for line in res.stdout.lines().skip(1) {
            if let Some(label) = line.split('\t').nth(2) {
                let l = label.trim();
                if !l.is_empty() {
                    labels.insert(l.to_string());
                }
            }
        }
        labels
    }

    /// launchd's persistent enable/disable overrides for this user's GUI domain.
    fn disabled_overrides() -> HashMap<String, bool> {
        let res = run("/bin/launchctl", &["print-disabled".into(), format!("gui/{}", uid())], 15_000);
        let mut map = HashMap::new();
        let re = Regex::new(r#""([^"]+)"\s*=>\s*(\w+)"#).unwrap();
        for cap in re.captures_iter(&res.stdout) {
            let label = cap[1].to_string();
            let v = &cap[2];
            map.insert(label, v == "disabled" || v == "true");
        }
        map
    }

    fn js_string(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => "null".to_string(),
            other => other.to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn list_mac_dir(
        dir: &str,
        prefix: &str,
        location: &str,
        elevated: bool,
        loaded: &HashSet<String>,
        overrides: &HashMap<String, bool>,
        items: &mut Vec<StartupItem>,
        state: &AppState,
    ) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        let names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".plist"))
            .collect();
        for file in names {
            let full = join(dir, &[&file]);
            match fs::symlink_metadata(&full) {
                Ok(m) if !m.file_type().is_symlink() => {}
                _ => continue,
            }
            let Some(plist) = read_plist(&full) else { continue };
            let label = match plist.get("Label") {
                Some(Value::String(s)) => s.clone(),
                _ => file.strip_suffix(".plist").unwrap_or(&file).to_string(),
            };
            let argv: Vec<String> = match plist.get("ProgramArguments") {
                Some(Value::Array(a)) => a.iter().map(js_string).collect(),
                _ => Vec::new(),
            };
            let program = match plist.get("Program") {
                Some(Value::String(s)) => s.clone(),
                _ => argv.first().cloned().unwrap_or_default(),
            };
            let command = if !argv.is_empty() { argv.join(" ") } else { program.clone() };
            let override_v = overrides.get(&label).copied();
            let enabled = loaded.contains(&label)
                || match override_v {
                    Some(v) => !v,
                    None => plist.get("Disabled") != Some(&Value::Bool(true)),
                };
            let id = format!("mac:{prefix}:{label}");
            // Elevated commands are built from the label and file name, so only plain ones qualify.
            let can_toggle = !elevated || (safe_label().is_match(&label) && safe_plist().is_match(&file));
            if can_toggle {
                let mut s = state.startup.lock().unwrap_or_else(|e| e.into_inner());
                s.mac_targets.insert(id.clone(), MacTarget { label: label.clone(), plist: full.clone(), elevated });
            }
            items.push(StartupItem {
                id,
                name: mac_name(&label, &program),
                command: command.clone(),
                location: location.to_string(),
                enabled,
                impact: impact_of(&label, &command).to_string(),
                can_toggle,
                needs_admin: elevated,
            });
        }
    }

    fn mac_name(label: &str, program: &str) -> String {
        let re = Regex::new(r"/([^/]+)\.app/").unwrap();
        if let Some(cap) = re.captures(program) {
            return cap[1].to_string();
        }
        let parts: Vec<&str> = label.split('.').collect();
        if parts.len() > 2 {
            let joined = parts[2..].join(" ");
            if !joined.is_empty() {
                return joined;
            }
        }
        label.to_string()
    }

    pub(super) fn list_mac(state: &AppState) -> Vec<StartupItem> {
        {
            let mut s = state.startup.lock().unwrap_or_else(|e| e.into_inner());
            s.mac_targets.clear();
        }
        let loaded = loaded_labels();
        let overrides = disabled_overrides();
        let mut items = Vec::new();
        list_mac_dir(
            &join(&home_string(), &["Library", "LaunchAgents"]),
            "user",
            "LaunchAgents",
            false,
            &loaded,
            &overrides,
            &mut items,
            state,
        );
        list_mac_dir(
            "/Library/LaunchAgents",
            "system",
            "LaunchAgents (all users)",
            true,
            &loaded,
            &overrides,
            &mut items,
            state,
        );
        items
    }

    fn sh_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    fn apple_script_string(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub(super) fn set_mac(state: &AppState, id: &str, enabled: bool) -> Result<(), String> {
        let empty = state.startup.lock().unwrap_or_else(|e| e.into_inner()).mac_targets.is_empty();
        if empty {
            list_mac(state);
        }
        let target = state
            .startup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mac_targets
            .get(id)
            .cloned()
            .ok_or_else(|| "This item cannot be changed from NullDust".to_string())?;

        // LaunchAgents (also the all-users ones) run in each user's GUI domain, not in "system".
        let domain = format!("gui/{}", uid());
        let service = format!("{domain}/{}", target.label);
        // enable/disable persists across logins; bootstrap/bootout applies it right now.
        let persist = run("/bin/launchctl", &[if enabled { "enable".into() } else { "disable".into() }, service.clone()], 15_000);
        if persist.ok {
            let args = if enabled {
                vec!["bootstrap".to_string(), domain.clone(), target.plist.clone()]
            } else {
                vec!["bootout".to_string(), domain.clone(), target.plist.clone()]
            };
            let _ = run("/bin/launchctl", &args, 15_000);
            return Ok(());
        }
        if !target.elevated {
            return Err("macOS did not allow this change".to_string());
        }
        if !safe_label().is_match(&target.label) || !safe_plist().is_match(&base_name(&target.plist)) {
            return Err("This item cannot be changed from NullDust".to_string());
        }
        let cmd = if enabled {
            format!(
                "/bin/launchctl enable {} && (/bin/launchctl bootstrap {} {} || true)",
                sh_quote(&service),
                sh_quote(&domain),
                sh_quote(&target.plist)
            )
        } else {
            format!(
                "/bin/launchctl disable {} && (/bin/launchctl bootout {} {} || true)",
                sh_quote(&service),
                sh_quote(&domain),
                sh_quote(&target.plist)
            )
        };
        let script = format!("do shell script {} with administrator privileges", apple_script_string(&cmd));
        let res = run("/usr/bin/osascript", &["-e".into(), script], 180_000);
        if !res.ok {
            return Err("macOS did not allow the change".to_string());
        }
        Ok(())
    }

    #[allow(dead_code)]
    fn _mtime_unused() -> i64 {
        let _ = mtime_ms;
        let _ = Duration::from_millis(1);
        0
    }
}
