//! Byte-identical duplicate finder: size groups -> partial SHA-1 -> full SHA-256.
//! Mirrors `electron/services/duplicates.ts`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::Hash;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use regex::Regex;
use sha2::Digest;

use crate::models::{DuplicateFile, DuplicateGroup, ScanProgress};
use crate::util::{
    hex_encode, home_string, is_mac, join, known_folder, mtime_ms, now_ms, powershell_path, resolve_path,
    run_command_with_stdin, KnownFolder,
};

const MIN_SIZE: u64 = 1024 * 1024;
const EDGE: u64 = 64 * 1024;
const MAX_FILES: usize = 400_000;
const MAX_GROUPS: usize = 200;

#[derive(Clone, Debug)]
struct Entry {
    path: String,
    size: u64,
    modified: i64,
}

/// Hidden folders, dependency trees and macOS packages (Photos/Music libraries, apps)
/// hold files the user does not manage directly; removing a "duplicate" inside them breaks the package.
const SKIP_DIRS: &[&str] =
    &["node_modules", "$recycle.bin", "system volume information", "__pycache__", "bower_components"];

fn package_ext() -> Regex {
    Regex::new(r"(?i)\.(app|photoslibrary|photolibrary|musiclibrary|tvlibrary|imovielibrary|fcpbundle|logicx|band|aplibrary|lrdata|lrlibrary|bundle|framework|plugin|kext|xcodeproj|xcworkspace|pkg|mpkg|sparsebundle|rtfd|pages|numbers|key|vmwarevm|pvm|utm)$").unwrap()
}

fn scan_roots() -> Vec<String> {
    let home = home_string();
    let names: [&str; 6] =
        ["Desktop", "Documents", "Downloads", "Pictures", if is_mac() { "Movies" } else { "Videos" }, "Music"];
    let mut candidates: Vec<String> = names.iter().map(|n| join(&home, &[n])).collect();
    // Windows folders are often redirected (e.g. into OneDrive); the shell API knows the real locations.
    for key in [
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Downloads,
        KnownFolder::Pictures,
        KnownFolder::Videos,
        KnownFolder::Music,
    ] {
        candidates.push(known_folder(key));
    }
    let norm = |p: &str| -> String {
        let r = resolve_path(p);
        if cfg!(target_os = "linux") {
            r
        } else {
            r.to_lowercase()
        }
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut unique: Vec<String> = Vec::new();
    for p in &candidates {
        let n = norm(p);
        if seen.insert(n) {
            unique.push(resolve_path(p));
        }
    }
    let sep = std::path::MAIN_SEPARATOR;
    let norms: Vec<String> = unique.iter().map(|p| norm(p)).collect();
    // Drop roots that sit inside another root so nothing is walked twice.
    unique
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            !norms.iter().enumerate().any(|(j, o)| j != *i && norms[*i].starts_with(&format!("{o}{sep}")))
        })
        .map(|(_, p)| p.clone())
        .collect()
}

fn inode_key(path: &str, m: &fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        let ino = m.ino();
        if ino != 0 {
            return Some(format!("{}:{}", m.dev(), ino));
        }
        None
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let _ = m;
        let file = fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `file` owns a valid handle for the duration of the call and `info` is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return None;
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        if index != 0 {
            Some(format!("{}:{}", info.dwVolumeSerialNumber, index))
        } else {
            None
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, m);
        None
    }
}

struct Shared {
    queue: Vec<String>,
    active: usize,
    stop: bool,
    seen: u64,
    files: Vec<Entry>,
    inodes: HashSet<String>,
}

struct VisitOut {
    subdirs: Vec<String>,
    entries: Vec<Entry>,
    seen: u64,
}

fn visit_dir(
    dir: &str,
    state: &Mutex<Shared>,
    skip_dirs: &HashSet<&'static str>,
    pkg_ext: &Regex,
    report: &(dyn Fn(u64, &str) + Sync),
) -> VisitOut {
    let mut out = VisitOut { subdirs: Vec::new(), entries: Vec::new(), seen: 0 };
    let Ok(rd) = fs::read_dir(dir) else { return out };
    let names: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    let seen_now = state.lock().unwrap_or_else(|e| e.into_inner()).seen;
    report(seen_now, dir);
    for name in names {
        if name.starts_with('.') {
            continue;
        }
        let full = join(dir, &[&name]);
        // lstat reports symlinks and Windows junctions as links; never follow them.
        let Ok(st) = fs::symlink_metadata(&full) else { continue };
        if st.file_type().is_symlink() {
            continue;
        }
        if st.is_dir() {
            if !skip_dirs.contains(name.to_lowercase().as_str()) && !pkg_ext.is_match(&name) {
                out.subdirs.push(full);
            }
            continue;
        }
        if !st.is_file() {
            continue;
        }
        out.seen += 1;
        let size = st.len();
        if size < MIN_SIZE {
            continue;
        }
        // macOS iCloud "dataless" files have no local blocks; reading them would download them.
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            if st.blocks() == 0 {
                continue;
            }
        }
        // Hard links, or one file reached through two scan roots, share storage: a second name is not a
        // real copy, and offering it for the Trash would remove the only copy.
        if let Some(key) = inode_key(&full, &st) {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.inodes.insert(key) {
                continue;
            }
        }
        out.entries.push(Entry { path: full, size, modified: mtime_ms(&st) });
    }
    out
}

