//! Fixed local drives: system drive, all fixed volumes and their free space.

use regex::Regex;

use crate::models::DiskInfo;
use crate::state::AppState;
use crate::util::{
    base_name, env_nonempty, exists, home_root, home_string, is_mac, is_windows, join, locale_cmp, now_ms, path_root,
    realpath, run_quiet,
};

const INVENTORY_TTL: i64 = 30_000;

#[derive(Debug, Clone)]
struct Volume {
    mount: String,
    label: String,
    system: bool,
}

/* ---------- mounts ---------- */

/// "C:\\" for the drive Windows runs from (falls back to the home folder's drive).
#[cfg(windows)]
pub fn system_mount() -> String {
    if let Some(drive) = env_nonempty("SystemDrive") {
        let b = drive.as_bytes();
        if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return format!("{}:\\", (b[0] as char).to_ascii_uppercase());
        }
    }
    let root = path_root(&home_string());
    let rb = root.as_bytes();
    if rb.len() == 3 && rb[0].is_ascii_alphabetic() && rb[1] == b':' && rb[2] == b'\\' {
        return root.to_ascii_uppercase();
    }
    "C:\\".to_string()
}

#[cfg(not(windows))]
pub fn system_mount() -> String {
    "/".to_string()
}

/// Mounts compare case-insensitively on Windows ("d:\\" is "D:\\"), exactly elsewhere.
pub fn same_mount(a: &str, b: &str) -> bool {
    if is_windows() {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/* ---------- free space ---------- */

#[cfg(windows)]
fn sizes(stat_path: &str) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = stat_path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut free_to_caller: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_to_caller, &mut total, &mut total_free) };
    if ok == 0 || total == 0 {
        None
    } else {
        Some((total, free_to_caller))
    }
}

#[cfg(unix)]
fn sizes(stat_path: &str) -> Option<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(std::ffi::OsStr::new(stat_path).as_bytes()).ok()?;
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        let frsize = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        let total = (st.f_blocks as u64).saturating_mul(frsize);
        let free = (st.f_bavail as u64).saturating_mul(frsize);
        if total == 0 {
            None
        } else {
            Some((total, free))
        }
    }
}

/* ---------- Windows volumes ---------- */

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn volume_name(mount: &str) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let w = wide(mount);
    let mut buf = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            w.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return String::new();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

fn is_generic_volume_name(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "new volume" | "local disk" | "новый том" | "локальный диск" | "windows" | "os"
    )
}

fn windows_label(letter: char, volume_name: &str) -> String {
    let name = volume_name.trim();
    if name.is_empty() || is_generic_volume_name(name) {
        format!("Disk {letter}:")
    } else {
        format!("{name} ({letter}:)")
    }
}

#[cfg(windows)]
fn windows_volumes() -> Vec<Volume> {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_FIXED: u32 = 3;

    let sys = system_mount();
    let mut vols: Vec<Volume> = Vec::new();
    for code in b'A'..=b'Z' {
        let letter = code as char;
        let mount = format!("{letter}:\\");
        let w = wide(&mount);
        let dtype = unsafe { GetDriveTypeW(w.as_ptr()) };
        if dtype != DRIVE_FIXED {
            continue;
        }
        let label = windows_label(letter, &volume_name(&mount));
        vols.push(Volume { system: same_mount(&mount, &sys), mount, label });
    }

    // A SUBST drive is a folder in disguise: its real path is not the drive root.
    let mut real: Vec<Volume> = Vec::new();
    for v in vols {
        if let Ok(r) = realpath(&v.mount) {
            if !same_mount(&r, &v.mount) {
                continue;
            }
        }
        real.push(v);
    }
    if !real.iter().any(|v| v.system) {
        let letter = sys.chars().next().unwrap_or('C').to_ascii_uppercase();
        real.push(Volume { mount: sys, label: format!("Disk {letter}:"), system: true });
    }
    real
}

/* ---------- macOS volumes ---------- */

fn mac_volumes() -> Vec<Volume> {
    let mut vols = vec![Volume { mount: "/".to_string(), label: "Macintosh HD".to_string(), system: true }];
    let Some(mounts) = run_quiet("/sbin/mount", &[], 5000) else {
        return vols;
    };

    let skip_fs =
        Regex::new(r"(?i)^(smbfs|nfs|afpfs|webdav|cifs|ftp|autofs|devfs|fdesc|nullfs|osxfuse|macfuse|lifs)$").unwrap();
    let hd_line = Regex::new(r"\t(/Volumes/[^\t]+)\s*$").unwrap();
    let mount_line = Regex::new(r"^(.+?) on (/Volumes/[^/]+) \(([^)]*)\)$").unwrap();
    let time_machine = Regex::new(r"(?i)time machine|backups? of |com\.apple\.timemachine").unwrap();

    let mut images = std::collections::HashSet::new();
    if let Some(hd) = run_quiet("/usr/bin/hdiutil", &["info"], 5000) {
        for line in hd.split('\n') {
            if let Some(m) = hd_line.captures(line) {
                images.insert(m[1].to_string());
            }
        }
    }

    for line in mounts.split('\n') {
        let Some(m) = mount_line.captures(line.trim()) else { continue };
        let device = m[1].to_string();
        let mount = m[2].to_string();
        let opt_text = m[3].to_string();
        let opts: Vec<String> = opt_text.split(',').map(|o| o.trim().to_lowercase()).collect();
        let fs_type = opts.first().cloned().unwrap_or_default();
        let name = base_name(&mount);
        if !device.starts_with("/dev/") || skip_fs.is_match(&fs_type) {
            continue;
        }
        if !opts.iter().any(|o| o == "local")
            || opts.iter().any(|o| o == "read-only" || o == "nobrowse" || o == "quarantine")
        {
            continue;
        }
        if images.contains(&mount) || name.starts_with('.') || time_machine.is_match(&name) {
            continue;
        }
        match std::fs::symlink_metadata(&mount) {
            Ok(st) if !st.file_type().is_symlink() && st.is_dir() => {}
            _ => continue,
        }
        if exists(&join(&mount, &["Backups.backupdb"])) {
            continue;
        }
        vols.push(Volume { mount, label: name, system: false });
    }
    vols
}

