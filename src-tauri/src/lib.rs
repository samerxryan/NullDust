//! NullDust — Rust/Tauri backend. Mirrors the Electron main process (`electron/main.ts`):
//! creates the main window with per-OS chrome, exposes one command per app API method
//! and streams scan progress on the `nulldust:progress` event.

mod models;
mod services;
mod state;
mod util;

use std::collections::HashMap;

use serde_json::Value;
use tauri::webview::PageLoadEvent;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::models::{
    AiAdvice, CleanResult, DiskInfo, DuplicateGroup, FeedbackResult, InstalledApp, JunkCategory, LargeFile,
    ProtectionStatus, ScanProgress, Settings, SpaceNode, StartupItem, SystemInfo, Theme, TipCheckout, TipsProfile,
    UninstallResult,
};
use crate::state::AppState;
use crate::util::system_info;

const PROGRESS_CHANNEL: &str = "nulldust:progress";

/* ---------- window chrome ---------- */

/// Paper colour behind the page per resolved theme (`electron/main.ts` CHROME).
fn chrome_bg(theme: tauri::Theme) -> tauri::window::Color {
    match theme {
        tauri::Theme::Dark => tauri::window::Color(0x16, 0x16, 0x18, 0xff),
        _ => tauri::window::Color(0xf2, 0xf3, 0xf6, 0xff),
    }
}

/// Follow the saved appearance: explicit light/dark, or hand the choice back to the OS.
fn apply_window_theme(win: &WebviewWindow, theme: Theme) {
    match theme {
        Theme::Light => {
            let _ = win.set_theme(Some(tauri::Theme::Light));
            let _ = win.set_background_color(Some(chrome_bg(tauri::Theme::Light)));
        }
        Theme::Dark => {
            let _ = win.set_theme(Some(tauri::Theme::Dark));
            let _ = win.set_background_color(Some(chrome_bg(tauri::Theme::Dark)));
        }
        Theme::System => {
            let _ = win.set_theme(None);
            let resolved = win.theme().unwrap_or(tauri::Theme::Light);
            let _ = win.set_background_color(Some(chrome_bg(resolved)));
        }
    }
}

fn create_main_window(app: &tauri::App, saved: Theme) -> tauri::Result<WebviewWindow> {
    let native_theme = match saved {
        Theme::Light => Some(tauri::Theme::Light),
        Theme::Dark => Some(tauri::Theme::Dark),
        Theme::System => None,
    };
    let bg = native_theme.map(chrome_bg).unwrap_or(tauri::window::Color(0xf2, 0xf3, 0xf6, 0xff));
    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("NullDust")
        .inner_size(1320.0, 840.0)
        .min_inner_size(1120.0, 740.0)
        .resizable(true)
        .visible(false)
        .theme(native_theme)
        .background_color(bg)
        .on_page_load(|window, payload| {
            if payload.event() == PageLoadEvent::Finished {
                let _ = window.show();
                let _ = window.set_focus();
            }
        });
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .decorations(true)
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(20.0, 16.0));
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Frameless window; the React title bar draws the caption buttons.
        builder = builder.decorations(false);
    }
    let win = builder.build()?;
    // Resolve 'system' now that the window exists (it is still hidden, so nothing flashes).
    let resolved = if saved == Theme::System {
        win.theme().unwrap_or(tauri::Theme::Light)
    } else {
        native_theme.unwrap_or(tauri::Theme::Light)
    };
    let _ = win.set_background_color(Some(chrome_bg(resolved)));
    Ok(win)
}

/* ---------- helpers ---------- */

fn join_err(err: tauri::Error) -> String {
    err.to_string()
}

fn is_safe_external(url: &str) -> bool {
    url::Url::parse(url).map(|u| u.scheme() == "https").unwrap_or(false)
}

/// Local absolute paths only. A UNC path (`\\host\share`) would make Explorer contact that host.
fn revealable_path(p: &Value) -> Result<String, String> {
    let denied = || "That item cannot be shown".to_string();
    let Some(s) = p.as_str() else { return Err(denied()) };
    if s.is_empty() || util::char_len(s) > 4096 || s.contains('\0') {
        return Err(denied());
    }
    let mut abs = s.to_string();
    if abs == "~" || abs.starts_with("~/") || abs.starts_with("~\\") {
        abs = util::resolve_path(&format!("{}{}", util::home_string(), &abs[1..]));
    }
    if abs.starts_with("\\\\") || abs.starts_with("//") || abs.starts_with("\\/") || abs.starts_with("/\\") {
        return Err(denied());
    }
    if !std::path::Path::new(&abs).is_absolute() {
        return Err(denied());
    }
    if cfg!(windows) {
        let b = abs.as_bytes();
        if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b[2] != b'\\' && b[2] != b'/') {
            return Err(denied());
        }
    }
    Ok(util::resolve_path(&abs))
}

