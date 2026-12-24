//! Disk space breakdown: the home folder or a whole fixed drive, two levels deep.
//! Mirrors `electron/services/spaces.ts`.

use std::fs;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Mutex;

use regex::Regex;

use crate::models::{DiskInfo, ScanProgress, SpaceNode};
use crate::services::disk::{get_disk, list_disks, same_mount};
use crate::services::walk::{walk, WalkFile, WalkOptions};
use crate::state::AppState;
use crate::util::{
    base_name, char_len, display_path, format_usize, home_string, is_inside, is_mac, is_windows, join, known_folders,
    now_ms, same_path, DAY_MS,
};

const MAX_ENTRIES: i64 = 2_000_000;
const MAX_CHILDREN: usize = 12;
const LOOSE_FILE_MIN: u64 = 256 * 1024 * 1024;
const OLD_MS: i64 = 90 * DAY_MS;

/// Path segments that mark regenerable data inside AppData / Library (approximate on purpose).
fn cache_segment() -> Regex {
    Regex::new(r"(?i)(^|[\\/])(cache|caches|code cache|gpucache|cache_data|cache2|cachestorage|scriptcache|shadercache|grshadercache|temp|tmp|crashdumps|logs|npm-cache|deriveddata)([\\/]|$)").unwrap()
}

fn system_files() -> Regex {
    Regex::new(r"(?i)^(pagefile\.sys|hiberfil\.sys|swapfile\.sys|dumpstack\.log(\.tmp)?|bootmgr|bootnxt|bootsect\.bak)$").unwrap()
}

fn is_code_name(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "source" | "src" | "dev" | "develop" | "development" | "project" | "projects" | "code" | "repo" | "repos"
            | "git" | "github" | "workspace" | "workspaces"
    )
}

fn is_game_name(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "game" | "games" | "xboxgames" | "steam" | "steamlibrary" | "epic games" | "gog games" | "riot games"
            | "ea games" | "ubisoft"
    )
}

/// Top-level folders of a drive that belong to the OS or to installed apps.
fn system_top() -> &'static [&'static str] {
    if is_windows() {
        &[
            "windows", "windows.old", "program files", "program files (x86)", "programdata", "recovery", "boot", "efi",
            "perflogs", "windowsapps", "wpsystem", "config.msi", "msocache", "onedrivetemp", "$sysreset",
            "$winreagent", "$windows.~bt", "$windows.~ws", "$getcurrent", "inetpub", "intel", "amd", "nvidia",
        ]
    } else {
        &["system", "library", "private", "usr", "bin", "sbin", "cores", "opt", "etc", "var", "tmp"]
    }
}

/// Never walked: recycle bins, volume metadata and (on macOS) mirrors of other volumes.
fn skip_top() -> &'static [&'static str] {
    if is_windows() {
        &["$recycle.bin", "system volume information", "documents and settings"]
    } else {
        &[
            ".trashes", ".spotlight-v100", ".fseventsd", ".documentrevisions-v100", ".temporaryitems", ".vol",
            ".mobilebackups", "volumes", "dev", "home", "net", "network",
        ]
    }
}

fn icon_for(name: &str, is_dir: bool, abs_path: &str, known: &std::collections::HashMap<&'static str, String>) -> String {
    if !is_dir {
        return "file".to_string();
    }
    let n = name.to_lowercase();
    let k = |key: &str| known.get(key).map(|s| s.as_str()).unwrap_or("");
    if n == "desktop" || same_path(abs_path, k("desktop")) {
        return "folder".to_string();
    }
    if n == "documents" || same_path(abs_path, k("documents")) {
        return "doc".to_string();
    }
    if n == "downloads" || same_path(abs_path, k("downloads")) {
        return "down".to_string();
    }
    if n == "pictures" || same_path(abs_path, k("pictures")) {
        return "photo".to_string();
    }
    if n == "videos" || n == "movies" || same_path(abs_path, k("videos")) {
        return "video".to_string();
    }
    if n == "music" || same_path(abs_path, k("music")) {
        return "music".to_string();
    }
    if n == "appdata" || n == "library" {
        return "layers".to_string();
    }
    if n.starts_with("onedrive") || n == "icloud drive" || n == "dropbox" || n == "google drive" {
        return "cloud".to_string();
    }
    if is_code_name(name) {
        return "code".to_string();
    }
    if is_game_name(name) {
        return "game".to_string();
    }
    "folder".to_string()
}