/* ---------- public API ---------- */

fn measure(v: &Volume) -> Option<DiskInfo> {
    let stat_path = if is_mac() && v.system { home_string() } else { v.mount.clone() };
    let (total, free) = sizes(&stat_path)?;
    if total == 0 {
        return None;
    }
    Some(DiskInfo {
        mount: v.mount.clone(),
        label: v.label.clone(),
        total,
        free,
        used: total.saturating_sub(free),
        system: v.system,
    })
}

fn probe_disks() -> Vec<DiskInfo> {
    let vols: Vec<Volume> = if is_windows() {
        #[cfg(windows)]
        {
            windows_volumes()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    } else if is_mac() {
        mac_volumes()
    } else {
        vec![Volume { mount: "/".to_string(), label: "/".to_string(), system: true }]
    };

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for v in &vols {
        let key = if is_windows() { v.mount.to_lowercase() } else { v.mount.clone() };
        if !seen.insert(key) {
            continue;
        }
        if let Some(d) = measure(v) {
            out.push(d);
        }
    }
    out.sort_by(|a, b| b.system.cmp(&a.system).then_with(|| locale_cmp(&a.mount, &b.mount)));
    out
}

/// Every fixed local drive (C:, D: ... or Macintosh HD plus local volumes), system drive first.
pub fn list_disks(state: &AppState) -> Vec<DiskInfo> {
    let mut cache = state.disks.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, vols)) = cache.as_ref() {
        if now_ms() - *at < INVENTORY_TTL {
            return vols.clone();
        }
    }
    let vols = probe_disks();
    *cache = Some((now_ms(), vols.clone()));
    vols
}

/// Mounts of fixed drives other than the system one (and other than the one home lives on).
pub fn data_drive_mounts(state: &AppState) -> Vec<String> {
    let home_root = home_root();
    list_disks(state)
        .into_iter()
        .filter(|d| !d.system && !(is_windows() && same_mount(&d.mount, &home_root)) && d.mount != "/")
        .map(|d| d.mount)
        .collect()
}

/// The system drive.
pub fn get_disk(state: &AppState) -> Result<DiskInfo, String> {
    let mount = system_mount();
    let (total, free) = sizes(&mount).ok_or_else(|| "Could not read disk information.".to_string())?;
    let label = if is_windows() {
        list_disks(state)
            .into_iter()
            .find(|d| same_mount(&d.mount, &mount) && d.system)
            .map(|d| d.label)
            .unwrap_or_else(|| {
                let letter = mount.chars().next().unwrap_or('C').to_ascii_uppercase();
                format!("Disk {letter}:")
            })
    } else if is_mac() {
        "Macintosh HD".to_string()
    } else {
        mount.clone()
    };
    Ok(DiskInfo { mount, label, total, free, used: total.saturating_sub(free), system: true })
}

/* ---------- command helpers ---------- */

pub fn disk_command(state: &AppState) -> Result<DiskInfo, String> {
    get_disk(state)
}

pub fn disks_command(state: &AppState) -> Vec<DiskInfo> {
    list_disks(state)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn fixed_drives_include_the_system_drive() {
        let vols = windows_volumes();
        let sys = system_mount();
        let flagged: Vec<&Volume> = vols.iter().filter(|v| v.system).collect();
        assert!(!flagged.is_empty(), "no system volume in {vols:?} (sys={sys:?})");
        assert!(flagged.iter().all(|v| same_mount(&v.mount, &sys)), "flagged={flagged:?} sys={sys:?}");
        assert_eq!(vols.iter().filter(|v| same_mount(&v.mount, &sys)).count(), 1, "duplicate system volume in {vols:?}");
    }

    #[test]
    fn disk_commands_read_system_drive() {
        let state = AppState::new();
        let sys = system_mount();
        eprintln!("sys={sys:?} env={:?} home_root={:?}", env_nonempty("SystemDrive"), home_root());
        let d = disk_command(&state).unwrap_or_else(|e| panic!("disk_command failed: {e} (sys={sys:?})"));
        assert!(d.system && same_mount(&d.mount, &sys));
        let list = disks_command(&state);
        eprintln!("disks={list:?}");
        assert!(list.iter().any(|x| x.system && same_mount(&x.mount, &sys)));
    }
}

