//! Real system icons as PNG data URLs, keyed by the requested path. Mirrors `electron/services/icons.ts`,
//! including the safety checks that keep Windows from contacting a remote host to draw a file's icon.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine;
use image::imageops::FilterType;
use image::DynamicImage;
use regex::Regex;
use serde_json::Value;

use crate::services::disk::list_disks;
use crate::services::walk::map_limit;
use crate::state::AppState;
use crate::util::{char_len, extension_lower, join, path_root, resolve_path};

const MAX_PATHS: usize = 200;
const MAX_CACHE: usize = 3000;
const SIZE: u32 = 64;
const CONCURRENCY: usize = 6;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// The shell reads these files' icon location from inside the file, and that location may be
/// `\\host\share`: just drawing the icon would make Windows contact the host and send the user's credentials.
fn is_indirect(ext: &str) -> bool {
    matches!(
        ext,
        "url"
            | "website"
            | "scf"
            | "library-ms"
            | "searchconnector-ms"
            | "appref-ms"
            | "application"
            | "theme"
            | "themepack"
            | "deskthemepack"
            | "desktop"
            | "ini"
            | "inf"
    )
}

fn is_image_ext(ext: &str) -> bool {
    ext == "ico" || ext == "png"
}

fn absolute_local(p: &str) -> Option<String> {
    static NAME_REF: OnceLock<Regex> = OnceLock::new();
    if cfg!(windows) {
        let e = crate::util::env_expand(p.trim());
        let b = e.as_bytes();
        if b.len() < 3
            || !b[0].is_ascii_alphabetic()
            || b[1] != b':'
            || (b[2] != b'\\' && b[2] != b'/')
        {
            return None;
        }
        // A second ':' would name an alternate data stream; `%NAME%` that did not expand is unusable too.
        if e[2..].contains(':') || e.contains('"') {
            return None;
        }
        if re(&NAME_REF, r"%[^%\\]+%").is_match(&e) {
            return None;
        }
        Some(resolve_path(&e))
    } else {
        let home = crate::util::home_string();
        let mut e = p.to_string();
        if e == "~" {
            e = home;
        } else if let Some(rest) = e.strip_prefix("~/") {
            e = if rest.is_empty() { home } else { join(&home, &[rest]) };
        }
        if !Path::new(&e).is_absolute() || e.starts_with("//") {
            return None;
        }
        Some(resolve_path(&e))
    }
}

/// Paths to try for one requested string, best first. Besides plain paths this understands Windows
/// DisplayIcon values (`"C:\X\x.exe",0`, `%SystemRoot%\x.exe,-101`) and commands (`"C:\X\x.exe" --tray`).
/// UNC, device and relative paths are never returned.
fn candidates(raw: &str) -> Vec<String> {
    static INDEX: OnceLock<Regex> = OnceLock::new();
    static WIN_QUOTED: OnceLock<Regex> = OnceLock::new();
    static WIN_CMD: OnceLock<Regex> = OnceLock::new();
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    if raw.is_empty() || char_len(raw) > 4096 || raw.contains('\0') {
        return Vec::new();
    }
    let p = raw.trim();
    let mut forms: Vec<String> = vec![p.to_string()];
    if cfg!(windows) {
        let no_index = re(&INDEX, r",\s*-?\d+$").replace(p, "");
        let no_index = no_index.trim().to_string();
        if let Some(caps) = re(&WIN_QUOTED, r#"^"([^"]+)"#).captures(&no_index) {
            forms.push(caps[1].to_string());
        } else {
            forms.push(no_index.clone());
            if let Some(caps) = re(&WIN_CMD, r"(?i)^(.+?\.(?:exe|com|lnk|ico|png))(?:\s|$)").captures(&no_index) {
                forms.push(caps[1].to_string());
            }
        }
    } else if let Some(caps) = re(&QUOTED, r#"^"([^"]+)"$"#).captures(p) {
        forms.push(caps[1].to_string());
    }
    let mut out: Vec<String> = Vec::new();
    for f in &forms {
        if let Some(abs) = absolute_local(f) {
            if !out.contains(&abs) {
                out.push(abs);
            }
        }
    }
    out
}

/// Mounts of the fixed local drives; mapped network drives, removable and optical drives are not among them.
fn local_mounts(state: &AppState) -> Vec<String> {
    list_disks(state).into_iter().map(|d| d.mount).collect()
}