fn walk_worker(
    state: &Mutex<Shared>,
    cv: &Condvar,
    skip_dirs: &HashSet<&'static str>,
    pkg_ext: &Regex,
    report: &(dyn Fn(u64, &str) + Sync),
) {
    loop {
        let dir = {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if st.stop {
                    return;
                }
                if st.files.len() >= MAX_FILES {
                    if st.active == 0 {
                        st.stop = true;
                        cv.notify_all();
                        return;
                    }
                    st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                if let Some(d) = st.queue.pop() {
                    st.active += 1;
                    break d;
                }
                if st.active == 0 {
                    st.stop = true;
                    cv.notify_all();
                    return;
                }
                st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let out = visit_dir(&dir, state, skip_dirs, pkg_ext, report);
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.active -= 1;
        st.seen += out.seen;
        if st.files.len() < MAX_FILES {
            st.files.extend(out.entries);
            st.queue.extend(out.subdirs);
        }
        if st.queue.is_empty() && st.active == 0 {
            st.stop = true;
        }
        cv.notify_all();
    }
}

fn walk_roots(roots: &[String], report: &(dyn Fn(u64, &str) + Sync)) -> Vec<Entry> {
    let skip_dirs: HashSet<&'static str> = SKIP_DIRS.iter().copied().collect();
    let pkg_ext = package_ext();
    let mut queue: Vec<String> = Vec::new();
    for root in roots {
        if let Ok(st) = fs::symlink_metadata(root) {
            if st.is_dir() && !st.file_type().is_symlink() {
                queue.push(root.clone());
            }
        }
    }
    let state: Mutex<Shared> =
        Mutex::new(Shared { queue, active: 0, stop: false, seen: 0, files: Vec::new(), inodes: HashSet::new() });
    let cv = Condvar::new();
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| walk_worker(&state, &cv, &skip_dirs, &pkg_ext, report));
        }
    });
    state.into_inner().unwrap_or_else(|e| e.into_inner()).files
}

/// Cloud placeholders (OneDrive, Dropbox, iCloud for Windows) look like normal files but
/// reading them downloads the whole file. Windows marks them with recall/offline attributes.
#[cfg(windows)]
fn windows_local_only(entries: Vec<Entry>) -> Vec<Entry> {
    if entries.is_empty() {
        return entries;
    }
    let script = [
        "[Console]::InputEncoding = [Text.Encoding]::UTF8",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8",
        "$paths = [Console]::In.ReadToEnd() -split \"`n\"",
        "foreach ($p in $paths) { if ($p) { try { [int][IO.File]::GetAttributes($p.TrimEnd(\"`r\")) } catch { -1 } } }",
    ]
    .join("; ");
    let ps = powershell_path();
    let args: Vec<String> = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-Command".to_string(),
        script,
    ];
    let stdin = entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>().join("\n").into_bytes();
    let res = run_command_with_stdin(&ps, &args, Some(stdin), std::time::Duration::from_millis(60_000));
    if !res.ok {
        return Vec::new();
    }
    let attrs: Vec<f64> = res
        .stdout
        .split('\n')
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|l| l.parse::<f64>().unwrap_or(f64::NAN))
        .collect();
    // If we cannot tell, skip everything rather than risk pulling files from the cloud.
    if attrs.len() != entries.len() {
        return Vec::new();
    }
    const CLOUD: i64 = 0x1000 | 0x40000 | 0x400000; // OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS
    entries
        .into_iter()
        .zip(attrs.into_iter())
        .filter(|(_, a)| a.is_finite() && *a >= 0.0 && ((*a as i64) & CLOUD) == 0)
        .map(|(e, _)| e)
        .collect()
}

#[cfg(not(windows))]
fn windows_local_only(entries: Vec<Entry>) -> Vec<Entry> {
    entries
}

fn partial_hash(e: &Entry) -> Option<String> {
    let mut f = fs::File::open(&e.path).ok()?;
    let mut head = Vec::new();
    f.by_ref().take(EDGE).read_to_end(&mut head).ok()?;
    let start = e.size.saturating_sub(EDGE);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    f.by_ref().take(EDGE).read_to_end(&mut tail).ok()?;
    let mut h = sha1::Sha1::new();
    h.update(&head);
    h.update(&tail);
    Some(hex_encode(&h.finalize()))
}

