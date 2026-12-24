//! Biggest files under the home folder and on every other fixed drive.
//! Mirrors `electron/services/largeFiles.ts`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use regex::Regex;
use serde_json::Value;

use crate::models::{LargeFile, ScanProgress};
use crate::services::disk::{data_drive_mounts, list_disks};
use crate::services::walk::{walk, WalkFile, WalkOptions};
use crate::state::AppState;
use crate::util::{
    display_path, extension_lower, home_string, is_inside, is_mac, is_windows, join, local_app_data, now_ms,
    resolve_path, same_path,
};

const MAX_RESULTS: usize = 300;
const MAX_ENTRIES: u64 = 2_000_000;
const TOTAL_ENTRIES: u64 = 4_000_000;
const MB: f64 = 1024.0 * 1024.0;

const KINDS: &[(&str, &[&str])] = &[
    ("video", &["mp4", "mkv", "mov", "avi", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp", "m2ts", "mts", "vob", "prproj"]),
    ("archive", &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "lz", "lzma", "cab"]),
    (
        "disk-image",
        &["iso", "img", "dmg", "vhd", "vhdx", "vmdk", "vdi", "qcow2", "wim", "esd", "sparseimage", "hdd"],
    ),
    (
        "installer",
        &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "pkg", "mpkg", "deb", "rpm", "apk", "xapk", "appimage"],
    ),
    ("audio", &["mp3", "wav", "flac", "aac", "m4a", "ogg", "wma", "aiff", "aif", "opus", "alac", "mid"]),
    (
        "photo",
        &[
            "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "heic", "heif", "raw", "cr2", "cr3", "nef", "arw", "dng",
            "psd", "psb", "webp", "avif", "orf", "rw2", "raf",
        ],
    ),
    (
        "document",
        &[
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "csv", "epub", "mobi",
            "pages", "numbers", "key", "indd", "ai", "sketch", "fig",
        ],
    ),
];

pub fn kind_of(name: &str) -> &'static str {
    let ext = extension_lower(name);
    for (kind, exts) in KINDS {
        if exts.contains(&ext.as_str()) {
            return kind;
        }
    }
    "other"
}

/// Regenerable caches are the junk scanner's job; they only add noise here.
const CACHE_DIRS: &[&str] = &[
    "cache", "caches", "code cache", "gpucache", "cache_data", "cache2", "cachestorage", "scriptcache", "shadercache",
    "grshadercache",
];

/// Top-level folders of a data drive that hold the OS, installed apps or volume metadata.
fn drive_skip_top() -> &'static [&'static str] {
    if is_windows() {
        &[
            "windows", "windows.old", "program files", "program files (x86)", "programdata",
            "system volume information", "recovery", "boot", "efi", "perflogs", "windowsapps", "wpsystem",
            "config.msi", "msocache", "onedrivetemp",
        ]
    } else {
        &["system", "library", "private", "usr", "bin", "sbin", "cores", "opt", "etc", "var", "backups.backupdb"]
    }
}