fn display_name(name: &str) -> String {
    if name.eq_ignore_ascii_case("appdata") {
        "App data".to_string()
    } else {
        name.to_string()
    }
}

#[derive(Clone, Default)]
struct Bucket {
    size: u64,
    reclaimable: u64,
    is_dir: bool,
}

/// Insertion-ordered buckets (like the JS `Map`), so equal sizes keep a stable, predictable order.
#[derive(Default)]
struct Buckets {
    list: Vec<(String, Bucket)>,
}

impl Buckets {
    fn ensure(&mut self, key: &str, is_dir: bool) -> &mut Bucket {
        if let Some(idx) = self.list.iter().position(|(k, _)| k == key) {
            return &mut self.list[idx].1;
        }
        self.list.push((key.to_string(), Bucket { size: 0, reclaimable: 0, is_dir }));
        &mut self.list.last_mut().expect("bucket just pushed").1
    }
}

fn to_children(parent: &str, buckets: &Buckets, known: &std::collections::HashMap<&'static str, String>) -> Vec<SpaceNode> {
    let mut all: Vec<SpaceNode> = buckets
        .list
        .iter()
        .filter(|(_, b)| b.size > 0)
        .map(|(name, b)| {
            let p = join(parent, &[name]);
            SpaceNode {
                name: name.clone(),
                path: p.clone(),
                size: b.size,
                kind: if b.is_dir { "folder".to_string() } else { "file".to_string() },
                icon: icon_for(name, b.is_dir, &p, known),
                reclaimable: b.reclaimable,
                children: None,
            }
        })
        .collect();
    all.sort_by(|a, b| b.size.cmp(&a.size));
    let mut shown: Vec<SpaceNode> = all.iter().take(MAX_CHILDREN).cloned().collect();
    let rest = &all[MAX_CHILDREN.min(all.len())..];
    if !rest.is_empty() {
        shown.push(SpaceNode {
            name: format!("{} more items", format_usize(rest.len() as u64)),
            path: parent.to_string(),
            size: rest.iter().fold(0u64, |s, n| s.saturating_add(n.size)),
            kind: "other".to_string(),
            icon: "more".to_string(),
            reclaimable: rest.iter().fold(0u64, |s, n| s.saturating_add(n.reclaimable)),
            children: None,
        });
    }
    shown
}

fn sum_size(nodes: &[SpaceNode]) -> u64 {
    nodes.iter().fold(0u64, |s, n| s.saturating_add(n.size))
}

fn sum_reclaimable(nodes: &[SpaceNode]) -> u64 {
    nodes.iter().fold(0u64, |s, n| s.saturating_add(n.reclaimable))
}

/// Shared state of one scan: entry budget, throttled progress and step counter.
struct Scan<'a> {
    progress: &'a (dyn Fn(ScanProgress) + Sync),
    budget: AtomicI64,
    done: AtomicU64,
    total: AtomicU64,
    last: AtomicI64,
    cutoff: i64,
    known: std::collections::HashMap<&'static str, String>,
}

impl<'a> Scan<'a> {
    fn new(progress: &'a (dyn Fn(ScanProgress) + Sync)) -> Self {
        Self {
            progress,
            budget: AtomicI64::new(MAX_ENTRIES),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            last: AtomicI64::new(0),
            cutoff: now_ms() - OLD_MS,
            known: known_folders(),
        }
    }

