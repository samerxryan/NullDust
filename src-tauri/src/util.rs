//! Small platform helpers shared by the services: path handling, known folders, child processes and OS info.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

pub fn is_windows() -> bool {
    cfg!(target_os = "windows")
}
pub fn is_mac() -> bool {
    cfg!(target_os = "macos")
}
/// Case-insensitive file systems on Windows and macOS (default APFS), like the original `samePath`.
fn case_insensitive() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn home_string() -> String {
    home_dir().to_string_lossy().to_string()
}

/// Root of the drive the home folder lives on ("C:\\" on Windows, "/" elsewhere).
pub fn home_root() -> String {
    path_root(&home_string())
}

pub fn local_app_data() -> String {
    if is_windows() {
        if let Ok(v) = std::env::var("LOCALAPPDATA") {
            if !v.is_empty() {
                return v;
            }
        }
    }
    join(&home_string(), &["AppData", "Local"])
}

pub fn roaming_app_data() -> String {
    if is_windows() {
        if let Ok(v) = std::env::var("APPDATA") {
            if !v.is_empty() {
                return v;
            }
        }
    }
    join(&home_string(), &["AppData", "Roaming"])
}

pub fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

pub fn system_root() -> String {
    env_nonempty("SystemRoot")
        .or_else(|| env_nonempty("windir"))
        .unwrap_or_else(|| "C:\\Windows".to_string())
}

#[allow(dead_code)]
pub fn program_data() -> String {
    env_nonempty("ProgramData").unwrap_or_else(|| "C:\\ProgramData".to_string())
}

pub fn system32(parts: &[&str]) -> String {
    let mut p = PathBuf::from(system_root());
    p.push("System32");
    for part in parts {
        p.push(part);
    }
    p.to_string_lossy().to_string()
}

pub fn powershell_path() -> String {
    system32(&["WindowsPowerShell", "v1.0", "powershell.exe"])
}