fn number_from_value(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

fn trim(found: &mut Vec<LargeFile>) {
    found.sort_by(|a, b| b.size.cmp(&a.size));
    found.truncate(MAX_RESULTS);
}

/// Biggest files under the home folder and on every other fixed drive, at least minBytes each.
pub fn scan_large_files(state: &AppState, min_bytes: &Value, progress: &(dyn Fn(ScanProgress) + Sync)) -> Vec<LargeFile> {
    let n = number_from_value(min_bytes);
    let min = if n.is_finite() && n >= MB { n } else { 100.0 * MB };
    let home = home_string();
    let app_data = if is_mac() { join(&home, &["Library"]) } else { join(&home, &["AppData"]) };
    let tmp = std::env::temp_dir().to_string_lossy().to_string();
    let skip_exact = [
        join(&local_app_data(), &["Temp"]),
        tmp,
        join(&home, &["Library", "Caches"]),
        join(&home, &[".Trash"]),
        join(&home, &[".cache"]),
    ];
    // walk hands out resolved paths, so a lowercase lookup is enough on the case-insensitive desktop file systems
    let skip_set: HashSet<String> = skip_exact.iter().map(|s| resolve_path(s).to_lowercase()).collect();

    let found: Mutex<Vec<LargeFile>> = Mutex::new(Vec::new());
    let last = AtomicI64::new(0);
    let home_phase = "Looking for large files";
    progress(ScanProgress::new("large", home_phase, 0, 0));

    let collect = |f: &WalkFile| {
        if (f.size as f64) < min {
            return;
        }
        let mut guard = found.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(LargeFile {
            path: f.path.clone(),
            name: f.name.clone(),
            size: f.size,
            modified: f.mtime_ms,
            accessed: f.atime_ms,
            kind: kind_of(&f.name).to_string(),
        });
        if guard.len() > MAX_RESULTS * 10 {
            trim(&mut guard);
        }
    };

    let seen_base: u64 = 0;
    let home_tick = |entries: u64, current: &str| {
        let now = now_ms();
        let prev = last.load(Ordering::Relaxed);
        if now - prev < 120 {
            return;
        }
        last.store(now, Ordering::Relaxed);
        progress(
            ScanProgress::new("large", home_phase, seen_base + entries, 0)
                .with_current(display_path(current)),
        );
    };
    let home_skip = |p: &str, name: &str, _depth: usize| -> bool {
        skip_set.contains(&p.to_lowercase())
            || (CACHE_DIRS.contains(&name.to_lowercase().as_str()) && is_inside(&app_data, p))
    };
    let home_stats = walk(
        &home,
        WalkOptions {
            max_entries: Some(MAX_ENTRIES),
            skip_dir: Some(&home_skip),
            on_file: Some(&collect),
            on_tick: Some(&home_tick),
            ..Default::default()
        },
    );
    let mut seen = home_stats.files + home_stats.dirs;

    let mounts = data_drive_mounts(state);
    let drives: Vec<_> = list_disks(state)
        .into_iter()
        .filter(|d| mounts.iter().any(|m| m == &d.mount))
        .collect();
    let skip_top = drive_skip_top();
    let sys_files = Regex::new(r"(?i)^(pagefile\.sys|hiberfil\.sys|swapfile\.sys|dumpstack\.log(\.tmp)?)$").unwrap();

    for d in drives {
        let budget = MAX_ENTRIES.min(TOTAL_ENTRIES.saturating_sub(seen));
        if budget == 0 {
            break;
        }
        let phase = format!("Looking on {}", d.label);
        progress(ScanProgress::new("large", &phase, seen, 0));
        let seen_at_start = seen;
        let tick = |entries: u64, current: &str| {
            let now = now_ms();
            let prev = last.load(Ordering::Relaxed);
            if now - prev < 120 {
                return;
            }
            last.store(now, Ordering::Relaxed);
            progress(
                ScanProgress::new("large", &phase, seen_at_start + entries, 0)
                    .with_current(display_path(current)),
            );
        };
        let skip_dir = |p: &str, name: &str, depth: usize| -> bool {
            is_inside(&home, p)
                || same_path(&home, p)
                || (depth == 1
                    && (skip_top.contains(&name.to_lowercase().as_str())
                        || name.starts_with(if is_windows() { '$' } else { '.' })))
        };
        let on_file = |f: &WalkFile| {
            if f.depth == 1 && sys_files.is_match(&f.name) {
                return;
            }
            collect(f);
        };
        let stats = walk(
            &d.mount,
            WalkOptions {
                max_entries: Some(budget),
                skip_dir: Some(&skip_dir),
                on_file: Some(&on_file),
                on_tick: Some(&tick),
                ..Default::default()
            },
        );
        seen = seen.saturating_add(stats.files + stats.dirs);
    }

    let mut result = found.into_inner().unwrap_or_else(|e| e.into_inner());
    trim(&mut result);
    progress(ScanProgress::new("large", "Done", result.len() as u64, result.len() as u64));
    result
}