    fn step(&self, phase: &str, current: Option<String>) {
        let mut p = ScanProgress::new("spaces", phase, self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        p.current = current;
        (self.progress)(p);
    }

    fn tick(&self, phase: &str, current: &str) {
        let now = now_ms();
        if now - self.last.load(Ordering::Relaxed) < 120 {
            return;
        }
        self.last.store(now, Ordering::Relaxed);
        self.step(phase, Some(display_path(current)));
    }
}

struct MeasureOpts<'a> {
    label: String,
    icon: String,
    kind: &'static str,
    /// a folder inside `dir` to leave out (the home folder when measuring C:\Users)
    exclude: Option<String>,
    /// extra subtrees to leave out entirely
    skip: Option<&'a (dyn Fn(&str) -> bool + Sync)>,
}

/// Walks one folder; its direct children become the drill-down level. None when empty or out of budget.
fn measure(scan: &Scan<'_>, dir: &str, opts: MeasureOpts<'_>) -> Option<SpaceNode> {
    let budget = scan.budget.load(Ordering::Relaxed);
    if budget <= 0 {
        return None;
    }
    let phase = format!("Measuring {}", opts.label);
    scan.step(&phase, None);
    let downloads = scan.known.get("downloads").cloned().unwrap_or_default();
    let is_downloads = same_path(dir, &downloads);
    let base = base_name(dir).to_lowercase();
    let is_appdata = (base == "appdata" || base == "library") && is_inside(&home_string(), dir);
    let buckets: Mutex<Buckets> = Mutex::new(Buckets::default());
    let sep = std::path::MAIN_SEPARATOR;
    let prefix = dir.len() + usize::from(!dir.ends_with(sep));
    let cache_re = cache_segment();
    let exclude = opts.exclude.clone();
    let extra_skip = opts.skip;

    let skip_dir = |p: &str, _name: &str, _depth: usize| -> bool {
        exclude.as_ref().map_or(false, |e| same_path(p, e)) || extra_skip.map_or(false, |s| s(p))
    };
    let on_dir = |p: &str, depth: usize| {
        if depth == 1 {
            let key = base_name(p);
            buckets.lock().unwrap_or_else(|e| e.into_inner()).ensure(&key, true);
        }
    };
    let on_file = |f: &WalkFile| {
        let Some(rel) = f.path.get(prefix..) else { return };
        if rel.is_empty() {
            return;
        }
        let cut = rel.find(sep);
        let key = match cut {
            Some(i) => &rel[..i],
            None => rel,
        };
        let is_dir_bucket = cut.is_some();
        let mut guard = buckets.lock().unwrap_or_else(|e| e.into_inner());
        let b = guard.ensure(key, is_dir_bucket);
        b.size = b.size.saturating_add(f.size);
        if is_downloads && f.mtime_ms.max(f.birthtime_ms) < scan.cutoff {
            b.reclaimable = b.reclaimable.saturating_add(f.size);
        } else if is_appdata && cache_re.is_match(rel) {
            b.reclaimable = b.reclaimable.saturating_add(f.size);
        }
    };
    let on_tick = |_n: u64, current: &str| scan.tick(&phase, current);

    let stats = walk(
        dir,
        WalkOptions {
            max_entries: Some(budget.max(0) as u64),
            skip_dir: Some(&skip_dir),
            on_dir: Some(&on_dir),
            on_file: Some(&on_file),
            on_tick: Some(&on_tick),
            ..Default::default()
        },
    );
    let used = (stats.files + stats.dirs) as i64;
    scan.budget.store(budget - used, Ordering::Relaxed);
    scan.done.fetch_add(1, Ordering::Relaxed);
    if stats.bytes == 0 {
        return None;
    }
    let buckets = buckets.into_inner().unwrap_or_else(|e| e.into_inner());
    let reclaimable = buckets.list.iter().fold(0u64, |s, (_, b)| s.saturating_add(b.reclaimable));
    Some(SpaceNode {
        name: opts.label,
        path: dir.to_string(),
        size: stats.bytes,
        kind: opts.kind.to_string(),
        icon: opts.icon,
        reclaimable,
        children: Some(to_children(dir, &buckets, &scan.known)),
    })
}

