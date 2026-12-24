//! Moving user files to the system Trash and permanently deleting cache entries safely.
//! Mirrors `electron/services/trash.ts`.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use serde_json::Value;

use crate::models::CleanResult;
use crate::services::disk::data_drive_mounts;
use crate::services::walk::{dir_size, map_limit, walk, WalkFile, WalkOptions};
use crate::state::AppState;
use crate::util::{
    birthtime_ms, char_len, env_nonempty, format_usize, home_root, home_string, is_inside, is_mac, is_windows, join,
    known_folders, mtime_ms, path_root, realpath, rel_inside, resolve_path, same_path,
};

/* ---------- lexical guard ---------- */

fn system_roots() -> Vec<String> {
    if is_windows() {
        let drive = home_root();
        let env_or = |name: &str, rel: &str| env_nonempty(name).unwrap_or_else(|| join(&drive, &[rel]));
        vec![
            env_nonempty("SystemRoot")
                .or_else(|| env_nonempty("windir"))
                .unwrap_or_else(|| join(&drive, &["Windows"])),
            env_or("ProgramFiles", "Program Files"),
            env_or("ProgramFiles(x86)", "Program Files (x86)"),
            env_or("ProgramW6432", "Program Files"),
            env_or("ProgramData", "ProgramData"),
            join(&drive, &["$Recycle.Bin"]),
            join(&drive, &["System Volume Information"]),
            join(&drive, &["Recovery"]),
        ]
    } else {
        [
            "/System", "/Library", "/Applications", "/usr", "/bin", "/sbin", "/etc", "/var", "/private", "/opt",
            "/cores", "/dev", "/Volumes",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

/// Top-level user folders that must never be trashed as a whole.
const PROTECTED_TOP: &[&str] = &[
    "Desktop", "Documents", "Downloads", "Pictures", "Videos", "Movies", "Music", "AppData", "Library", "Applications",
    "OneDrive", "iCloud Drive", "Public", "Favorites", "Contacts", "Links", "Saved Games", "Searches", "3D Objects",
    "iCloudDrive", "Dropbox", "Google Drive", "Creative Cloud Files", ".Trash", ".local", ".config",
];

/// Places inside home that hold keys and credentials: nothing in or under them is ever touched.
fn secret_dirs(home: &str) -> Vec<String> {
    vec![
        join(home, &[".ssh"]),
        join(home, &[".gnupg"]),
        join(home, &["Library", "Keychains"]),
        join(home, &["AppData", "Roaming", "Microsoft", "Protect"]),
        join(home, &["AppData", "Roaming", "Microsoft", "Credentials"]),
        join(home, &["AppData", "Local", "Microsoft", "Credentials"]),
    ]
}

/// Top-level entries of a data drive (D:, /Volumes/Data) that belong to the OS or to app installers.
const DRIVE_PROTECTED_TOP: &[&str] = if cfg!(windows) {
    &[
        "Windows", "Windows.old", "Program Files", "Program Files (x86)", "ProgramData", "Recovery", "Boot", "EFI",
        "System Volume Information", "Users", "Documents and Settings", "PerfLogs", "Config.Msi", "MSOCache",
        "WindowsApps", "WpSystem", "XboxGames", "OneDriveTemp", "bootmgr", "BOOTNXT", "BOOTSECT.BAK", "pagefile.sys",
        "hiberfil.sys", "swapfile.sys", "DumpStack.log", "DumpStack.log.tmp", "desktop.ini", "autorun.inf",
    ]
} else {
    &[
        "System", "Library", "Applications", "Users", "private", "Backups.backupdb", "cores", "usr", "bin", "sbin",
        "etc", "var", "opt",
    ]
};

fn is_cloud_top(top: &str) -> bool {
    let n = top.to_lowercase();
    match n.as_str() {
        "dropbox" | "google drive" | "my drive" | "icloud drive" | "iclouddrive" | "creative cloud files"
        | "yandex.disk" | "yandexdisk" => true,
        _ => {
            if let Some(rest) = n.strip_prefix("onedrive") {
                rest.is_empty() || (rest.starts_with(" - ") && char_len(rest) > 3)
            } else {
                false
            }
        }
    }
}

fn cloud_roots() -> Vec<String> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(|k| env_nonempty(k))
        .filter(|p| Path::new(p).is_absolute())
        .collect()
}

/// Strictly inside a data drive and outside its OS / installer folders. `mount` comes from listDisks().
fn is_safe_drive_path(raw: &str, abs: &str, mount: &str) -> bool {
    if is_windows() {
        // drive-letter paths only: no UNC / \\?\ device paths, no alternate data streams ("file:stream")
        let rb = raw.as_bytes();
        if rb.len() < 3
            || !rb[0].is_ascii_alphabetic()
            || rb[1] != b':'
            || (rb[2] != b'\\' && rb[2] != b'/')
        {
            return false;
        }
        let mb = mount.as_bytes();
        if mb.len() != 3 || !mb[0].is_ascii_alphabetic() || mb[1] != b':' || mb[2] != b'\\' {
            return false;
        }
        if abs.len() > 2 && abs[2..].contains(':') {
            return false;
        }
    }
    if !is_inside(mount, abs) {
        return false;
    }
    let rel = match rel_inside(mount, abs) {
        Some(r) => r,
        None => return false,
    };
    let sep = std::path::MAIN_SEPARATOR;
    let parts: Vec<&str> = rel.split(sep).collect();
    let top = match parts.first() {
        Some(t) if !t.is_empty() => *t,
        _ => return false,
    };
    // "$Recycle.Bin", "$WinREAgent" on Windows; ".Trashes", ".Spotlight-V100", ".fseventsd" on macOS
    if top.starts_with(if is_windows() { '$' } else { '.' }) {
        return false;
    }
    let top_lower = top.to_lowercase();
    if DRIVE_PROTECTED_TOP.contains(&top_lower.as_str()) {
        return false;
    }
    // Windows quietly drops trailing dots and spaces, so "Windows." would name the Windows folder
    if is_windows() && parts.iter().any(|s| s.ends_with('.') || s.ends_with(' ')) {
        return false;
    }
    if is_windows() {
        for sys in system_roots() {
            if same_path(abs, &sys) || is_inside(&sys, abs) {
                return false;
            }
        }
    }
    // Documents, Desktop & co. are often redirected to a data drive: never trash them or a folder holding them
    for k in known_folders().values() {
        if same_path(abs, k) || is_inside(abs, k) {
            return false;
        }
    }
    // a sync root moved to a data drive: trashing it would delete everything in the cloud too
    if parts.len() == 1 && is_cloud_top(top) {
        return false;
    }
    for c in cloud_roots() {
        if same_path(abs, &c) || is_inside(abs, &c) {
            return false;
        }
    }
    true
}

/// Lexical guard for anything the renderer asks to move to the Trash.
pub fn is_safe_user_path(p: &str, home: &str, drives: &[String]) -> bool {
    if p.is_empty() || char_len(p) > 4096 || p.contains('\0') {
        return false;
    }
    if !Path::new(p).is_absolute() {
        return false;
    }
    let abs = resolve_path(p);
    if path_root(&abs) == abs {
        return false;
    }
    if is_safe_home_path(&abs, home) {
        return true;
    }
    drives.iter().any(|m| {
        !is_inside(home, m) && !same_path(home, m) && !is_inside(m, home) && is_safe_drive_path(p, &abs, m)
    })
}

fn is_safe_home_path(abs: &str, home: &str) -> bool {
    if same_path(abs, home) || !is_inside(home, abs) {
        return false;
    }
    for sys in system_roots() {
        if same_path(abs, &sys) || is_inside(&sys, abs) {
            return false;
        }
    }
    if is_mac() && abs.eq_ignore_ascii_case("/Applications") {
        return false;
    }
    let rel = match rel_inside(home, abs) {
        Some(r) => r,
        None => return false,
    };
    let sep = std::path::MAIN_SEPARATOR;
    let parts: Vec<&str> = rel.split(sep).collect();
    if parts.len() == 1 && PROTECTED_TOP.iter().any(|n| n.eq_ignore_ascii_case(parts[0])) {
        return false;
    }
    if parts.len() == 1 {
        let first = parts[0];
        let lower = first.to_lowercase();
        if let Some(rest) = lower.strip_prefix("onedrive") {
            if rest.is_empty() || (rest.starts_with(" - ") && char_len(rest) > 3) {
                return false;
            }
        }
    }
    // AppData\Local, AppData\Roaming, Library/Application Support and friends
    if parts.len() == 2 && (parts[0].eq_ignore_ascii_case("AppData") || parts[0].eq_ignore_ascii_case("Library")) {
        return false;
    }
    for s in secret_dirs(home) {
        if same_path(abs, &s) || is_inside(&s, abs) {
            return false;
        }
    }
    for k in known_folders().values() {
        if same_path(abs, k) {
            return false;
        }
    }
    true
}

enum Verdict {
    Ok(String),
    Blocked,
    Gone,
}

struct Drives {
    lexical: Vec<String>,
    real: Vec<String>,
}

impl Default for Drives {
    fn default() -> Self {
        Self { lexical: Vec::new(), real: Vec::new() }
    }
}

/// Fixed data drives from listDisks(); removable, network and unknown drives never qualify.
fn data_drives(state: &AppState) -> Drives {
    let lexical: Vec<String> = data_drive_mounts(state);
    let mut real: Vec<String> = Vec::new();
    for m in &lexical {
        if let Ok(r) = realpath(m) {
            if same_path(&r, m) {
                real.push(r);
            }
        }
    }
    let lexical = lexical.into_iter().filter(|m| real.iter().any(|r| same_path(r, m))).collect();
    Drives { lexical, real }
}

/// Same guard, re-run on the canonical path.
fn resolve_safe(p: &str, drives: &Drives) -> Verdict {
    let home = home_string();
    if !is_safe_user_path(p, &home, &drives.lexical) {
        return Verdict::Blocked;
    }
    let st = match fs::symlink_metadata(p) {
        Ok(s) => s,
        Err(e) => {
            return if e.kind() == std::io::ErrorKind::NotFound { Verdict::Gone } else { Verdict::Blocked };
        }
    };
    if st.file_type().is_symlink() {
        return Verdict::Blocked;
    }
    let real_home = match realpath(&home) {
        Ok(r) => r,
        Err(_) => return Verdict::Blocked,
    };
    let real = match realpath(&resolve_path(p)) {
        Ok(r) => r,
        Err(e) => {
            return if e.kind() == std::io::ErrorKind::NotFound { Verdict::Gone } else { Verdict::Blocked };
        }
    };
    if is_safe_user_path(&real, &real_home, &drives.real) {
        Verdict::Ok(real)
    } else {
        Verdict::Blocked
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", format_usize(n), if n == 1 { one } else { many })
}

/// Moves the user's own files to the system Trash so they can be restored.
pub fn trash_paths(state: &AppState, paths: &Value) -> CleanResult {
    let mut result = CleanResult::default();
    let Some(items) = paths.as_array() else { return result };

    let mut unique: Vec<String> = Vec::new();
    for p in items {
        if let Some(s) = p.as_str() {
            if !unique.iter().any(|u| same_path(u, s)) {
                unique.push(s.to_string());
            }
        }
    }
    let mut blocked: u64 = 0;
    let mut gone: u64 = 0;
    let mut locked: u64 = 0;
    let mut errors: u64 = 0;

    let drives = if unique.is_empty() { Drives::default() } else { data_drives(state) };
    let mut allowed: Vec<String> = Vec::new();
    for p in &unique {
        match resolve_safe(p, &drives) {
            Verdict::Gone => gone += 1,
            Verdict::Blocked => blocked += 1,
            Verdict::Ok(real) => {
                if !allowed.iter().any(|a| same_path(a, &real)) {
                    allowed.push(real);
                }
            }
        }
    }
    // A file inside a folder that is also selected goes with the folder.
    let list: Vec<String> = allowed
        .iter()
        .filter(|p| !allowed.iter().any(|o| o != *p && is_inside(o, p)))
        .cloned()
        .collect();

    for p in &list {
        let size = dir_size(p, None, None);
        match trash::delete(p) {
            Ok(()) => {
                result.freed = result.freed.saturating_add(size);
                result.removed += 1;
            }
            Err(err) => {
                let msg = err.to_string().to_lowercase();
                if ["in use", "busy", "being used", "locked", "sharing violation"].iter().any(|w| msg.contains(w)) {
                    locked += 1;
                } else {
                    errors += 1;
                }
            }
        }
    }

    result.failed = blocked + locked + errors;
    if locked > 0 {
        result.skipped.push(format!("{} in use", plural(locked, "item is", "items are")));
    }
    if blocked > 0 {
        result.skipped.push(format!("{} blocked for safety", plural(blocked, "item", "items")));
    }
    if errors > 0 {
        result.skipped.push(format!("{} could not be moved to the Trash", plural(errors, "item", "items")));
    }
    if gone > 0 {
        result.skipped.push(format!("{} already gone", plural(gone, "item was", "items were")));
    }
    result
}

/* ---------- permanent deletion of cache entries ---------- */

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub freed: u64,
    pub removed: u64,
    /// Files held open by another app.
    pub locked: u64,
    /// Files we are not allowed to delete (usually needs admin).
    pub denied: u64,
    /// The target failed the realpath / symlink check and was left alone.
    pub refused: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DeleteOptions {
    /// Only delete files last modified before this epoch ms (keeps fresh temp files of running apps).
    pub modified_before: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnlinkResult {
    Ok,
    Gone,
    Locked,
    Denied,
}

fn set_readwrite(p: &str) -> std::io::Result<()> {
    let meta = fs::metadata(p)?;
    let mut perms = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o666);
    }
    #[cfg(windows)]
    {
        // Clearing the read-only attribute is what `chmod 0o666` means on Windows.
        perms.set_readonly(false);
    }
    fs::set_permissions(p, perms)
}

fn classify_unlink(e: &std::io::Error) -> UnlinkResult {
    let code = e.raw_os_error().unwrap_or(0);
    if is_windows() {
        match code {
            2 | 3 => UnlinkResult::Gone,
            // access denied (EPERM) or sharing / lock violation (EBUSY)
            5 | 32 | 33 => UnlinkResult::Locked,
            _ => UnlinkResult::Denied,
        }
    } else {
        #[cfg(unix)]
        {
            if code == libc::ENOENT {
                return UnlinkResult::Gone;
            }
            if code == libc::EBUSY {
                return UnlinkResult::Locked;
            }
        }
        UnlinkResult::Denied
    }
}

fn unlink_file(p: &str) -> UnlinkResult {
    match fs::remove_file(p) {
        Ok(()) => UnlinkResult::Ok,
        Err(err) => {
            // read-only attribute; clear it once and retry
            if is_windows() && err.raw_os_error() == Some(5) {
                match set_readwrite(p) {
                    Ok(()) => match fs::remove_file(p) {
                        Ok(()) => return UnlinkResult::Ok,
                        Err(e2) => return classify_unlink(&e2),
                    },
                    Err(_) => return UnlinkResult::Locked,
                }
            }
            classify_unlink(&err)
        }
    }
}

fn is_fresh(mtime: i64, birthtime: i64, cutoff: Option<i64>) -> bool {
    match cutoff {
        Some(c) => mtime.max(birthtime) >= c,
        None => false,
    }
}

/// Permanently deletes one cache entry (file or folder) that must live strictly inside `root`.
pub fn delete_cache_entry(target: &str, root: &str, opts: DeleteOptions) -> DeleteOutcome {
    let mut out = DeleteOutcome::default();
    let cutoff = opts.modified_before;
    let st = match fs::symlink_metadata(target) {
        Ok(s) => s,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                out.denied += 1;
            }
            return out;
        }
    };
    if st.file_type().is_symlink() || !is_inside(root, target) {
        out.refused = true;
        return out;
    }
    let (real_root, real_target) = match (realpath(root), realpath(target)) {
        (Ok(rr), Ok(rt)) => (rr, rt),
        (Err(e), _) | (_, Err(e)) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                out.denied += 1;
            }
            return out;
        }
    };
    if !is_inside(&real_root, &real_target) {
        out.refused = true;
        return out;
    }

    let tally = |out: &mut DeleteOutcome, r: UnlinkResult, size: u64| match r {
        UnlinkResult::Ok => {
            out.freed = out.freed.saturating_add(size);
            out.removed += 1;
        }
        UnlinkResult::Locked => out.locked += 1,
        UnlinkResult::Denied => out.denied += 1,
        UnlinkResult::Gone => {}
    };

    if st.is_file() {
        if !is_fresh(mtime_ms(&st), birthtime_ms(&st), cutoff) {
            let r = unlink_file(target);
            tally(&mut out, r, st.len());
        }
        return out;
    }
    if !st.is_dir() {
        return out;
    }

    let files: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
    let dirs: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());
    {
        let on_file = |f: &WalkFile| {
            if is_fresh(f.mtime_ms, f.birthtime_ms, cutoff) {
                return;
            }
            files.lock().unwrap_or_else(|e| e.into_inner()).push((f.path.clone(), f.size));
        };
        let on_dir = |p: &str, depth: usize| {
            dirs.lock().unwrap_or_else(|e| e.into_inner()).push((p.to_string(), depth));
        };
        walk(
            target,
            WalkOptions { on_file: Some(&on_file), on_dir: Some(&on_dir), ..Default::default() },
        );
    }
    let file_list = files.into_inner().unwrap_or_else(|e| e.into_inner());
    let mut dir_list = dirs.into_inner().unwrap_or_else(|e| e.into_inner());

    // Folders a running app created recently stay, even when empty. Checked before any unlink,
    // because deleting files bumps the folder's own mtime.
    let mut keep_dirs: HashSet<String> = HashSet::new();
    if cutoff.is_some() {
        if is_fresh(mtime_ms(&st), birthtime_ms(&st), cutoff) {
            keep_dirs.insert(target.to_string());
        }
        let checks = map_limit(&dir_list, 16, |d, _| match fs::symlink_metadata(&d.0) {
            Ok(m) => is_fresh(mtime_ms(&m), birthtime_ms(&m), cutoff),
            Err(_) => false,
        });
        for ((p, _), keep) in dir_list.iter().zip(checks.into_iter()) {
            if keep {
                keep_dirs.insert(p.clone());
            }
        }
    }

    let results = map_limit(&file_list, 16, |f, _| unlink_file(&f.0));
    for ((_, size), r) in file_list.iter().zip(results.into_iter()) {
        tally(&mut out, r, *size);
    }

    dir_list.sort_by(|a, b| b.1.cmp(&a.1));
    for (d, _) in &dir_list {
        if !keep_dirs.contains(d) {
            let _ = fs::remove_dir(d);
        }
    }
    if !keep_dirs.contains(target) {
        let _ = fs::remove_dir(target);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::now_ms;

    fn scratch(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("nulldust-trash-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().to_string()
    }

    fn write_file(path: &Path, bytes: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    #[test]
    fn removes_cache_tree_without_cutoff() {
        let root = scratch("tree");
        let target = Path::new(&root).join("cache");
        write_file(&target.join("a.bin"), 1000);
        write_file(&target.join("sub").join("deep").join("b.bin"), 500);
        let out = delete_cache_entry(&target.to_string_lossy(), &root, DeleteOptions::default());
        assert!(!out.refused, "{out:?}");
        assert_eq!((out.freed, out.removed, out.locked, out.denied), (1500, 2, 0, 0), "{out:?}");
        assert!(!target.exists(), "cache folder should be removed");
        assert!(Path::new(&root).exists(), "the cache root itself must stay");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn keeps_files_newer_than_the_cutoff() {
        let root = scratch("fresh");
        let target = Path::new(&root).join("cache");
        write_file(&target.join("fresh.tmp"), 700);
        // Everything in the tree was just written, so a cutoff one minute ago protects all of it.
        let out = delete_cache_entry(
            &target.to_string_lossy(),
            &root,
            DeleteOptions { modified_before: Some(now_ms() - 60_000) },
        );
        assert_eq!((out.freed, out.removed), (0, 0), "{out:?}");
        assert!(target.join("fresh.tmp").exists());
        // A cutoff in the future treats every file as old.
        let out = delete_cache_entry(
            &target.to_string_lossy(),
            &root,
            DeleteOptions { modified_before: Some(now_ms() + 60_000) },
        );
        assert_eq!((out.freed, out.removed), (700, 1), "{out:?}");
        assert!(!target.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn clears_read_only_attribute_before_deleting() {
        let root = scratch("readonly");
        let target = Path::new(&root).join("cache");
        let file = target.join("ro.bin");
        write_file(&file, 321);
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms).unwrap();
        let out = delete_cache_entry(&target.to_string_lossy(), &root, DeleteOptions::default());
        assert_eq!((out.freed, out.removed, out.denied, out.locked), (321, 1, 0, 0), "{out:?}");
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_targets_outside_or_equal_to_root() {
        let base = scratch("guard");
        let root = Path::new(&base).join("cache-root");
        let target = root.join("entry");
        let sibling = Path::new(&base).join("sibling.txt");
        write_file(&target.join("inside.bin"), 10);
        write_file(&sibling, 10);
        let inside = target.join("inside.bin").to_string_lossy().to_string();
        let sibling_s = sibling.to_string_lossy().to_string();
        let root_s = root.to_string_lossy().to_string();
        let target_s = target.to_string_lossy().to_string();
        let sep = std::path::MAIN_SEPARATOR;

        // A file strictly inside the cache root is fine.
        let ok = delete_cache_entry(&inside, &root_s, DeleteOptions::default());
        assert_eq!((ok.freed, ok.removed, ok.refused), (10, 1, false), "{ok:?}");
        // A sibling outside the root, the root itself, and paths that climb out are refused.
        for (t, r) in [
            (sibling_s.clone(), root_s.clone()),
            (root_s.clone(), root_s.clone()),
            (format!("{target_s}{sep}..{sep}..{sep}sibling.txt"), root_s.clone()),
        ] {
            let out = delete_cache_entry(&t, &r, DeleteOptions::default());
            assert!(out.refused, "target={t} root={r} out={out:?}");
            assert_eq!((out.freed, out.removed), (0, 0));
        }
        assert!(sibling.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_inside_the_root() {
        let root = scratch("symlink");
        let outside = Path::new(&root).parent().unwrap().join(format!("nulldust-outside-{}.txt", std::process::id()));
        write_file(&outside, 5);
        let link = Path::new(&root).join("link.txt");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let out = delete_cache_entry(&link.to_string_lossy(), &root, DeleteOptions::default());
        assert!(out.refused, "{out:?}");
        assert!(outside.exists());
        let _ = fs::remove_file(&outside);
    }
}
