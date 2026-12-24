//! Junk categories (caches, temp files, Trash / Recycle Bin, old downloads): measuring and cleaning.
//! Mirrors `electron/services/junk.ts`.

use std::collections::HashSet;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

use serde_json::Value;

use crate::models::{CleanResult, JunkCategory, ScanProgress};
use crate::services::trash::{delete_cache_entry, is_safe_user_path, trash_paths, DeleteOptions};
use crate::services::walk::{map_limit, walk, WalkFile, WalkOptions};
use crate::state::AppState;
use crate::util::{
    atime_ms, base_name, birthtime_ms, display_path, env_nonempty, format_usize, home_string, is_inside, is_mac,
    is_real_dir, is_windows, join, known_folder, known_folders, local_app_data, mtime_ms, now_ms, rel_inside,
    roaming_app_data, same_path, KnownFolder, DAY_MS,
};

/* ---------- platform paths ---------- */

fn win_dir() -> String {
    env_nonempty("SystemRoot")
        .or_else(|| env_nonempty("windir"))
        .unwrap_or_else(|| "C:\\Windows".to_string())
}

fn program_data() -> String {
    env_nonempty("ProgramData").unwrap_or_else(|| "C:\\ProgramData".to_string())
}

fn lib(parts: &[&str]) -> String {
    let mut segs: Vec<&str> = Vec::with_capacity(parts.len() + 1);
    segs.push("Library");
    segs.extend_from_slice(parts);
    join(&home_string(), &segs)
}

fn support(parts: &[&str]) -> String {
    let mut segs: Vec<&str> = Vec::with_capacity(parts.len() + 2);
    segs.push("Library");
    segs.push("Application Support");
    segs.extend_from_slice(parts);
    join(&home_string(), &segs)
}

const DOWNLOAD_IGNORE: &[&str] = &["desktop.ini", "thumbs.db", ".ds_store", ".localized"];

fn download_ignored(name: &str) -> bool {
    let n = name.to_lowercase();
    DOWNLOAD_IGNORE.contains(&n.as_str())
}

fn newest(mtime: i64, birthtime: i64) -> i64 {
    mtime.max(birthtime)
}

fn touched(mtime: i64, birthtime: i64, atime: i64) -> i64 {
    mtime.max(birthtime).max(atime)
}

/* ---------- definitions ---------- */

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Cache,
    Downloads,
    Recycle,
}

struct Root {
    path: String,
    /// Entry names directly in this root that belong to another category.
    exclude: Option<Vec<String>>,
}

struct Def {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    icon: &'static str,
    safe: bool,
    kind: Kind,
    roots: Option<fn() -> Vec<Root>>,
    /// Keep files modified after this moment (fresh temp files may belong to running apps).
    keep_newer_than_ms: Option<i64>,
    /// Shown when nothing could be removed because of permissions.
    admin_note: Option<&'static str>,
}

fn old_downloads_def(bin_name: &str) -> Def {
    let description: &'static str = if bin_name == "Recycle Bin" {
        "Files in Downloads you have not touched for 90+ days. They go to the Recycle Bin, so you can restore them."
    } else {
        "Files in Downloads you have not touched for 90+ days. They go to the Trash, so you can restore them."
    };
    Def {
        id: "old-downloads",
        name: "Old downloads",
        description,
        icon: "down",
        safe: false,
        kind: Kind::Downloads,
        roots: None,
        keep_newer_than_ms: None,
        admin_note: None,
    }
}

fn dirs(paths: Vec<String>, exclude: Option<&dyn Fn(&str) -> Vec<String>>) -> Vec<Root> {
    let mut out: Vec<Root> = Vec::new();
    for p in paths {
        if out.iter().any(|r| same_path(&r.path, &p)) {
            continue;
        }
        if is_real_dir(&p) {
            out.push(Root { path: p.clone(), exclude: exclude.map(|f| f(&p)) });
        }
    }
    out
}

fn subdirs(p: &str) -> Vec<String> {
    let Ok(rd) = fs::read_dir(p) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            out.push(join(p, &[&entry.file_name().to_string_lossy()]));
        }
    }
    out
}