/// The same path with every link on the way resolved, or `None` when it leaves the fixed local drives.
/// Each step is an lstat, which never follows a link, so a symlink to `\\host\share` is caught before
/// anything opens it.
fn local_path(abs: &str, mounts: &[String], hops: u32) -> Option<String> {
    if hops > 8 {
        return None;
    }
    if cfg!(windows) {
        static DRIVE: OnceLock<Regex> = OnceLock::new();
        let root = path_root(abs);
        if !mounts.iter().any(|m| m.to_lowercase() == root.to_lowercase()) {
            return None;
        }
        if abs.len() < root.len() {
            return None;
        }
        let rest = &abs[root.len()..];
        let parts: Vec<&str> = rest.split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        let mut cur = root;
        for (i, part) in parts.iter().enumerate() {
            cur = join(&cur, &[part]);
            let st = std::fs::symlink_metadata(&cur).ok()?;
            if !st.file_type().is_symlink() {
                if i == parts.len() - 1 && st.is_dir() {
                    return None; // desktop.ini can name a remote icon
                }
                continue;
            }
            let link = std::fs::read_link(&cur).ok()?;
            let mut target = dunce::simplified(&link).to_string_lossy().to_string();
            if !re(&DRIVE, r"^[a-zA-Z]:[\\/]").is_match(&target) {
                // A rooted path without a drive (`\foo`) or a UNC path (`\\host\share`) is refused.
                if Path::new(&target).has_root() {
                    return None;
                }
                let parent = Path::new(&cur).parent().map(|p| p.to_path_buf()).unwrap_or_default();
                let joined = parent.join(&target);
                target = resolve_path(&joined.to_string_lossy());
            }
            let mut next = PathBuf::from(&target);
            for rest in &parts[i + 1..] {
                next.push(rest);
            }
            return local_path(&resolve_path(&next.to_string_lossy()), mounts, hops + 1);
        }
        Some(abs.to_string())
    } else if cfg!(target_os = "macos") {
        static AUTOFS: OnceLock<Regex> = OnceLock::new();
        if re(&AUTOFS, r"^/(net|Network|home)(/|$)").is_match(abs) {
            return None;
        }
        if abs.starts_with("/Volumes/")
            && !mounts
                .iter()
                .any(|m| m != "/" && (abs == m.as_str() || abs.starts_with(&format!("{m}/"))))
        {
            return None;
        }
        Some(abs.to_string())
    } else {
        Some(abs.to_string())
    }
}

/// The file whose icon is safe to draw: local, not a folder, not a type that names its own icon location.
fn safe_icon_file(state: &AppState, f: &str) -> Option<String> {
    let mounts = local_mounts(state);
    #[allow(unused_mut)]
    let mut file = local_path(f, &mounts, 0)?;
    let ext = extension_lower(&file);
    if is_indirect(&ext) {
        return None;
    }
    if cfg!(windows) && ext == "lnk" {
        // A shortcut may carry its own (remote) icon location: draw its local target instead.
        #[cfg(windows)]
        {
            let (target_raw, _args) = crate::services::startup::win::resolve_shortcut(&file)?;
            let target = absolute_local(&target_raw)?;
            let target_ext = extension_lower(&target);
            if target_ext == "lnk" || is_indirect(&target_ext) {
                return None;
            }
            file = local_path(&target, &mounts, 0)?;
        }
    }
    Some(file)
}

fn png_data_url(img: DynamicImage) -> Option<String> {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let img = if w <= SIZE && h <= SIZE {
        img
    } else {
        let scale = SIZE as f64 / w.max(h) as f64;
        let nw = ((w as f64 * scale).round() as u32).max(1);
        let nh = ((h as f64 * scale).round() as u32).max(1);
        img.resize_exact(nw, nh, FilterType::Lanczos3)
    };
    let mut buf: Vec<u8> = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png).ok()?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    Some(format!("data:image/png;base64,{b64}"))
}

/// `None` = no icon.
fn load_icon(state: &AppState, files: &[String]) -> Option<String> {
    let mut file: Option<String> = None;
    for f in files {
        if let Some(found) = safe_icon_file(state, f) {
            file = Some(found);
            break;
        }
    }
    let file = file?;
    let ext = extension_lower(&file);
    if is_image_ext(&ext) {
        if let Ok(img) = image::open(&file) {
            if let Some(url) = png_data_url(img) {
                return Some(url);
            }
        }
    }
    system_icon(&file)
}