#[derive(Clone)]
struct FileEntry {
    name: String,
    size: Option<u64>,
}

#[derive(Default)]
struct TopLevel {
    folders: Vec<String>,
    files: Vec<FileEntry>,
}

fn read_top(dir: &str, is_drive_root: bool) -> TopLevel {
    let mut out = TopLevel::default();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    let skip = skip_top();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if is_drive_root && skip.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let full = join(dir, &[&name]);
        let ft = entry.file_type().ok();
        if let Some(t) = &ft {
            if t.is_symlink() {
                continue;
            }
            if t.is_dir() {
                out.folders.push(name);
                continue;
            }
        } else {
            continue;
        }
        // lstat everything else so junctions such as "My Documents" are never followed
        match fs::symlink_metadata(&full) {
            Ok(st) => {
                let t = st.file_type();
                if t.is_symlink() {
                    continue;
                }
                if st.is_dir() {
                    out.folders.push(name);
                } else if st.is_file() {
                    out.files.push(FileEntry { name, size: Some(st.len()) });
                }
            }
            Err(_) => {
                // hiberfil.sys and friends refuse to be opened; their size may still be listed by the OS
                if ft.map_or(false, |t| t.is_file()) {
                    out.files.push(FileEntry { name, size: None });
                }
            }
        }
    }
    out
}

/// Sizes of a Windows drive root's files that cannot be opened (hiberfil.sys, swapfile.sys).
fn root_file_sizes(mount: &str) -> std::collections::HashMap<String, u64> {
    let mut sizes: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    if !is_windows() {
        return sizes;
    }
    let mb = mount.as_bytes();
    if mb.len() != 3 || !mb[0].is_ascii_uppercase() || mb[1] != b':' || mb[2] != b'\\' {
        return sizes;
    }
    let script = format!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; @(Get-ChildItem -LiteralPath '{}' -Force -File -ErrorAction SilentlyContinue | Select-Object Name,Length) | ConvertTo-Json -Compress",
        mount
    );
    let ps = crate::util::powershell_path();
    let args = vec![
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-Command".to_string(),
        script,
    ];
    let res = crate::util::run_command(&ps, &args, std::time::Duration::from_millis(10_000));
    if !res.ok {
        return sizes;
    }
    let trimmed = res.stdout.trim();
    if trimmed.is_empty() {
        return sizes;
    }
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) else { return sizes };
    let rows: Vec<&serde_json::Value> = match &parsed {
        serde_json::Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    for row in rows {
        let name = row.get("Name").and_then(|v| v.as_str());
        let Some(name) = name else { continue };
        let len = row.get("Length");
        let size: Option<f64> = match len {
            Some(serde_json::Value::Number(n)) => n.as_f64(),
            Some(serde_json::Value::Null) => Some(0.0),
            Some(serde_json::Value::String(s)) => s.trim().parse::<f64>().ok(),
            _ => None,
        };
        if let Some(n) = size {
            if n.is_finite() && n >= 0.0 {
                sizes.insert(name.to_lowercase(), n.round() as u64);
            }
        }
    }
    sizes
}

/// Big loose files stand alone; the rest are grouped as "Loose files".
fn loose_nodes(dir: &str, files: &[FileEntry], known: &std::collections::HashMap<&'static str, String>) -> Vec<SpaceNode> {
    let mut out: Vec<SpaceNode> = Vec::new();
    for f in files {
        let Some(size) = f.size else { continue };
        if size >= LOOSE_FILE_MIN {
            out.push(SpaceNode {
                name: f.name.clone(),
                path: join(dir, &[&f.name]),
                size,
                kind: "file".to_string(),
                icon: "file".to_string(),
                reclaimable: 0,
                children: None,
            });
        }
    }
    let mut small = Buckets::default();
    let mut total: u64 = 0;
    for f in files {
        let Some(size) = f.size else { continue };
        if size >= LOOSE_FILE_MIN || size == 0 {
            continue;
        }
        let b = small.ensure(&f.name, false);
        b.size = size;
        total = total.saturating_add(size);
    }
    if total > 0 {
        out.push(SpaceNode {
            name: "Loose files".to_string(),
            path: dir.to_string(),
            size: total,
            kind: "file".to_string(),
            icon: "file".to_string(),
            reclaimable: 0,
            children: Some(to_children(dir, &small, known)),
        });
    }
    out
}

