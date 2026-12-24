//! Installed apps and uninstalling them. Mirrors `electron/services/apps.ts`:
//! Windows reads the registry `Uninstall` keys, macOS scans `/Applications` and `~/Applications`.

use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::models::{InstalledApp, UninstallResult};
use crate::state::AppState;
use crate::util::locale_cmp;

fn short_hash(s: &str) -> String {
    let mut h = Sha1::new();
    h.update(s.as_bytes());
    let out = h.finalize();
    crate::util::hex_encode(&out[..8])
}

fn empty_result(message: &str) -> UninstallResult {
    UninstallResult { ok: false, message: message.to_string() }
}

/* ---------- Windows ---------- */

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    use regex::Regex;
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    use super::short_hash;
    use crate::models::{InstalledApp, UninstallResult};
    use crate::services::registry::{query_tree, Hive, RegKeyData, RegPath};
    use crate::services::walk::map_limit;
    use crate::state::AppState;
    use crate::util::{days_from_civil, env_expand, path_root, resolve_path, DAY_MS};

    const UNINSTALL: &str = r"Microsoft\Windows\CurrentVersion\Uninstall";

    fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
        cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
    }

    fn str_val(key: &RegKeyData, name: &str) -> Option<String> {
        let v = key.values.get(name)?.as_str()?.trim();
        if v.is_empty() {
            None
        } else {
            Some(v.to_string())
        }
    }

    fn dword(key: &RegKeyData, name: &str) -> Option<u32> {
        key.values.get(name)?.as_u32()
    }

    /// Local timezone offset east of UTC in minutes (daylight saving applied when Windows reports it).
    fn local_offset_minutes() -> i64 {
        unsafe {
            let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
            let id = GetTimeZoneInformation(&mut tz);
            // 2 = TIME_ZONE_ID_DAYLIGHT, 1 = TIME_ZONE_ID_STANDARD
            let extra = if id == 2 { tz.DaylightBias } else if id == 1 { tz.StandardBias } else { 0 };
            -((tz.Bias + extra) as i64)
        }
    }

    /// `YYYYMMDD` registry install date -> local midnight epoch ms (like `new Date(y, m - 1, d).getTime()`).
    fn parse_install_date(s: Option<&str>) -> Option<i64> {
        let s = s?;
        let b = s.as_bytes();
        if b.len() != 8 || !b.iter().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let y: i64 = s[0..4].parse().ok()?;
        let mo: i64 = s[4..6].parse().ok()?;
        let d: i64 = s[6..8].parse().ok()?;
        // JS Date rolls months and days outside their ranges over.
        let total_months = y * 12 + (mo - 1);
        let yy = total_months.div_euclid(12);
        let mm = total_months.rem_euclid(12) + 1;
        let days = days_from_civil(yy, mm, 1) + (d - 1);
        let wall_ms = days * DAY_MS;
        let t = wall_ms - local_offset_minutes() * 60_000;
        if t > 0 {
            Some(t)
        } else {
            None
        }
    }

    fn is_file(p: &str) -> bool {
        fs::metadata(p).map(|m| m.is_file()).unwrap_or(false)
    }

    /// `"C:\X\x.exe",0` -> `C:\X\x.exe`; DLL icons are skipped because only their generic icon can be shown.
    fn from_display_icon(raw: Option<&str>) -> Option<String> {
        static INDEX: OnceLock<Regex> = OnceLock::new();
        static QUOTED: OnceLock<Regex> = OnceLock::new();
        static DRIVE: OnceLock<Regex> = OnceLock::new();
        static IMAGE: OnceLock<Regex> = OnceLock::new();
        let raw = raw?;
        let trimmed = raw.trim();
        let no_index = re(&INDEX, r",\s*-?\d+$").replace(trimmed, "");
        let mut p = no_index.trim();
        if let Some(caps) = re(&QUOTED, r#"^"([^"]+)"$"#).captures(p) {
            p = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        }
        let expanded = env_expand(p);
        if !re(&DRIVE, r"^[a-zA-Z]:\\").is_match(&expanded) || !re(&IMAGE, r"(?i)\.(exe|ico|png)$").is_match(&expanded) {
            return None;
        }
        if is_file(&expanded) {
            Some(expanded)
        } else {
            None
        }
    }

    fn not_main_exe() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        re(
            &RE,
            r"(?i)unins|uninst|setup|install|update|crash|helper|elevat|notif|squirrel|reporter|launcher_?stub|vcredist|dotnet",
        )
    }

    fn generic_words() -> &'static [&'static str] {
        &[
            "microsoft", "windows", "runtime", "redistributable", "tools", "update", "driver", "support", "software",
            "edition", "version", "application", "desktop", "client", "the", "for", "and", "x64", "x86", "bit", "app",
            "service", "services",
        ]
    }

    fn squash(s: &str) -> String {
        s.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit()).collect()
    }

    struct ExeEntry {
        file: String,
        size: u64,
    }

    fn exes_in(dir: &str) -> Vec<ExeEntry> {
        let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_lowercase().ends_with(".exe") || not_main_exe().is_match(&name) {
                continue;
            }
            let file = entry.path().to_string_lossy().to_string();
            if let Ok(m) = fs::metadata(&file) {
                out.push(ExeEntry { file, size: m.len() });
            }
        }
        out
    }

    fn pick_largest(list: &[ExeEntry]) -> Option<String> {
        let mut best: Option<&ExeEntry> = None;
        for e in list {
            // JS sort is stable: on equal sizes the earlier entry wins.
            if best.map(|b| e.size > b.size).unwrap_or(true) {
                best = Some(e);
            }
        }
        best.map(|e| e.file.clone())
    }

    /// The app's own exe in its install folder (or one level below), matched by name, largest first.
    fn main_exe(location: Option<&str>, app_name: &str) -> Option<String> {
        static DRIVE: OnceLock<Regex> = OnceLock::new();
        let location = location?;
        if !re(&DRIVE, r"^[a-zA-Z]:\\").is_match(location) {
            return None;
        }
        let dir = resolve_path(location);
        let top = exes_in(&dir);
        let mut all: Vec<ExeEntry> = Vec::new();
        for e in &top {
            all.push(ExeEntry { file: e.file.clone(), size: e.size });
        }
        if path_root(&dir) != dir {
            if let Ok(rd) = fs::read_dir(&dir) {
                let subs: Vec<String> = rd
                    .flatten()
                    .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                    .take(12)
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect();
                for sub in subs {
                    for e in exes_in(&crate::util::join(&dir, &[&sub])) {
                        all.push(e);
                    }
                }
            }
        }
        static SPLIT: OnceLock<Regex> = OnceLock::new();
        let digits = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_digit());
        let words: Vec<String> = re(&SPLIT, r"[\s\-_.()]+")
            .split(app_name)
            .map(squash)
            .filter(|w| w.len() >= 3 && !digits(w) && !generic_words().contains(&w.as_str()))
            .collect();
        let full = squash(app_name);
        let matches: Vec<&ExeEntry> = all
            .iter()
            .filter(|e| {
                let base = squash(&Path::new(&e.file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
                if base.len() < 3 {
                    return false;
                }
                full.contains(&base) || (full.len() >= 3 && base.contains(&full)) || words.iter().any(|w| base.contains(w.as_str()))
            })
            .collect();
        if !matches.is_empty() {
            let owned: Vec<ExeEntry> = matches.iter().map(|e| ExeEntry { file: e.file.clone(), size: e.size }).collect();
            return pick_largest(&owned);
        }
        if top.len() == 1 {
            Some(top[0].file.clone())
        } else {
            None
        }
    }

    struct WinEntry {
        app: InstalledApp,
        command: Option<String>,
        display_icon: Option<String>,
        score: i32,
    }

    pub(super) fn list_windows(state: &AppState) -> Vec<InstalledApp> {
        static RELEASE: OnceLock<Regex> = OnceLock::new();
        let roots = [
            RegPath::new(Hive::Hklm, &format!(r"SOFTWARE\{UNINSTALL}")),
            RegPath::new(Hive::Hklm, &format!(r"SOFTWARE\WOW6432Node\{UNINSTALL}")),
            RegPath::new(Hive::Hkcu, &format!(r"Software\{UNINSTALL}")),
        ];
        let mut entries: Vec<WinEntry> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for root in &roots {
            for key in query_tree(root) {
                let Some(name) = str_val(&key, "DisplayName") else { continue };
                if dword(&key, "SystemComponent") == Some(1) {
                    continue;
                }
                if str_val(&key, "ParentKeyName").is_some() {
                    continue;
                }
                if let Some(release) = str_val(&key, "ReleaseType") {
                    if re(&RELEASE, r"(?i)update|hotfix").is_match(&release) {
                        continue;
                    }
                }
                let command = str_val(&key, "UninstallString").or_else(|| str_val(&key, "QuietUninstallString"));
                let kb = dword(&key, "EstimatedSize");
                let location = str_val(&key, "InstallLocation").map(|s| {
                    let s = s.strip_prefix('"').unwrap_or(&s);
                    s.strip_suffix('"').unwrap_or(s).to_string()
                });
                let app = InstalledApp {
                    id: format!("win:{}", short_hash(&key.path.to_lowercase())),
                    name: name.clone(),
                    version: str_val(&key, "DisplayVersion"),
                    publisher: str_val(&key, "Publisher"),
                    size: kb.map(|k| k as u64 * 1024),
                    installed: parse_install_date(str_val(&key, "InstallDate").as_deref()),
                    last_used: None,
                    path: location,
                    icon_path: None,
                    can_uninstall: command.is_some() && dword(&key, "NoRemove") != Some(1),
                };
                let score = if app.size.is_some() { 2 } else { 0 }
                    + if command.is_some() { 4 } else { 0 }
                    + if app.publisher.is_some() { 1 } else { 0 };
                let dedupe = format!("{}|{}", name.to_lowercase(), app.version.clone().unwrap_or_default());
                let entry = WinEntry { app, command, display_icon: str_val(&key, "DisplayIcon"), score };
                if let Some(&i) = index.get(&dedupe) {
                    if score > entries[i].score {
                        entries[i] = entry;
                    }
                } else {
                    index.insert(dedupe, entries.len());
                    entries.push(entry);
                }
            }
        }
        // Resolve icons in parallel, then store commands so the renderer only ever sends ids.
        let icons: Vec<Option<String>> = map_limit(&entries, 8, |e, _| {
            from_display_icon(e.display_icon.as_deref()).or_else(|| main_exe(e.app.path.as_deref(), &e.app.name))
        });
        let mut apps = Vec::with_capacity(entries.len());
        let mut guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
        guard.win_commands.clear();
        for (mut entry, icon) in entries.into_iter().zip(icons.into_iter()) {
            entry.app.icon_path = icon;
            if entry.app.can_uninstall {
                if let Some(cmd) = &entry.command {
                    guard.win_commands.insert(entry.app.id.clone(), cmd.clone());
                }
            }
            apps.push(entry.app);
        }
        apps
    }

    fn msiexec_re() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        re(&RE, r"(?i)^(\S*msiexec(?:\.exe)?\s+)/I(\s*\{)")
    }

    fn exe_head_re() -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        re(&RE, r"(?i)^(.+?\.exe)(\s|$)")
    }

    /// Makes a registry uninstall string runnable through cmd.exe.
    fn normalize_command(raw: &str) -> String {
        let mut cmd = raw.trim().to_string();
        // MsiExec /I opens the repair/modify wizard; /X is the actual uninstall.
        cmd = msiexec_re().replace(&cmd, "${1}/X${2}").into_owned();
        if !cmd.starts_with('"') {
            // Unquoted "C:\Program Files\Foo\uninst.exe /S" would split at the first space.
            if let Some(caps) = exe_head_re().captures(&cmd) {
                let exe = caps.get(1).map(|m| m.as_str().to_string()).unwrap_or_default();
                let rest: String = cmd[exe.len()..].to_string();
                if exe.contains(' ') && std::path::Path::new(&exe).exists() {
                    cmd = format!("\"{exe}\"{rest}");
                }
            }
        }
        cmd
    }

    pub(super) fn uninstall_windows(state: &AppState, id: &str) -> UninstallResult {
        let existing = {
            let guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
            if guard.win_commands.is_empty() {
                None
            } else {
                Some(guard.win_commands.values().next().cloned())
            }
        };
        if existing.is_none() {
            list_windows(state);
        }
        let command = {
            let guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
            guard.win_commands.get(id).cloned()
        };
        let Some(command) = command else {
            return UninstallResult { ok: false, message: "This app has no uninstaller".to_string() };
        };
        // `cmd /d /s /c "<command>"`: the command is a registry-sourced string; renderer input never reaches it.
        let normalized = normalize_command(&command);
        let mut cmd = Command::new("cmd.exe");
        cmd.raw_arg("/d /s /c \"");
        cmd.raw_arg(&normalized);
        cmd.raw_arg("\"");
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        match cmd.spawn() {
            // Dropping the handle leaves the detached uninstaller running.
            Ok(_child) => UninstallResult { ok: true, message: "The uninstaller is open".to_string() },
            Err(_) => UninstallResult { ok: false, message: "Could not start the uninstaller".to_string() },
        }
    }
}