/// Expands `%NAME%` environment references (case-insensitive, like the original `expandEnv`).
pub fn env_expand(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '%') {
                let name: String = chars[i + 1..end].iter().collect();
                if !name.is_empty() {
                    let found = std::env::vars().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|(_, v)| v);
                    if let Some(v) = found {
                        out.push_str(&v);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/* ---------- lexical path handling ---------- */

/// Lexically resolves a path (absolute, no `.` / `..`, no trailing separator except roots), like Node's `path.resolve`.
pub fn resolve_path(p: &str) -> String {
    let raw = Path::new(p);
    let absolute = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(raw)
    };
    let mut out = PathBuf::new();
    for c in absolute.components() {
        match c {
            Component::Prefix(pre) => out.push(pre.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Pop only a normal component; never pop the prefix or root.
                let is_normal = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if is_normal {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out.to_string_lossy().to_string()
}

fn cmp_eq(a: &str, b: &str) -> bool {
    if case_insensitive() {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

fn resolved_components(p: &str) -> Vec<String> {
    Path::new(&resolve_path(p))
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect()
}

/// Resolved-path key for case-insensitive comparisons on Windows/macOS.
pub fn norm_key(p: &str) -> String {
    let r = resolve_path(p);
    if case_insensitive() {
        r.to_lowercase()
    } else {
        r
    }
}

pub fn same_path(a: &str, b: &str) -> bool {
    norm_key(a) == norm_key(b)
}

/// True when `child` is strictly below `parent` (lexical, after resolve).
pub fn is_inside(parent: &str, child: &str) -> bool {
    let pa = resolved_components(parent);
    let ch = resolved_components(child);
    ch.len() > pa.len() && pa.iter().zip(ch.iter()).all(|(a, b)| cmp_eq(a, b))
}

/// Path of `child` relative to `parent` when strictly inside it. Keeps the child's original spelling.
pub fn rel_inside(parent: &str, child: &str) -> Option<String> {
    let pa = resolved_components(parent);
    let ch = resolved_components(child);
    if ch.len() <= pa.len() || !pa.iter().zip(ch.iter()).all(|(a, b)| cmp_eq(a, b)) {
        return None;
    }
    let sep = std::path::MAIN_SEPARATOR.to_string();
    Some(ch[pa.len()..].join(&sep))
}

/// Resolved root of a path ("C:\\", "\\\\server\\share\\" or "/").
pub fn path_root(p: &str) -> String {
    let resolved = resolve_path(p);
    let mut root = PathBuf::new();
    for c in Path::new(&resolved).components() {
        match c {
            Component::Prefix(pre) => root.push(pre.as_os_str()),
            Component::RootDir => {
                root.push(Component::RootDir.as_os_str());
                break;
            }
            _ => break,
        }
    }
    root.to_string_lossy().to_string()
}

/// Display form with ~ for the home folder.
pub fn display_path(p: &str) -> String {
    let home = home_string();
    let resolved = resolve_path(p);
    if same_path(&resolved, &home) {
        return "~".to_string();
    }
    if let Some(rel) = rel_inside(&home, &resolved) {
        return if is_windows() { format!("~\\{rel}") } else { format!("~/{rel}") };
    }
    p.to_string()
}

/// Joins a base path and one or more segments using the platform separator.
pub fn join(base: &str, parts: &[&str]) -> String {
    let mut p = PathBuf::from(base);
    for part in parts {
        p.push(part);
    }
    p.to_string_lossy().to_string()
}

#[allow(dead_code)]
pub fn join_owned(base: &str, parts: &[String]) -> String {
    let mut p = PathBuf::from(base);
    for part in parts {
        p.push(part);
    }
    p.to_string_lossy().to_string()
}

pub fn base_name(p: &str) -> String {
    Path::new(p).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

pub fn extension_lower(p: &str) -> String {
    Path::new(p).extension().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

#[allow(dead_code)]
pub fn expand_tilde(p: &str) -> String {
    let home = home_string();
    if p == "~" {
        return home;
    }
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        let mut path = PathBuf::from(&home);
        for seg in rest.split(['/', '\\']).filter(|s| !s.is_empty()) {
            path.push(seg);
        }
        return path.to_string_lossy().to_string();
    }
    p.to_string()
}

/// Canonical path (realpath): resolves links/junctions and short names. `dunce` keeps Windows paths in `C:\...` form.
pub fn realpath(p: &str) -> std::io::Result<String> {
    dunce::canonicalize(Path::new(p)).map(|pb| pb.to_string_lossy().to_string())
}

/* ---------- formatting ---------- */

/// `n.toLocaleString('en-US')`: 1234567 -> "1,234,567".
pub fn format_usize(n: u64) -> String {
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn take_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub fn char_len(s: &str) -> usize {
    s.chars().count()
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/* ---------- fs metadata ---------- */

pub fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn atime_ms(m: &std::fs::Metadata) -> i64 {
    m.accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn birthtime_ms(m: &std::fs::Metadata) -> i64 {
    m.created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[allow(dead_code)]
pub fn lossy(p: &Path) -> String {
    p.to_string_lossy().to_string()
}

/// Real (non-link) folder check.
pub fn is_real_dir(p: &str) -> bool {
    match std::fs::symlink_metadata(p) {
        Ok(m) => m.is_dir() && !m.file_type().is_symlink(),
        Err(_) => false,
    }
}

pub fn exists(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/* ---------- child processes ---------- */

#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    #[allow(dead_code)]
    pub stderr: String,
}

pub fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Runs a child process with a timeout, collecting stdout and stderr. Never panics.
pub fn run_command(program: &str, args: &[String], timeout: Duration) -> RunResult {
    run_command_full(program, args, None, None, timeout)
}

pub fn run_command_with_stdin(program: &str, args: &[String], stdin_data: Option<Vec<u8>>, timeout: Duration) -> RunResult {
    run_command_full(program, args, stdin_data, None, timeout)
}

pub fn run_command_with_env(program: &str, args: &[String], env: &[(&str, &str)], timeout: Duration) -> RunResult {
    run_command_full(program, args, None, Some(env), timeout)
}

fn run_command_full(
    program: &str,
    args: &[String],
    stdin_data: Option<Vec<u8>>,
    env: Option<&[(&str, &str)]>,
    timeout: Duration,
) -> RunResult {
    let mut cmd = hidden_command(program);
    cmd.args(args)
        .stdin(if stdin_data.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(pairs) = env {
        for (k, v) in pairs {
            cmd.env(k, v);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return RunResult::default(),
    };

    let stdin_handle = child.stdin.take();
    let stdout_handle = child.stdout.take();
    let stderr_handle = child.stderr.take();

    let in_thread = stdin_data.map(|data| {
        std::thread::spawn(move || {
            if let Some(mut stdin) = stdin_handle {
                let _ = stdin.write_all(&data);
                let _ = stdin.flush();
            }
        })
    });
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_handle {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_handle {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(_) => break None,
        }
    };

    if let Some(t) = in_thread {
        let _ = t.join();
    }
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    RunResult {
        ok: status.map(|s| s.success()).unwrap_or(false) && !timed_out,
        code: status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
    }
}

pub fn run_quiet(program: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let res = run_command(program, &args, Duration::from_millis(timeout_ms));
    if res.ok {
        Some(res.stdout)
    } else {
        None
    }
}

pub fn powershell(script: &str, timeout_ms: u64) -> RunResult {
    let ps = powershell_path();
    let args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-Command".to_string(),
        script.to_string(),
    ];
    run_command(&ps, &args, Duration::from_millis(timeout_ms))
}

/* ---------- system info ---------- */

pub fn arch_name() -> String {
    match std::env::consts::ARCH {
        "x86_64" => "x64".to_string(),
        "aarch64" => "arm64".to_string(),
        "x86" => "ia32".to_string(),
        "arm" => "arm".to_string(),
        other => other.to_string(),
    }
}

pub fn os_version() -> String {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_LOCAL_MACHINE;
        use winreg::RegKey;
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        if let Ok(key) = hklm.open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion") {
            let product: String = key.get_value("ProductName").unwrap_or_default();
            let build: String = key.get_value("CurrentBuildNumber").unwrap_or_default();
            let major: String = key.get_value("CurrentMajorVersionNumber").unwrap_or_default();
            if !product.is_empty() && !build.is_empty() {
                let version = if !major.is_empty() {
                    format!("{major}.0.{build}")
                } else {
                    format!("10.0.{build}")
                };
                return format!("{product} ({version})");
            }
        }
        if let Some(out) = run_quiet("cmd", &["/C", "ver"], 3000) {
            return out.trim().to_string();
        }
        "Windows".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(v) = run_quiet("/usr/bin/sw_vers", &["-productVersion"], 3000) {
            let v = v.trim();
            if !v.is_empty() {
                let kernel = run_quiet("/usr/bin/uname", &["-r"], 3000).unwrap_or_default();
                return format!("{v} ({})", kernel.trim());
            }
        }
        let r = run_quiet("/usr/bin/uname", &["-r"], 3000).unwrap_or_default();
        r.trim().to_string()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
            let name = text
                .lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string());
            let kernel = run_quiet("/usr/bin/uname", &["-r"], 3000).unwrap_or_default();
            if let Some(name) = name {
                return format!("{name} ({})", kernel.trim());
            }
        }
        run_quiet("/usr/bin/uname", &["-r"], 3000).unwrap_or_default().trim().to_string()
    }
    #[cfg(not(any(windows, unix)))]
    {
        std::env::consts::OS.to_string()
    }
}

pub fn system_info() -> crate::models::SystemInfo {
    let platform = if is_windows() {
        "win32"
    } else if is_mac() {
        "darwin"
    } else {
        "linux"
    };
    crate::models::SystemInfo {
        platform: platform.to_string(),
        arch: arch_name(),
        os_version: os_version(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        home_dir: home_string(),
    }
}

pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Local date/time with a numeric UTC offset -> epoch milliseconds.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub fn epoch_ms_from_parts(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64, offset_minutes: i64) -> i64 {
    let days = days_from_civil(y, mo, d);
    ((days * 86400 + h * 3600 + mi * 60 + s) * 1000) - offset_minutes * 60_000
}

/// Inverse of `days_from_civil`: days since 1970-01-01 -> (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/* ---------- known folders ---------- */

#[derive(Debug, Clone, Copy)]
pub enum KnownFolder {
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Videos,
    Music,
}

impl KnownFolder {
    #[allow(dead_code)]
    pub const ALL: [KnownFolder; 6] = [
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Downloads,
        KnownFolder::Pictures,
        KnownFolder::Videos,
        KnownFolder::Music,
    ];

    pub fn fallback_name(self) -> &'static str {
        match self {
            KnownFolder::Desktop => "Desktop",
            KnownFolder::Documents => "Documents",
            KnownFolder::Downloads => "Downloads",
            KnownFolder::Pictures => "Pictures",
            KnownFolder::Videos => {
                if is_mac() {
                    "Movies"
                } else {
                    "Videos"
                }
            }
            KnownFolder::Music => "Music",
        }
    }
}

#[cfg(windows)]
fn windows_known_folder(id: KnownFolder) -> Option<String> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
        FOLDERID_Videos, SHGetKnownFolderPath,
    };
    let guid = match id {
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Videos => &FOLDERID_Videos,
        KnownFolder::Music => &FOLDERID_Music,
    };
    unsafe {
        let mut ptr: *mut u16 = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(guid as *const _ as *const _, 0, std::ptr::null_mut(), &mut ptr);
        if hr < 0 || ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let s = String::from_utf16_lossy(slice);
        CoTaskMemFree(ptr as *const _);
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

pub fn known_folder(id: KnownFolder) -> String {
    #[cfg(windows)]
    if let Some(p) = windows_known_folder(id) {
        return p;
    }
    join(&home_string(), &[id.fallback_name()])
}

pub fn known_folders() -> HashMap<&'static str, String> {
    let mut m = HashMap::new();
    m.insert("desktop", known_folder(KnownFolder::Desktop));
    m.insert("documents", known_folder(KnownFolder::Documents));
    m.insert("downloads", known_folder(KnownFolder::Downloads));
    m.insert("pictures", known_folder(KnownFolder::Pictures));
    m.insert("videos", known_folder(KnownFolder::Videos));
    m.insert("music", known_folder(KnownFolder::Music));
    m
}

#[allow(dead_code)]
pub fn known_folder_values() -> Vec<String> {
    KnownFolder::ALL.iter().map(|&k| known_folder(k)).collect()
}

/// `Number.isFinite`-style check + Math.round (half towards +infinity for positive numbers).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}