#[cfg(windows)]
fn reveal_native(path: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let init = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let pidl = ILCreateFromPathW(wide.as_ptr());
        let mut ok = false;
        if !pidl.is_null() {
            let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
            ok = hr >= 0;
            ILFree(pidl);
        }
        if init >= 0 {
            CoUninitialize();
        }
        if !ok {
            // Fallback: Explorer's /select switch.
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{path}\""))
                .spawn();
        }
    }
}

#[cfg(target_os = "macos")]
fn reveal_native(path: &str) {
    let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
}

#[cfg(all(unix, not(target_os = "macos")))]
fn reveal_native(path: &str) {
    let parent = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
}

fn progress_emitter(app: tauri::AppHandle) -> impl Fn(ScanProgress) + Sync + Send {
    move |p: ScanProgress| {
        let _ = app.emit(PROGRESS_CHANNEL, p);
    }
}

/* ---------- commands ---------- */

#[tauri::command]
fn system() -> SystemInfo {
    system_info()
}

#[tauri::command]
async fn disk(state: tauri::State<'_, AppState>) -> Result<DiskInfo, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::disk::disk_command(&state))
        .await
        .map_err(join_err)?
}

#[tauri::command]
async fn disks(state: tauri::State<'_, AppState>) -> Result<Vec<DiskInfo>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::disk::disks_command(&state))
        .await
        .map_err(join_err)
}

#[tauri::command]
async fn file_icons(
    state: tauri::State<'_, AppState>,
    paths: Value,
) -> Result<HashMap<String, String>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::icons::get_file_icons(&state, &paths))
        .await
        .map_err(join_err)?
}

#[tauri::command]
async fn scan_junk(app: tauri::AppHandle) -> Vec<JunkCategory> {
    tauri::async_runtime::spawn_blocking(move || {
        let progress = progress_emitter(app);
        services::junk::scan_junk(&progress)
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn clean_junk(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    ids: Value,
) -> Result<CleanResult, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = progress_emitter(app);
        services::junk::clean_junk(&state, &ids, &progress)
    })
    .await
    .map_err(join_err)
}

#[tauri::command]
async fn scan_spaces(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    root: Option<String>,
) -> Result<SpaceNode, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = progress_emitter(app);
        services::spaces::scan_spaces(&state, &progress, root)
    })
    .await
    .map_err(join_err)?
}

#[tauri::command]
async fn scan_large_files(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
    min_bytes: Value,
) -> Result<Vec<LargeFile>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = progress_emitter(app);
        services::large_files::scan_large_files(&state, &min_bytes, &progress)
    })
    .await
    .map_err(join_err)
}