/// The home folder's own breakdown: one node per top-level folder plus loose files.
fn home_children(scan: &Scan<'_>, home: &str, top: &TopLevel) -> Vec<SpaceNode> {
    let mut children: Vec<SpaceNode> = Vec::new();
    for name in &top.folders {
        let dir = join(home, &[name]);
        let node = measure(
            scan,
            &dir,
            MeasureOpts {
                label: display_name(name),
                icon: icon_for(name, true, &dir, &scan.known),
                kind: "folder",
                exclude: None,
                skip: None,
            },
        );
        if let Some(n) = node {
            children.push(n);
        }
    }
    children.extend(loose_nodes(home, &top.files, &scan.known));
    children
}

/// Whatever the walk could not see (OS metadata, recycle bin, protected folders) as one bubble.
fn remainder_node(disk: Option<&DiskInfo>, measured: u64, name: &str) -> Option<SpaceNode> {
    let disk = disk?;
    let other = disk.used as i128 - measured as i128;
    if other <= 0 {
        return None;
    }
    Some(SpaceNode {
        name: name.to_string(),
        path: disk.mount.clone(),
        size: other as u64,
        kind: "other".to_string(),
        icon: "chip".to_string(),
        reclaimable: 0,
        children: None,
    })
}

fn scan_home(state: &AppState, scan: &Scan<'_>) -> SpaceNode {
    let home = home_string();
    let top = read_top(&home, false);
    scan.total.store(top.folders.len() as u64, Ordering::Relaxed);
    let mut children = home_children(scan, &home, &top);

    let home_size = sum_size(&children);
    let disk = get_disk(state).ok();
    if let Some(rest) = remainder_node(disk.as_ref(), home_size, "System & apps") {
        children.push(rest);
    }

    children.sort_by(|a, b| b.size.cmp(&a.size));
    scan.done.store(scan.total.load(Ordering::Relaxed), Ordering::Relaxed);
    scan.step("Done", None);
    SpaceNode {
        name: "Home".to_string(),
        path: home,
        size: sum_size(&children),
        kind: "folder".to_string(),
        icon: "user".to_string(),
        reclaimable: sum_reclaimable(&children),
        children: Some(children),
    }
}

