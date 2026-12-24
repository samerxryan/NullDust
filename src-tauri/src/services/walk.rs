//! Folder walker. Never follows symlinks, junctions or other reparse points, with a worker pool,
//! entry budget and throttled ticks. Mirrors `electron/services/walk.ts`.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use crate::util::{atime_ms, base_name, birthtime_ms, join, mtime_ms, same_path};

#[derive(Debug, Clone)]
pub struct WalkFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub mtime_ms: i64,
    pub atime_ms: i64,
    pub birthtime_ms: i64,
    /// 1 for direct children of the walk root.
    pub depth: usize,
}

#[derive(Debug, Clone, Default)]
pub struct WalkStats {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub truncated: bool,
    pub aborted: bool,
}

pub struct WalkOptions<'a> {
    pub concurrency: usize,
    pub max_entries: Option<u64>,
    pub signal: Option<&'a AtomicBool>,
    pub on_file: Option<&'a (dyn Fn(&WalkFile) + Sync)>,
    pub on_dir: Option<&'a (dyn Fn(&str, usize) + Sync)>,
    /// Return true to leave a folder (and everything below it) out.
    pub skip_dir: Option<&'a (dyn Fn(&str, &str, usize) -> bool + Sync)>,
    pub on_tick: Option<&'a (dyn Fn(u64, &str) + Sync)>,
}

impl Default for WalkOptions<'_> {
    fn default() -> Self {
        Self {
            concurrency: 16,
            max_entries: None,
            signal: None,
            on_file: None,
            on_dir: None,
            skip_dir: None,
            on_tick: None,
        }
    }
}

const TICK_EVERY: u64 = 2000;

#[derive(Clone, Copy)]
enum Op {
    Dir,
    Stat,
}

struct Item {
    path: String,
    depth: usize,
    op: Op,
}

struct State {
    stack: Vec<Item>,
    active: usize,
    entries: u64,
    stats: WalkStats,
    next_tick: u64,
}

struct Ctx<'a> {
    opts: &'a WalkOptions<'a>,
    state: Mutex<State>,
    cv: Condvar,
}

impl Ctx<'_> {
    fn stopped(&self, st: &mut State) -> bool {
        if let Some(sig) = self.opts.signal {
            if sig.load(Ordering::Relaxed) {
                st.stats.aborted = true;
            }
        }
        st.stats.aborted || st.stats.truncated
    }

    fn count(&self, st: &mut State, p: &str) {
        st.entries += 1;
        let max = self.opts.max_entries.unwrap_or(u64::MAX);
        if st.entries >= max {
            st.stats.truncated = true;
        }
        if let Some(on_tick) = self.opts.on_tick {
            if st.entries >= st.next_tick {
                st.next_tick = st.entries + TICK_EVERY;
                on_tick(st.entries, p);
            }
        }
    }

    fn enter_dir(&self, st: &mut State, p: &str, name: &str, depth: usize) {
        if let Some(skip) = self.opts.skip_dir {
            if skip(p, name, depth) {
                return;
            }
        }
        st.stats.dirs += 1;
        self.count(st, p);
        if let Some(on_dir) = self.opts.on_dir {
            on_dir(p, depth);
        }
        st.stack.push(Item { path: p.to_string(), depth, op: Op::Dir });
    }

    fn add_file(&self, st: &mut State, p: &str, name: &str, depth: usize, m: &fs::Metadata) {
        let size = m.len();
        st.stats.files += 1;
        st.stats.bytes = st.stats.bytes.saturating_add(size);
        self.count(st, p);
        if let Some(on_file) = self.opts.on_file {
            on_file(&WalkFile {
                path: p.to_string(),
                name: name.to_string(),
                size,
                mtime_ms: mtime_ms(m),
                atime_ms: atime_ms(m),
                birthtime_ms: birthtime_ms(m),
                depth,
            });
        }
    }

    fn read_dir(&self, item: &Item) {
        let Ok(rd) = fs::read_dir(&item.path) else { return };
        let depth = item.depth + 1;
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().to_string();
            let p = join(&item.path, &[&name]);
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if self.stopped(&mut st) {
                return;
            }
            if ft.is_dir() && !ft.is_symlink() {
                self.enter_dir(&mut st, &p, &name, depth);
            } else {
                // Files, links and reparse points get an lstat to tell real links apart.
                st.stack.push(Item { path: p, depth, op: Op::Stat });
            }
        }
    }

    fn stat_entry(&self, item: &Item) {
        let Ok(m) = fs::symlink_metadata(&item.path) else { return };
        if m.file_type().is_symlink() {
            return;
        }
        let name = base_name(&item.path);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if m.is_dir() {
            self.enter_dir(&mut st, &item.path, &name, item.depth);
        } else if m.is_file() {
            self.add_file(&mut st, &item.path, &name, item.depth, &m);
        }
    }

    fn work(&self) {
        loop {
            let item = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let is_stopped = self.stopped(&mut st);
                    if is_stopped {
                        if st.active == 0 {
                            self.cv.notify_all();
                        }
                        return;
                    }
                    if let Some(item) = st.stack.pop() {
                        st.active += 1;
                        break item;
                    }
                    if st.active == 0 {
                        self.cv.notify_all();
                        return;
                    }
                    st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            match item.op {
                Op::Dir => self.read_dir(&item),
                Op::Stat => self.stat_entry(&item),
            }
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active -= 1;
            self.cv.notify_all();
        }
    }
}

/// Walks a folder tree without following links. The root itself is not reported to `on_dir`.
pub fn walk(root: &str, opts: WalkOptions<'_>) -> WalkStats {
    let mut stack = Vec::new();
    if let Ok(m) = fs::symlink_metadata(root) {
        if m.is_dir() && !m.file_type().is_symlink() {
            stack.push(Item { path: root.to_string(), depth: 0, op: Op::Dir });
        }
    }
    if stack.is_empty() {
        return WalkStats::default();
    }
    let ctx = Ctx {
        opts: &opts,
        state: Mutex::new(State { stack, active: 0, entries: 0, stats: WalkStats::default(), next_tick: TICK_EVERY }),
        cv: Condvar::new(),
    };
    let workers = opts.concurrency.max(1);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| ctx.work());
        }
    });
    ctx.state.into_inner().unwrap_or_else(|e| e.into_inner()).stats
}

/// Total bytes of a file or folder, links not followed.
pub fn dir_size(p: &str, max_entries: Option<u64>, signal: Option<&AtomicBool>) -> u64 {
    let Ok(m) = fs::symlink_metadata(p) else { return 0 };
    if m.file_type().is_symlink() {
        return 0;
    }
    if m.is_file() {
        return m.len();
    }
    walk(p, WalkOptions { max_entries, signal, ..Default::default() }).bytes
}

/// Runs `f` over items with at most `limit` in flight. Results keep input order.
pub fn map_limit<T: Sync, R: Send>(items: &[T], limit: usize, f: impl Fn(&T, usize) -> R + Sync) -> Vec<R> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let workers = limit.max(1).min(n);
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<R>>> = Mutex::new((0..n).map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= n {
                    break;
                }
                let r = f(&items[i], i);
                out.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            });
        }
    });
    out.into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .map(|o| o.expect("map_limit slot"))
        .collect()
}

#[allow(dead_code)]
fn _path_helper(p: &str) -> bool {
    Path::new(p).exists() || same_path(p, p)
}