fn is_profile_name(n: &str) -> bool {
    let lower = n.to_lowercase();
    if lower == "default" || lower == "guest profile" || lower == "system profile" {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("profile ") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Cache folders of every profile of a Chromium "User Data" folder.
fn chromium_caches(user_data: &str) -> Vec<String> {
    if !is_real_dir(user_data) {
        return Vec::new();
    }
    let mut out = vec![
        join(user_data, &["GrShaderCache"]),
        join(user_data, &["ShaderCache"]),
        join(user_data, &["GraphiteDawnCache"]),
    ];
    for profile in subdirs(user_data) {
        if is_profile_name(&base_name(&profile)) {
            out.extend(profile_cache_paths(&profile));
        }
    }
    out
}

fn profile_cache_paths(profile_dir: &str) -> Vec<String> {
    vec![
        join(profile_dir, &["Cache"]),
        join(profile_dir, &["Code Cache"]),
        join(profile_dir, &["GPUCache"]),
        join(profile_dir, &["DawnCache"]),
        join(profile_dir, &["DawnGraphiteCache"]),
        join(profile_dir, &["DawnWebGPUCache"]),
        join(profile_dir, &["Service Worker", "CacheStorage"]),
        join(profile_dir, &["Service Worker", "ScriptCache"]),
    ]
}

/// Opera keeps a single profile directly in its folder.
fn profile_caches(profile_dir: &str) -> Vec<String> {
    profile_cache_paths(profile_dir)
}

fn firefox_caches(profiles_dir: &str) -> Vec<String> {
    subdirs(profiles_dir).iter().map(|p| join(p, &["cache2"])).collect()
}

/// %TEMP% only if it looks like a real temp folder, never a root, home or user folder.
fn user_temp_dir() -> String {
    let fallback = join(&local_app_data(), &["Temp"]);
    let raw = std::env::temp_dir().to_string_lossy().to_string();
    let mut t = raw.trim_end_matches(['/', '\\']).to_string();
    if t.is_empty() {
        t = raw.clone();
    }
    // "C:" -> "C:\" (a drive root)
    if is_windows() && t.len() == 2 && t.as_bytes()[1] == b':' {
        t.push('\\');
    }
    if same_path(&t, &fallback) {
        return t;
    }
    // A custom TEMP such as Documents\tmp or a project's tmp folder holds the user's own files.
    let resolved = crate::util::resolve_path(&t);
    let home = home_string();
    let lad = local_app_data();
    let known = known_folders();
    let base = base_name(&resolved).to_lowercase();
    let bad = crate::util::path_root(&resolved) == resolved
        || same_path(&t, &home)
        || is_inside(&t, &home)
        || known
            .values()
            .any(|k| same_path(k, &t) || is_inside(&t, k) || is_inside(k, &t))
        || (is_inside(&home, &t) && !is_inside(&lad, &t))
        || !(base == "tmp" || base == "temp");
    if bad {
        fallback
    } else {
        t
    }
}

/* ---------- Windows definitions ---------- */

fn win_temp_roots() -> Vec<Root> {
    dirs(vec![user_temp_dir()], None)
}

fn win_system_temp_roots() -> Vec<Root> {
    dirs(vec![join(&win_dir(), &["Temp"])], None)
}

fn app_cache(base: &str) -> Vec<String> {
    vec![
        join(base, &["Cache"]),
        join(base, &["Code Cache"]),
        join(base, &["GPUCache"]),
        join(base, &["Service Worker", "CacheStorage"]),
    ]
}

fn win_browser_cache_roots() -> Vec<Root> {
    let l = local_app_data();
    let r = roaming_app_data();
    let user_datas = [
        join(&l, &["Google", "Chrome", "User Data"]),
        join(&l, &["Microsoft", "Edge", "User Data"]),
        join(&l, &["BraveSoftware", "Brave-Browser", "User Data"]),
        join(&l, &["Vivaldi", "User Data"]),
    ];
    let mut paths: Vec<String> = Vec::new();
    for u in &user_datas {
        paths.extend(chromium_caches(u));
    }
    for opera in ["Opera Stable", "Opera GX Stable"] {
        paths.extend(profile_caches(&join(&l, &["Opera Software", opera])));
        paths.extend(profile_caches(&join(&r, &["Opera Software", opera])));
    }
    paths.extend(firefox_caches(&join(&l, &["Mozilla", "Firefox", "Profiles"])));
    dirs(paths, None)
}

fn win_app_cache_roots() -> Vec<Root> {
    let l = local_app_data();
    let r = roaming_app_data();
    let teams_new = join(
        &l,
        &["Packages", "MSTeams_8wekyb3d8bbwe", "LocalCache", "Microsoft", "MSTeams", "EBWebView", "Default"],
    );
    let mut paths: Vec<String> = Vec::new();
    paths.extend(app_cache(&join(&r, &["discord"])));
    paths.extend(app_cache(&join(&r, &["Slack"])));
    paths.extend(app_cache(&join(&r, &["Microsoft", "Teams"])));
    paths.push(join(&r, &["Microsoft", "Teams", "tmp"]));
    paths.extend(app_cache(&teams_new));
    paths.push(join(&l, &["Spotify", "Data"]));
    paths.push(join(&l, &["Packages", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0", "LocalCache", "Spotify", "Data"]));
    paths.extend(app_cache(&join(&r, &["Code"])));
    paths.push(join(&r, &["Code", "CachedData"]));
    paths.push(join(&r, &["Code", "CachedExtensionVSIXs"]));
    paths.push(join(&r, &["Zoom", "logs"]));
    dirs(paths, None)
}

fn win_crash_roots() -> Vec<Root> {
    let l = local_app_data();
    let pd = program_data();
    dirs(
        vec![
            join(&l, &["CrashDumps"]),
            join(&l, &["Microsoft", "Windows", "WER", "ReportArchive"]),
            join(&l, &["Microsoft", "Windows", "WER", "ReportQueue"]),
            join(&pd, &["Microsoft", "Windows", "WER", "ReportArchive"]),
            join(&pd, &["Microsoft", "Windows", "WER", "ReportQueue"]),
        ],
        None,
    )
}

fn win_update_roots() -> Vec<Root> {
    dirs(vec![join(&win_dir(), &["SoftwareDistribution", "Download"])], None)
}

fn win_dev_cache_roots() -> Vec<Root> {
    let l = local_app_data();
    let r = roaming_app_data();
    let h = home_string();
    dirs(
        vec![
            join(&l, &["npm-cache"]),
            join(&r, &["npm-cache"]),
            join(&l, &["pip", "cache"]),
            join(&l, &["Yarn", "Cache"]),
            join(&l, &["pnpm", "store"]),
            join(&l, &["pnpm-store"]),
            join(&h, &[".gradle", "caches"]),
        ],
        None,
    )
}

fn win_defs() -> Vec<Def> {
    vec![
        Def {
            id: "win-temp",
            name: "Temporary files",
            description: "Leftovers from installers and apps. Anything touched in the last day is kept.",
            icon: "file",
            safe: true,
            kind: Kind::Cache,
            roots: Some(win_temp_roots),
            keep_newer_than_ms: Some(DAY_MS),
            admin_note: None,
        },
        Def {
            id: "win-system-temp",
            name: "Windows temp",
            description: "System-wide temporary files. Files Windows still uses are skipped.",
            icon: "gear",
            safe: true,
            kind: Kind::Cache,
            roots: Some(win_system_temp_roots),
            keep_newer_than_ms: Some(DAY_MS),
            admin_note: None,
        },
        Def {
            id: "browser-cache",
            name: "Browser caches",
            description: "Chrome, Edge, Firefox and others rebuild these as you browse. Logins and history stay.",
            icon: "globe",
            safe: true,
            kind: Kind::Cache,
            roots: Some(win_browser_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "app-cache",
            name: "App caches",
            description: "Discord, Slack, Teams, Spotify, VS Code and Zoom rebuild these on their own.",
            icon: "apps",
            safe: true,
            kind: Kind::Cache,
            roots: Some(win_app_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "crash-reports",
            name: "Crash dumps & error reports",
            description: "Memory dumps and error reports apps left behind after a crash.",
            icon: "warning",
            safe: true,
            kind: Kind::Cache,
            roots: Some(win_crash_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "win-update",
            name: "Windows Update downloads",
            description: "Update installers Windows already used. Removing them needs admin rights.",
            icon: "history",
            safe: false,
            kind: Kind::Cache,
            roots: Some(win_update_roots),
            keep_newer_than_ms: None,
            admin_note: Some("Windows Update files need admin rights, so they were skipped"),
        },
        Def {
            id: "dev-cache",
            name: "Developer caches",
            description: "npm, pip, Yarn, pnpm and Gradle caches. The next install downloads packages again.",
            icon: "code",
            safe: false,
            kind: Kind::Cache,
            roots: Some(win_dev_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "recycle-bin",
            name: "Recycle Bin",
            description: "Files you already deleted. Emptying it removes them permanently.",
            icon: "trash",
            safe: false,
            kind: Kind::Recycle,
            roots: None,
            keep_newer_than_ms: None,
            admin_note: None,
        },
        old_downloads_def("Recycle Bin"),
    ]
}

/* ---------- macOS definitions ---------- */

const MAC_BROWSER_CACHES: &[&str] = &[
    "Google", "BraveSoftware", "Microsoft Edge", "Arc", "company.thebrowser.Browser", "com.apple.Safari", "Firefox",
    "Vivaldi", "com.operasoftware.Opera",
];
const MAC_DEV_CACHES: &[&str] = &["Yarn", "pip", "pnpm"];
// Sync and transfer state rather than caches: iCloud Drive / CloudKit bookkeeping and background downloads in flight.
const MAC_KEEP_CACHES: &[&str] =
    &["com.apple.bird", "CloudKit", "com.apple.cloudd", "com.apple.nsurlsessiond", "com.apple.akd", "FamilyCircle"];

fn mac_excluded_cache_names(_p: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    v.extend(MAC_BROWSER_CACHES.iter().map(|s| s.to_string()));
    v.extend(MAC_DEV_CACHES.iter().map(|s| s.to_string()));
    v.extend(MAC_KEEP_CACHES.iter().map(|s| s.to_string()));
    v
}

fn mac_user_cache_roots() -> Vec<Root> {
    dirs(vec![lib(&["Caches"])], Some(&mac_excluded_cache_names))
}

fn mac_log_roots() -> Vec<Root> {
    dirs(vec![lib(&["Logs"])], None)
}

fn mac_browser_cache_roots() -> Vec<Root> {
    let mut paths = vec![
        lib(&["Caches", "Google", "Chrome"]),
        lib(&["Caches", "BraveSoftware", "Brave-Browser"]),
        lib(&["Caches", "Microsoft Edge"]),
        lib(&["Caches", "Arc"]),
        lib(&["Caches", "company.thebrowser.Browser"]),
        lib(&["Caches", "com.apple.Safari"]),
        lib(&["Caches", "Vivaldi"]),
        lib(&["Caches", "com.operasoftware.Opera"]),
    ];
    for u in [
        support(&["Google", "Chrome"]),
        support(&["BraveSoftware", "Brave-Browser"]),
        support(&["Microsoft Edge"]),
        support(&["Arc", "User Data"]),
        support(&["Vivaldi"]),
    ] {
        paths.extend(chromium_caches(&u));
    }
    paths.extend(firefox_caches(&lib(&["Caches", "Firefox", "Profiles"])));
    dirs(paths, None)
}

fn mac_xcode_roots() -> Vec<Root> {
    dirs(
        vec![
            lib(&["Developer", "Xcode", "DerivedData"]),
            lib(&["Developer", "Xcode", "iOS DeviceSupport"]),
            lib(&["Developer", "CoreSimulator", "Caches"]),
        ],
        None,
    )
}

fn mac_dev_cache_roots() -> Vec<Root> {
    let h = home_string();
    dirs(
        vec![
            join(&h, &[".npm", "_cacache"]),
            lib(&["Caches", "Yarn"]),
            lib(&["pnpm", "store"]),
            lib(&["Caches", "pnpm"]),
            lib(&["Caches", "pip"]),
            join(&h, &[".gradle", "caches"]),
        ],
        None,
    )
}

fn mac_trash_roots() -> Vec<Root> {
    dirs(vec![join(&home_string(), &[".Trash"])], None)
}

fn mac_defs() -> Vec<Def> {
    vec![
        Def {
            id: "mac-caches",
            name: "User caches",
            description: "Apps keep these to load faster and rebuild them when needed.",
            icon: "layers",
            safe: true,
            kind: Kind::Cache,
            roots: Some(mac_user_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "mac-logs",
            name: "Logs",
            description: "Diagnostic logs apps write over time. Nothing needs them to run.",
            icon: "doc",
            safe: true,
            kind: Kind::Cache,
            roots: Some(mac_log_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "browser-cache",
            name: "Browser caches",
            description: "Chrome, Safari, Firefox and others rebuild these as you browse. Logins and history stay.",
            icon: "globe",
            safe: true,
            kind: Kind::Cache,
            roots: Some(mac_browser_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "xcode",
            name: "Xcode leftovers",
            description: "DerivedData, old device support files and simulator caches. Xcode rebuilds them when needed.",
            icon: "chip",
            safe: false,
            kind: Kind::Cache,
            roots: Some(mac_xcode_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "dev-cache",
            name: "Developer caches",
            description: "npm, Yarn, pnpm and pip caches. The next install downloads packages again.",
            icon: "code",
            safe: false,
            kind: Kind::Cache,
            roots: Some(mac_dev_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "trash",
            name: "Trash",
            description: "Files you already deleted. Emptying it removes them permanently.",
            icon: "trash",
            safe: false,
            kind: Kind::Cache,
            roots: Some(mac_trash_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        old_downloads_def("Trash"),
    ]
}

/* ---------- Linux definitions ---------- */

fn linux_cache_roots() -> Vec<Root> {
    dirs(vec![join(&home_string(), &[".cache"])], None)
}

fn linux_trash_roots() -> Vec<Root> {
    let h = home_string();
    // info/ holds the .trashinfo records; leaving them would show ghost items in the file manager.
    dirs(vec![join(&h, &[".local", "share", "Trash", "files"]), join(&h, &[".local", "share", "Trash", "info"])], None)
}

fn linux_defs() -> Vec<Def> {
    vec![
        Def {
            id: "linux-cache",
            name: "User caches",
            description: "Apps keep these to load faster and rebuild them when needed.",
            icon: "layers",
            safe: true,
            kind: Kind::Cache,
            roots: Some(linux_cache_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        Def {
            id: "trash",
            name: "Trash",
            description: "Files you already deleted. Emptying it removes them permanently.",
            icon: "trash",
            safe: false,
            kind: Kind::Cache,
            roots: Some(linux_trash_roots),
            keep_newer_than_ms: None,
            admin_note: None,
        },
        old_downloads_def("Trash"),
    ]
}

fn platform_defs() -> Vec<Def> {
    if is_windows() {
        win_defs()
    } else if is_mac() {
        mac_defs()
    } else {
        linux_defs()
    }
}

/* ---------- measuring ---------- */

struct Measured {
    size: u64,
    count: u64,
    locations: Vec<String>,
}

const SCAN_CAP: u64 = 1_500_000;
const OLD_DOWNLOAD_MS: i64 = 90 * DAY_MS;

/// Sizes what a clean would remove: every entry inside each root, minus excluded and too-fresh files.
fn measure_cache(def: &Def, roots: Vec<Root>, on_tick: &(dyn Fn(&str) + Sync)) -> Measured {
    let cutoff = def.keep_newer_than_ms.map(|ms| now_ms() - ms);
    let mut out = Measured { size: 0, count: 0, locations: Vec::new() };
    for root in roots {
        let excluded: HashSet<String> = root
            .exclude
            .as_ref()
            .map(|list| list.iter().map(|s| s.to_lowercase()).collect())
            .unwrap_or_default();
        let entries: Mutex<HashSet<String>> = Mutex::new(HashSet::new());
        let bytes = AtomicU64::new(0);
        let top = |p: &str| -> String {
            rel_inside(&root.path, p)
                .and_then(|rel| rel.split(std::path::MAIN_SEPARATOR).next().map(|s| s.to_lowercase()))
                .unwrap_or_default()
        };
        let skip = |_p: &str, name: &str, depth: usize| depth == 1 && excluded.contains(&name.to_lowercase());
        let on_dir = |p: &str, depth: usize| {
            if depth == 1 && cutoff.is_none() {
                entries.lock().unwrap_or_else(|e| e.into_inner()).insert(top(p));
            }
        };
        let on_file = |f: &WalkFile| {
            if f.depth == 1 && excluded.contains(&f.name.to_lowercase()) {
                return;
            }
            // Same freshness rule as deleteCacheEntry, so the size shown matches what a clean removes.
            if let Some(c) = cutoff {
                if newest(f.mtime_ms, f.birthtime_ms) >= c {
                    return;
                }
            }
            bytes.fetch_add(f.size, Ordering::Relaxed);
            let key = top(&f.path);
            if !key.is_empty() {
                entries.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
            }
        };
        let tick = |_n: u64, current: &str| on_tick(current);
        walk(
            &root.path,
            WalkOptions {
                max_entries: Some(SCAN_CAP),
                skip_dir: Some(&skip),
                on_dir: Some(&on_dir),
                on_file: Some(&on_file),
                on_tick: Some(&tick),
                ..Default::default()
            },
        );
        let bytes = bytes.load(Ordering::Relaxed);
        if bytes > 0 {
            out.size = out.size.saturating_add(bytes);
            out.count += entries.into_inner().unwrap_or_else(|e| e.into_inner()).len() as u64;
            out.locations.push(display_path(&root.path));
        }
    }
    out
}

struct OldDownloads {
    paths: Vec<String>,
    size: u64,
    folder: String,
}

/// Top-level entries of Downloads whose content was all last touched 90+ days ago.
fn find_old_downloads() -> OldDownloads {
    let folder = known_folder(KnownFolder::Downloads);
    let cutoff = now_ms() - OLD_DOWNLOAD_MS;
    let mut result = OldDownloads { paths: Vec::new(), size: 0, folder: folder.clone() };
    let Ok(rd) = fs::read_dir(&folder) else { return result };
    let mut candidates: Vec<String> = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if download_ignored(&name) || !(ft.is_file() || ft.is_dir()) {
            continue;
        }
        candidates.push(name);
    }

    let additions = map_limit(&candidates, 8, |name, _| -> (Vec<String>, u64) {
        let mut add_paths: Vec<String> = Vec::new();
        let mut add_size: u64 = 0;
        let p = join(&folder, &[name]);
        let Ok(st) = fs::symlink_metadata(&p) else { return (add_paths, add_size) };
        if st.file_type().is_symlink() {
            return (add_paths, add_size);
        }
        if st.is_file() {
            if touched(mtime_ms(&st), birthtime_ms(&st), atime_ms(&st)) < cutoff {
                add_paths.push(p);
                add_size = add_size.saturating_add(st.len());
            }
            return (add_paths, add_size);
        }
        if !st.is_dir() {
            return (add_paths, add_size);
        }
        let fresh = AtomicBool::new(touched(mtime_ms(&st), birthtime_ms(&st), atime_ms(&st)) >= cutoff);
        let size = AtomicU64::new(0);
        let ctrl = AtomicBool::new(false);
        let on_file = |f: &WalkFile| {
            size.fetch_add(f.size, Ordering::Relaxed);
            if touched(f.mtime_ms, f.birthtime_ms, f.atime_ms) >= cutoff {
                fresh.store(true, Ordering::Relaxed);
                ctrl.store(true, Ordering::Relaxed);
            }
        };
        let stats = walk(
            &p,
            WalkOptions {
                signal: Some(&ctrl),
                max_entries: Some(200_000),
                on_file: Some(&on_file),
                ..Default::default()
            },
        );
        // A folder we could not fully check is treated as in use.
        if stats.truncated {
            fresh.store(true, Ordering::Relaxed);
        }
        if !fresh.load(Ordering::Relaxed) {
            add_paths.push(p);
            add_size = add_size.saturating_add(size.load(Ordering::Relaxed));
        }
        (add_paths, add_size)
    });
    for (paths, size) in additions {
        result.paths.extend(paths);
        result.size = result.size.saturating_add(size);
    }
    let home = home_string();
    result.paths.retain(|p| is_safe_user_path(p, &home, &[]));
    result
}

const RECYCLE_MEASURE: &str = r#"$ErrorActionPreference='SilentlyContinue'
$n=0; $t=[double]0
foreach($i in (New-Object -ComObject Shell.Application).NameSpace(10).Items()){
  $n++
  $v=$i.ExtendedProperty('System.Size')
  if($v -and [double]$v -gt 0){ $t+=[double]$v }
  else { $m=(Get-ChildItem -LiteralPath $i.Path -Recurse -Force -File | Measure-Object -Property Length -Sum).Sum; if($m){ $t+=[double]$m } }
}
"$n $t""#;

struct RecycleMeasure {
    count: f64,
    size: f64,
}

fn measure_recycle_bin() -> RecycleMeasure {
    let res = crate::util::powershell(RECYCLE_MEASURE, 90_000);
    if !res.ok {
        return RecycleMeasure { count: 0.0, size: 0.0 };
    }
    let parts: Vec<&str> = res.stdout.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return RecycleMeasure { count: 0.0, size: 0.0 };
    }
    let parse = |s: &str| -> f64 {
        let v: f64 = s.parse().unwrap_or(f64::NAN);
        if v.is_finite() {
            v.max(0.0)
        } else {
            0.0
        }
    };
    RecycleMeasure { count: parse(parts[parts.len() - 2]), size: parse(parts[parts.len() - 1]) }
}

fn measure(def: &Def, on_tick: &(dyn Fn(&str) + Sync)) -> Measured {
    match def.kind {
        Kind::Recycle => {
            let r = measure_recycle_bin();
            Measured { size: r.size.max(0.0).round() as u64, count: r.count.max(0.0).round() as u64, locations: vec!["Recycle Bin".to_string()] }
        }
        Kind::Downloads => {
            let r = find_old_downloads();
            let count = r.paths.len() as u64;
            let locations = if count > 0 { vec![display_path(&r.folder)] } else { Vec::new() };
            Measured { size: r.size, count, locations }
        }
        Kind::Cache => {
            let roots = def.roots.map(|f| f()).unwrap_or_default();
            measure_cache(def, roots, on_tick)
        }
    }
}

/* ---------- scan ---------- */

pub fn scan_junk(progress: &(dyn Fn(ScanProgress) + Sync)) -> Vec<JunkCategory> {
    let defs = platform_defs();
    let mut found: Vec<JunkCategory> = Vec::new();
    let total = defs.len() as u64;
    for (i, def) in defs.iter().enumerate() {
        progress(ScanProgress::new("junk", def.name, i as u64, total));
        let last_ms = AtomicI64::new(0);
        let on_tick = |current: &str| {
            let now = now_ms();
            let prev = last_ms.load(Ordering::Relaxed);
            if now - prev < 120 {
                return;
            }
            last_ms.store(now, Ordering::Relaxed);
            progress(ScanProgress::new("junk", def.name, i as u64, total).with_current(display_path(current)));
        };
        let m = measure(def, &on_tick);
        if m.size == 0 {
            continue;
        }
        found.push(JunkCategory {
            id: def.id.to_string(),
            name: def.name.to_string(),
            description: def.description.to_string(),
            icon: def.icon.to_string(),
            size: m.size,
            count: m.count,
            locations: m.locations.into_iter().take(24).collect(),
            safe: def.safe,
        });
    }
    progress(ScanProgress::new("junk", "Done", total, total));
    found.sort_by(|a, b| b.size.cmp(&a.size));
    found
}

/* ---------- clean ---------- */

#[derive(Default)]
struct Tally {
    freed: u64,
    removed: u64,
    locked: u64,
    denied: u64,
    refused: u64,
}

fn clean_cache(def: &Def, tally: &mut Tally) {
    let roots = def.roots.map(|f| f()).unwrap_or_default();
    let modified_before = def.keep_newer_than_ms.map(|ms| now_ms() - ms);
    for root in roots {
        let excluded: HashSet<String> = root
            .exclude
            .as_ref()
            .map(|list| list.iter().map(|s| s.to_lowercase()).collect())
            .unwrap_or_default();
        let rd = match fs::read_dir(&root.path) {
            Ok(rd) => rd,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    tally.denied += 1;
                }
                continue;
            }
        };
        let names: Vec<String> = rd
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|n| !excluded.contains(&n.to_lowercase()))
            .collect();
        let outcomes = map_limit(&names, 4, |name, _| {
            delete_cache_entry(&join(&root.path, &[name]), &root.path, DeleteOptions { modified_before })
        });
        for r in outcomes {
            tally.freed = tally.freed.saturating_add(r.freed);
            tally.removed += r.removed;
            tally.locked += r.locked;
            tally.denied += r.denied;
            if r.refused {
                tally.refused += 1;
            }
        }
    }
}

struct EmptyBin {
    freed: u64,
    removed: u64,
    ok: bool,
}

fn empty_recycle_bin() -> EmptyBin {
    let before = measure_recycle_bin();
    let res = crate::util::powershell("Clear-RecycleBin -Force -ErrorAction SilentlyContinue", 180_000);
    if !res.ok {
        return EmptyBin { freed: 0, removed: 0, ok: false };
    }
    let after = measure_recycle_bin();
    EmptyBin {
        freed: (before.size - after.size).max(0.0).round() as u64,
        removed: (before.count - after.count).max(0.0).round() as u64,
        ok: after.count == 0.0,
    }
}

/// Cleans the chosen categories. Locations are always re-derived here; the renderer only sends ids.
pub fn clean_junk(state: &AppState, ids: &Value, progress: &(dyn Fn(ScanProgress) + Sync)) -> CleanResult {
    let wanted: HashSet<String> = ids
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    // Old downloads go to the bin, so they must run after the bin is emptied or they would be erased for good.
    let mut defs: Vec<Def> = platform_defs().into_iter().filter(|d| wanted.contains(d.id)).collect();
    defs.sort_by_key(|d| if d.kind == Kind::Downloads { 1 } else { 0 });

    let mut result = CleanResult::default();
    let mut locked: u64 = 0;
    let mut refused: u64 = 0;
    let mut denied_other: u64 = 0;
    let total = defs.len() as u64;

    for (i, def) in defs.iter().enumerate() {
        progress(ScanProgress::new("clean", def.name, i as u64, total));
        match def.kind {
            Kind::Recycle => {
                let r = empty_recycle_bin();
                result.freed = result.freed.saturating_add(r.freed);
                result.removed += r.removed;
                if !r.ok {
                    result.failed += 1;
                    result.skipped.push("Some Recycle Bin items could not be removed".to_string());
                }
            }
            Kind::Downloads => {
                let old = find_old_downloads();
                let paths = Value::Array(old.paths.iter().cloned().map(Value::String).collect());
                let r = trash_paths(state, &paths);
                result.freed = result.freed.saturating_add(r.freed);
                result.removed += r.removed;
                result.failed += r.failed;
                for s in &r.skipped {
                    result.skipped.push(format!("Old downloads: {s}"));
                }
                if r.removed > 0 {
                    result.skipped.push(format!(
                        "Old downloads went to the {}, so you can restore them",
                        if is_windows() { "Recycle Bin" } else { "Trash" }
                    ));
                }
            }
            Kind::Cache => {
                let mut tally = Tally::default();
                clean_cache(def, &mut tally);
                result.freed = result.freed.saturating_add(tally.freed);
                result.removed += tally.removed;
                result.failed += tally.locked + tally.denied;
                locked += tally.locked;
                refused += tally.refused;
                if tally.denied > 0 && def.admin_note.is_some() {
                    result.skipped.push(def.admin_note.unwrap_or_default().to_string());
                } else {
                    denied_other += tally.denied;
                }
            }
        }
    }

    if locked > 0 {
        result.skipped.insert(0, format!("{} {} in use", format_usize(locked), if locked == 1 { "file" } else { "files" }));
    }
    if denied_other > 0 {
        result.skipped.push(format!(
            "{} protected {} left alone",
            format_usize(denied_other),
            if denied_other == 1 { "file" } else { "files" }
        ));
    }
    if refused > 0 {
        result.skipped.push(format!(
            "{} linked {} skipped for safety",
            format_usize(refused),
            if refused == 1 { "item" } else { "items" }
        ));
    }
    progress(ScanProgress::new("clean", "Done", total, total));
    result
}