fn scan_drive(scan: &Scan<'_>, disk: &DiskInfo) -> SpaceNode {
    let mount = disk.mount.clone();
    let home = home_string();
    let has_home = is_inside(&mount, &home);
    let top = read_top(&mount, true);
    let home_top = if has_home { Some(read_top(&home, false)) } else { None };
    scan.total.store(
        top.folders.len() as u64 + home_top.as_ref().map_or(0u64, |h| h.folders.len() as u64),
        Ordering::Relaxed,
    );

    let mut children: Vec<SpaceNode> = Vec::new();

    // the user's own files first, so a budget cut lands on system folders instead
    if let Some(ht) = &home_top {
        let mut kids = home_children(scan, &home, ht);
        let size = sum_size(&kids);
        if size > 0 {
            let reclaimable = sum_reclaimable(&kids);
            kids.sort_by(|a, b| b.size.cmp(&a.size));
            children.push(SpaceNode {
                name: "Your files".to_string(),
                path: home.clone(),
                size,
                kind: "folder".to_string(),
                icon: "user".to_string(),
                reclaimable,
                children: Some(kids),
            });
        }
    }

    let sys_top = system_top();
    let is_system_name = |n: &str| sys_top.contains(&n.to_lowercase().as_str()) || (is_windows() && n.starts_with('$'));
    let mut ordered = top.folders.clone();
    ordered.sort_by_key(|n| is_system_name(n));

    // macOS mirrors the Data volume under /System/Volumes; counting it again would double everything
    let mac_skip = |p: &str| is_mac() && disk.system && same_path(p, "/System/Volumes");
    let sys_re = system_files();

    for name in &ordered {
        let dir = join(&mount, &[name]);
        let system = is_system_name(name);
        let holds_home = has_home && is_inside(&dir, &home);
        let icon = if system {
            "chip".to_string()
        } else if is_mac() && name == "Applications" {
            "apps".to_string()
        } else if holds_home {
            "folder".to_string()
        } else {
            icon_for(name, true, &dir, &scan.known)
        };
        let node = measure(
            scan,
            &dir,
            MeasureOpts {
                label: name.clone(),
                icon,
                kind: if system { "other" } else { "folder" },
                exclude: if holds_home { Some(home.clone()) } else { None },
                skip: Some(&mac_skip),
            },
        );
        if let Some(n) = node {
            children.push(n);
        }
    }

    let mut known: Vec<FileEntry> = top.files.iter().filter(|f| f.size.is_some()).cloned().collect();
    let unknown: Vec<FileEntry> = top.files.iter().filter(|f| f.size.is_none()).cloned().collect();
    if !unknown.is_empty() {
        let listed = root_file_sizes(&mount);
        for f in &unknown {
            if let Some(size) = listed.get(&f.name.to_lowercase()) {
                known.push(FileEntry { name: f.name.clone(), size: Some(*size) });
            }
        }
    }
    let sys_files: Vec<FileEntry> = known.iter().filter(|f| sys_re.is_match(&f.name)).cloned().collect();
    for f in &sys_files {
        if let Some(size) = f.size {
            if size > 0 {
                children.push(SpaceNode {
                    name: f.name.clone(),
                    path: join(&mount, &[&f.name]),
                    size,
                    kind: "other".to_string(),
                    icon: "chip".to_string(),
                    reclaimable: 0,
                    children: None,
                });
            }
        }
    }
    let other_files: Vec<FileEntry> = known.iter().filter(|f| !sys_re.is_match(&f.name)).cloned().collect();
    children.extend(loose_nodes(&mount, &other_files, &scan.known));

    let rest_name = if disk.system { "System & hidden" } else { "Hidden & reserved" };
    if let Some(rest) = remainder_node(Some(disk), sum_size(&children), rest_name) {
        children.push(rest);
    }

    children.sort_by(|a, b| b.size.cmp(&a.size));
    scan.done.store(scan.total.load(Ordering::Relaxed), Ordering::Relaxed);
    scan.step("Done", None);
    SpaceNode {
        name: disk.label.clone(),
        path: mount,
        size: sum_size(&children),
        kind: "folder".to_string(),
        icon: "layers".to_string(),
        reclaimable: sum_reclaimable(&children),
        children: Some(children),
    }
}

/// Breaks down the home folder (root None) or a whole fixed drive by size, two levels deep.
pub fn scan_spaces(
    state: &AppState,
    progress: &(dyn Fn(ScanProgress) + Sync),
    root: Option<String>,
) -> Result<SpaceNode, String> {
    let scan = Scan::new(progress);
    let Some(root) = root else { return Ok(scan_home(state, &scan)) };
    if root.is_empty() || char_len(&root) > 260 || root.contains('\0') {
        return Err("That drive is not available".to_string());
    }
    let disks = list_disks(state);
    let disk = disks
        .into_iter()
        .find(|d| same_mount(&d.mount, &root))
        .ok_or_else(|| "That drive is not available".to_string())?;
    Ok(scan_drive(&scan, &disk))
}