#[tauri::command]
async fn scan_duplicates(app: tauri::AppHandle) -> Vec<DuplicateGroup> {
    tauri::async_runtime::spawn_blocking(move || {
        let progress = progress_emitter(app);
        services::duplicates::scan_duplicates(&progress)
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
async fn trash_paths(state: tauri::State<'_, AppState>, paths: Value) -> Result<CleanResult, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::trash::trash_paths(&state, &paths))
        .await
        .map_err(join_err)
}

#[tauri::command]
async fn reveal_path(path: Value) -> Result<(), String> {
    let target = revealable_path(&path)?;
    tauri::async_runtime::spawn_blocking(move || reveal_native(&target))
        .await
        .map_err(join_err)?;
    Ok(())
}

#[tauri::command]
async fn startup_items(state: tauri::State<'_, AppState>) -> Result<Vec<StartupItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::startup::list_startup(&state))
        .await
        .map_err(join_err)
}

#[tauri::command]
async fn set_startup_item(
    state: tauri::State<'_, AppState>,
    id: Value,
    enabled: Value,
) -> Result<Vec<StartupItem>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::startup::set_startup(&state, &id, &enabled))
        .await
        .map_err(join_err)?
}

#[tauri::command]
async fn installed_apps(state: tauri::State<'_, AppState>) -> Result<Vec<InstalledApp>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::apps::list_apps(&state))
        .await
        .map_err(join_err)
}

#[tauri::command]
async fn uninstall_app(state: tauri::State<'_, AppState>, id: Value) -> Result<UninstallResult, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || services::apps::uninstall_app(&state, &id))
        .await
        .map_err(join_err)
}

#[tauri::command]
async fn protection() -> ProtectionStatus {
    tauri::async_runtime::spawn_blocking(services::protection::get_protection)
        .await
        .unwrap_or_else(|_| ProtectionStatus {
            provider: "Unknown".to_string(),
            enabled: false,
            realtime: None,
            firewall: None,
            definitions_updated: None,
            last_scan: None,
            score: 0,
            notes: vec!["Protection status is not available on this system".to_string()],
        })
}

#[tauri::command]
fn get_settings(state: tauri::State<'_, AppState>) -> Settings {
    services::settings::get_settings(state.inner())
}

#[tauri::command]
fn set_settings(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    patch: Value,
) -> Result<Settings, String> {
    let next = services::settings::set_settings(state.inner(), patch)?;
    if let Some(win) = app.get_webview_window("main") {
        apply_window_theme(&win, next.theme);
    }
    Ok(next)
}

#[tauri::command]
fn set_api_key(
    state: tauri::State<'_, AppState>,
    provider: Value,
    key: Value,
) -> Result<Settings, String> {
    let provider = provider.as_str().unwrap_or("");
    let key_ref = if key.is_null() { None } else { Some(&key) };
    services::settings::set_api_key(state.inner(), provider, key_ref)
}

#[tauri::command]
async fn ask_ai(state: tauri::State<'_, AppState>, question: Value, context: Value) -> Result<AiAdvice, String> {
    let state = state.inner().clone();
    services::ai::ask_ai(&state, &question, &context).await
}

#[tauri::command]
async fn tips_profile(state: tauri::State<'_, AppState>) -> Result<TipsProfile, String> {
    let state = state.inner().clone();
    services::tips::get_tips_profile(&state).await
}

#[tauri::command]
async fn start_tip(state: tauri::State<'_, AppState>, req: Value) -> Result<TipCheckout, String> {
    let state = state.inner().clone();
    let checkout = services::tips::create_tip_checkout(&state, &req).await?;
    if is_safe_external(&checkout.url) {
        let url = checkout.url.clone();
        tauri::async_runtime::spawn_blocking(move || open::that(&url))
            .await
            .map_err(join_err)?
            .map_err(|_| "Could not open your browser.".to_string())?;
    }
    Ok(checkout)
}

#[tauri::command]
async fn send_feedback(state: tauri::State<'_, AppState>, payload: Value) -> Result<FeedbackResult, String> {
    let state = state.inner().clone();
    let sys = system_info();
    services::feedback::send_feedback(&state, &payload, &sys).await
}

#[tauri::command]
async fn open_external(url: Value) -> Result<(), String> {
    let Some(url) = url.as_str() else { return Ok(()) };
    if !is_safe_external(url) {
        return Ok(());
    }
    let owned = url.to_string();
    tauri::async_runtime::spawn_blocking(move || open::that(&owned))
        .await
        .map_err(join_err)?
        .map(|_| ())
        .map_err(|_| "Could not open your browser.".to_string())
}

/* ---------- app entry ---------- */

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let state = AppState::new();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .manage(state)
        .on_window_event(|window, event| {
            if let WindowEvent::ThemeChanged(native) = event {
                if window.label() != "main" {
                    return;
                }
                let state = window.state::<AppState>();
                if services::settings::saved_theme(&state) == Theme::System {
                    let _ = window.set_background_color(Some(chrome_bg(*native)));
                }
            }
        })
        .setup(|app| {
            let state = app.state::<AppState>();
            let saved = services::settings::saved_theme(&state);
            create_main_window(app, saved)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            system,
            disk,
            disks,
            file_icons,
            scan_junk,
            clean_junk,
            scan_spaces,
            scan_large_files,
            scan_duplicates,
            trash_paths,
            reveal_path,
            startup_items,
            set_startup_item,
            installed_apps,
            uninstall_app,
            protection,
            get_settings,
            set_settings,
            set_api_key,
            ask_ai,
            tips_profile,
            start_tip,
            send_feedback,
            open_external
        ])
        .run(tauri::generate_context!())
        .expect("error while running NullDust");
}