fn full_hash(e: &Entry) -> Option<String> {
    let mut f = fs::File::open(&e.path).ok()?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(hex_encode(&h.finalize()))
}

/// Groups items by key (skipping `None`), keeping first-seen key order and only groups with 2+ items.
fn group_by<K: Hash + Eq + Clone, T: Clone>(items: &[T], keys: &[Option<K>]) -> Vec<(K, Vec<T>)> {
    let mut order: Vec<K> = Vec::new();
    let mut map: HashMap<K, Vec<T>> = HashMap::new();
    for (item, key) in items.iter().zip(keys.iter()) {
        let Some(k) = key else { continue };
        if !map.contains_key(k) {
            order.push(k.clone());
        }
        map.entry(k.clone()).or_default().push(item.clone());
    }
    order
        .into_iter()
        .filter_map(|k| {
            let v = map.remove(&k)?;
            if v.len() > 1 {
                Some((k, v))
            } else {
                None
            }
        })
        .collect()
}

struct Throttled<'a> {
    progress: &'a (dyn Fn(ScanProgress) + Sync),
    last: AtomicI64,
}

impl Throttled<'_> {
    fn send(&self, p: ScanProgress) {
        let now = now_ms();
        if now - self.last.load(Ordering::Relaxed) < 120 && p.done != p.total {
            return;
        }
        self.last.store(now, Ordering::Relaxed);
        (self.progress)(p);
    }
}

pub fn scan_duplicates(progress: &(dyn Fn(ScanProgress) + Sync)) -> Vec<DuplicateGroup> {
    let send = Throttled { progress, last: AtomicI64::new(0) };
    send.send(ScanProgress::new("dupes", "Looking for files", 0, 0));
    let report = |seen: u64, dir: &str| {
        send.send(ScanProgress::new("dupes", "Looking for files", seen, 0).with_current(dir));
    };
    let files = walk_roots(&scan_roots(), &report);

    // Only files sharing an exact size can be duplicates.
    let size_keys: Vec<Option<u64>> = files.iter().map(|f| Some(f.size)).collect();
    let by_size = group_by(&files, &size_keys);
    let size_candidates: Vec<Entry> = by_size.into_iter().flat_map(|(_, g)| g).collect();
    let size_candidates = windows_local_only(size_candidates);

    let partial_total = size_candidates.len() as u64;
    let partial_done = AtomicU64::new(0);
    let partial_keys: Vec<Option<String>> = crate::services::walk::map_limit(&size_candidates, 6, |e, _i| {
        let h = partial_hash(e);
        let d = partial_done.fetch_add(1, Ordering::SeqCst) + 1;
        send.send(
            ScanProgress::new("dupes", "Comparing files", d, partial_total).with_current(e.path.clone()),
        );
        h.map(|h| format!("{}:{}", e.size, h))
    });
    let partial_groups = group_by(&size_candidates, &partial_keys);

    let full_candidates: Vec<Entry> = partial_groups.into_iter().flat_map(|(_, g)| g).collect();
    let full_total = full_candidates.len() as u64;
    let full_done = AtomicU64::new(0);
    let full_keys: Vec<Option<String>> = crate::services::walk::map_limit(&full_candidates, 4, |e, _i| {
        let h = full_hash(e);
        let d = full_done.fetch_add(1, Ordering::SeqCst) + 1;
        send.send(
            ScanProgress::new("dupes", "Checking contents", d, full_total).with_current(e.path.clone()),
        );
        h
    });

    // sha256 over the whole content: equal hashes with equal sizes are byte-identical files.
    let mut groups: Vec<DuplicateGroup> = group_by(&full_candidates, &full_keys)
        .into_iter()
        .map(|(hash, g)| {
            let size = g.first().map(|f| f.size).unwrap_or(0);
            let mut files: Vec<DuplicateFile> =
                g.iter().map(|f| DuplicateFile { path: f.path.clone(), modified: f.modified }).collect();
            files.sort_by(|a, b| b.modified.cmp(&a.modified));
            DuplicateGroup { hash, size, files }
        })
        .collect();
    groups.sort_by(|a, b| {
        let ka = a.size as u128 * a.files.len().saturating_sub(1) as u128;
        let kb = b.size as u128 * b.files.len().saturating_sub(1) as u128;
        kb.cmp(&ka)
    });
    progress(ScanProgress::new("dupes", "Done", groups.len() as u64, groups.len() as u64));
    groups.truncate(MAX_GROUPS);
    groups
}