/// Shell icon as PNG data URL (Windows). Other platforms only draw real `.ico`/`.png` images.
fn system_icon(file: &str) -> Option<String> {
    #[cfg(windows)]
    {
        let (w, h, rgba) = win_icon::icon_rgba(file)?;
        let img = image::RgbaImage::from_raw(w, h, rgba)?;
        png_data_url(DynamicImage::ImageRgba8(img))
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        None
    }
}

#[cfg(windows)]
mod win_icon {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
        HGDIOBJ,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Shell large icon for a path as top-down RGBA pixels.
    pub fn icon_rgba(path: &str) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut info: SHFILEINFOW = std::mem::zeroed();
            let w = wide(path);
            let res = SHGetFileInfoW(
                w.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if res == 0 || info.hIcon.is_null() {
                return None;
            }
            let hicon: HICON = info.hIcon;
            let result = icon_pixels(hicon);
            DestroyIcon(hicon);
            result
        }
    }

    unsafe fn icon_pixels(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        let mut ii: ICONINFO = std::mem::zeroed();
        if GetIconInfo(hicon, &mut ii) == 0 {
            return None;
        }
        let cleanup = |ii: &ICONINFO| {
            if !ii.hbmColor.is_null() {
                DeleteObject(ii.hbmColor as HGDIOBJ);
            }
            if !ii.hbmMask.is_null() {
                DeleteObject(ii.hbmMask as HGDIOBJ);
            }
        };
        if ii.hbmColor.is_null() {
            cleanup(&ii);
            return None;
        }
        let mut bmp: BITMAP = std::mem::zeroed();
        if GetObjectW(
            ii.hbmColor as HGDIOBJ,
            std::mem::size_of::<BITMAP>() as i32,
            &mut bmp as *mut BITMAP as *mut _,
        ) == 0
        {
            cleanup(&ii);
            return None;
        }
        let w = bmp.bmWidth;
        let h = bmp.bmHeight.abs();
        if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
            cleanup(&ii);
            return None;
        }
        let hdc = GetDC(ptr::null_mut());
        if hdc.is_null() {
            cleanup(&ii);
            return None;
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down rows
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = 0; // BI_RGB
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            hdc,
            ii.hbmColor,
            0,
            h as u32,
            buf.as_mut_ptr() as *mut _,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(ptr::null_mut(), hdc);
        cleanup(&ii);
        if lines == 0 {
            return None;
        }
        // BGRA -> RGBA. Old icons may carry no alpha channel at all: treat them as opaque.
        let mut any_alpha = false;
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
            if px[3] != 0 {
                any_alpha = true;
            }
        }
        if !any_alpha {
            for px in buf.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        Some((w as u32, h as u32, buf))
    }
}

fn icon_for(state: &AppState, files: &[String]) -> Option<String> {
    let key = files.join("\n");
    {
        let cache = state.icons.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = cache.map.get(&key) {
            return v.clone();
        }
    }
    let value = load_icon(state, files);
    {
        let mut cache = state.icons.lock().unwrap_or_else(|e| e.into_inner());
        if !cache.map.contains_key(&key) {
            if cache.map.len() >= MAX_CACHE {
                if let Some(oldest) = cache.order.pop_front() {
                    cache.map.remove(&oldest);
                }
            }
            cache.order.push_back(key.clone());
        }
        cache.map.insert(key, value.clone());
    }
    value
}

/// Real system icons as PNG data URLs, keyed by the path exactly as requested. Unknown or invalid paths are left out.
pub fn get_file_icons(state: &AppState, paths: &Value) -> Result<HashMap<String, String>, String> {
    let invalid = || "Invalid request".to_string();
    let Some(items) = paths.as_array() else { return Err(invalid()) };
    if items.len() > MAX_PATHS {
        return Err(invalid());
    }
    let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for p in items {
        let Some(s) = p.as_str() else { continue };
        if !seen.insert(s) {
            continue;
        }
        let files = candidates(s);
        if !files.is_empty() {
            wanted.push((s.to_string(), files));
        }
    }
    let results = map_limit(&wanted, CONCURRENCY, |w, _| icon_for(state, &w.1));
    let mut out: HashMap<String, String> = HashMap::new();
    for (w, url) in wanted.iter().zip(results.into_iter()) {
        if let Some(u) = url {
            out.insert(w.0.clone(), u);
        }
    }
    Ok(out)
}