/* ---------- macOS ---------- */

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::time::Duration;

    use regex::Regex;
    use serde_json::Value;

    use super::short_hash;
    use crate::models::{InstalledApp, UninstallResult};
    use crate::services::walk::map_limit;
    use crate::state::AppState;
    use crate::util::{base_name, birthtime_ms, epoch_ms_from_parts, home_string, join, resolve_path, run_command};

    fn run(file: &str, args: &[String], timeout_ms: u64) -> crate::util::RunResult {
        run_command(file, args, Duration::from_millis(timeout_ms))
    }

    #[derive(Clone)]
    struct MacBundle {
        path: String,
        name: String,
        bundle_id: Option<String>,
        version: Option<String>,
    }

    fn find_app_bundles() -> Vec<String> {
        let roots = ["/Applications".to_string(), join(&home_string(), &["Applications"])];
        let mut found = Vec::new();
        for root in &roots {
            let Ok(rd) = fs::read_dir(root) else { continue };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if !ft.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let full = join(root, &[&name]);
                if name.ends_with(".app") {
                    found.push(full);
                    continue;
                }
                // Vendors often nest apps one level down, e.g. /Applications/Adobe Photoshop 2025/Adobe Photoshop 2025.app.
                if name == "Utilities" {
                    continue;
                }
                if let Ok(sub_rd) = fs::read_dir(&full) {
                    for sub in sub_rd.flatten() {
                        let Ok(sft) = sub.file_type() else { continue };
                        if sft.is_dir() {
                            let sname = sub.file_name().to_string_lossy().to_string();
                            if sname.ends_with(".app") {
                                found.push(join(&full, &[&sname]));
                            }
                        }
                    }
                }
            }
        }
        found
    }

    fn fallback_name(app_path: &str) -> String {
        let base = base_name(app_path);
        base.strip_suffix(".app").unwrap_or(&base).to_string()
    }

    fn read_bundle(app_path: &str) -> MacBundle {
        let fallback = fallback_name(app_path);
        let plist = join(app_path, &["Contents", "Info.plist"]);
        let res = run(
            "/usr/bin/plutil",
            &["-convert".into(), "json".into(), "-o".into(), "-".into(), plist],
            8000,
        );
        if !res.ok {
            return MacBundle { path: app_path.to_string(), name: fallback, bundle_id: None, version: None };
        }
        let parsed: Option<Value> = serde_json::from_str(res.stdout.trim()).ok();
        let Some(Value::Object(info)) = parsed else {
            return MacBundle { path: app_path.to_string(), name: fallback, bundle_id: None, version: None };
        };
        let s = |k: &str| -> Option<String> {
            match info.get(k) {
                Some(Value::String(v)) if !v.is_empty() => Some(v.clone()),
                _ => None,
            }
        };
        MacBundle {
            path: app_path.to_string(),
            name: s("CFBundleDisplayName").unwrap_or(fallback),
            bundle_id: s("CFBundleIdentifier"),
            version: s("CFBundleShortVersionString").or_else(|| s("CFBundleVersion")),
        }
    }

    fn du_sizes(paths: &[String]) -> HashMap<String, u64> {
        static LINE: OnceLock<Regex> = OnceLock::new();
        let re = LINE.get_or_init(|| Regex::new(r"^(\d+)\t(.+)$").unwrap());
        let chunks: Vec<Vec<String>> = paths.chunks(25).map(|c| c.to_vec()).collect();
        let results = map_limit(&chunks, 3, |chunk, _| {
            let mut args = vec!["-sk".to_string()];
            args.extend(chunk.iter().cloned());
            run("/usr/bin/du", &args, 45000).stdout
        });
        let mut sizes = HashMap::new();
        for out in results {
            for line in out.split('\n') {
                if let Some(caps) = re.captures(line) {
                    let n: u64 = caps[1].parse().unwrap_or(0);
                    let p = caps[2].to_string();
                    sizes.insert(p, n.saturating_mul(1024));
                }
            }
        }
        sizes
    }

    fn last_used_dates(paths: &[String]) -> HashMap<String, i64> {
        static DATE: OnceLock<Regex> = OnceLock::new();
        let re = DATE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2}) (\d{2}:\d{2}:\d{2}) ([+-]\d{2})(\d{2})$").unwrap());
        let chunks: Vec<Vec<String>> = paths.chunks(50).map(|c| c.to_vec()).collect();
        let results = map_limit(&chunks, 2, |chunk, _| {
            let mut args = vec!["-raw".to_string(), "-name".to_string(), "kMDItemLastUsedDate".to_string()];
            args.extend(chunk.iter().cloned());
            run("/usr/bin/mdls", &args, 20000).stdout
        });
        let mut dates = HashMap::new();
        for (chunk, out) in chunks.iter().zip(results.iter()) {
            // With several files and -raw, mdls separates the values with NUL.
            let values: Vec<&str> = out.split('\0').collect();
            if values.len() < chunk.len() {
                continue;
            }
            for (i, p) in chunk.iter().enumerate() {
                let Some(caps) = re.captures(values[i].trim()) else { continue };
                let date = &caps[1];
                let time = &caps[2];
                let sign = if &caps[3] == "-" { -1i64 } else { 1i64 };
                let hh: i64 = caps[3][1..].parse().unwrap_or(0);
                let mm: i64 = caps[4].parse().unwrap_or(0);
                let offset = sign * (hh * 60 + mm);
                let y: i64 = date[0..4].parse().unwrap_or(0);
                let mo: i64 = date[5..7].parse().unwrap_or(0);
                let d: i64 = date[8..10].parse().unwrap_or(0);
                let h: i64 = time[0..2].parse().unwrap_or(0);
                let mi: i64 = time[3..5].parse().unwrap_or(0);
                let s: i64 = time[6..8].parse().unwrap_or(0);
                dates.insert(p.clone(), epoch_ms_from_parts(y, mo, d, h, mi, s, offset));
            }
        }
        dates
    }

    pub(super) fn list_mac(state: &AppState) -> Vec<InstalledApp> {
        let bundle_paths = find_app_bundles();
        // Bundles, sizes and last-used dates are fetched concurrently, like the original Promise.all.
        let (bundles, sizes, used) = std::thread::scope(|scope| {
            let b = scope.spawn(|| map_limit(&bundle_paths, 8, |p, _| read_bundle(p)));
            let s = scope.spawn(|| du_sizes(&bundle_paths));
            let u = scope.spawn(|| last_used_dates(&bundle_paths));
            (
                b.join().unwrap_or_default(),
                s.join().unwrap_or_default(),
                u.join().unwrap_or_default(),
            )
        });
        let mut apps = Vec::with_capacity(bundles.len());
        let mut guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
        guard.mac_paths.clear();
        for b in bundles {
            let is_apple = b.bundle_id.as_deref().unwrap_or("").starts_with("com.apple.");
            let id = format!("mac:{}", short_hash(&b.path));
            let installed = fs::metadata(&b.path)
                .ok()
                .map(|m| birthtime_ms(&m))
                .filter(|t| *t > 0);
            if !is_apple {
                guard.mac_paths.insert(id.clone(), b.path.clone());
            }
            apps.push(InstalledApp {
                id,
                name: b.name.clone(),
                version: b.version.clone(),
                publisher: if is_apple { Some("Apple".to_string()) } else { None },
                size: sizes.get(&b.path).copied(),
                installed,
                last_used: used.get(&b.path).copied(),
                path: Some(b.path.clone()),
                icon_path: Some(b.path.clone()),
                can_uninstall: !is_apple,
            });
        }
        apps
    }

    fn is_allowed_app_path(p: &str) -> bool {
        let roots = ["/Applications/".to_string(), format!("{}/", join(&home_string(), &["Applications"]))];
        let resolved = resolve_path(p);
        resolved.ends_with(".app")
            && roots.iter().any(|r| resolved.starts_with(r.as_str()))
            && !resolved.starts_with("/System/")
    }

    pub(super) fn uninstall_mac(state: &AppState, id: &str) -> UninstallResult {
        let has_any = {
            let guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
            !guard.mac_paths.is_empty()
        };
        if !has_any {
            list_mac(state);
        }
        let app_path = {
            let guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
            guard.mac_paths.get(id).cloned()
        };
        let Some(app_path) = app_path else {
            return UninstallResult { ok: false, message: "This app cannot be removed from NullDust".to_string() };
        };
        if !is_allowed_app_path(&app_path) {
            return UninstallResult { ok: false, message: "This app cannot be removed from NullDust".to_string() };
        }
        if fs::symlink_metadata(&app_path).is_err() {
            return UninstallResult { ok: false, message: "The app is already gone".to_string() };
        }
        match trash::delete(Path::new(&app_path)) {
            Ok(()) => {
                let mut guard = state.apps.lock().unwrap_or_else(|e| e.into_inner());
                guard.mac_paths.remove(id);
                UninstallResult { ok: true, message: "Moved to Trash. You can put it back from there".to_string() }
            }
            Err(_) => UninstallResult {
                ok: false,
                message: "macOS needs your permission. Drag the app to the Trash in Finder".to_string(),
            },
        }
    }
}

/* ---------- Public API ---------- */

pub fn list_apps(state: &AppState) -> Vec<InstalledApp> {
    let mut apps: Vec<InstalledApp> = {
        #[cfg(windows)]
        {
            win::list_windows(state)
        }
        #[cfg(target_os = "macos")]
        {
            mac::list_mac(state)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = state;
            Vec::new()
        }
    };
    apps.sort_by(|a, b| locale_cmp(&a.name, &b.name));
    apps
}

pub fn uninstall_app(state: &AppState, id: &Value) -> UninstallResult {
    let Some(id) = id.as_str() else {
        return empty_result("Invalid request");
    };
    #[cfg(windows)]
    {
        win::uninstall_windows(state, id)
    }
    #[cfg(target_os = "macos")]
    {
        mac::uninstall_mac(state, id)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (state, id);
        empty_result("Uninstalling is not supported on this system")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_matches_known_value() {
        // sha1("abc") = a9993e364706816aba3e25717850c26c9cd0d89d
        assert_eq!(short_hash("abc"), "a9993e364706816a");
    }
}
