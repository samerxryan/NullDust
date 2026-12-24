//! Settings and API-key storage. Files live in the Electron-compatible userData folder.
//! Secrets: Windows DPAPI (Electron-compatible "v10" prefix), macOS Keychain via `security`, Linux via `secret-tool`.

use std::fs;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value};

use crate::models::{AiProvider, Background, Settings, StoredSettings, Theme};
use crate::state::AppState;
use crate::util::{char_len, env_nonempty};
#[cfg(unix)]
use crate::util::{run_command, run_command_with_stdin};

const MIN_LARGE_MB: f64 = 10.0;
const MAX_LARGE_MB: f64 = 100_000.0;
const KEYCHAIN_MARKER: &str = "keychain:";

fn settings_file(state: &AppState) -> PathBuf {
    state.data_dir.join("settings.json")
}

fn keys_file(state: &AppState) -> PathBuf {
    state.data_dir.join("keys.json")
}

fn read_json(file: &PathBuf) -> Option<Value> {
    let text = fs::read_to_string(file).ok()?;
    serde_json::from_str(&text).ok()
}

/// Write to a temp file and rename, so a crash never leaves a half-written file behind.
fn write_json(file: &PathBuf, value: &Value) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Could not save settings: {e}"))?;
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", file.to_string_lossy(), std::process::id()));
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("Could not save settings: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, file).map_err(|e| format!("Could not save settings: {e}"))
}

/* ---------- validation ---------- */

#[derive(Default, Clone)]
struct Patch {
    ai_provider: Option<AiProvider>,
    background: Option<Background>,
    theme: Option<Theme>,
    large_file_min_mb: Option<u32>,
    confirm_before_clean: Option<bool>,
}

fn validate_field(patch: &mut Patch, key: &str, value: &Value) -> Result<(), String> {
    match key {
        "aiProvider" => match value.as_str().and_then(AiProvider::parse) {
            Some(v) => patch.ai_provider = Some(v),
            None => return Err("Unknown assistant provider.".to_string()),
        },
        "background" => match value.as_str().and_then(Background::parse) {
            Some(v) => patch.background = Some(v),
            None => return Err("Unknown background style.".to_string()),
        },
        "theme" => match value.as_str().and_then(Theme::parse) {
            Some(v) => patch.theme = Some(v),
            None => return Err("Unknown appearance.".to_string()),
        },
        "largeFileMinMb" => {
            let n = value.as_f64();
            match n {
                Some(n) if n.is_finite() && n >= MIN_LARGE_MB && n <= MAX_LARGE_MB => {
                    patch.large_file_min_mb = Some((n + 0.5).floor() as u32);
                }
                _ => {
                    return Err("Large file size must be between 10 MB and 100000 MB.".to_string());
                }
            }
        }
        "confirmBeforeClean" => match value.as_bool() {
            Some(v) => patch.confirm_before_clean = Some(v),
            None => return Err("Confirm before clean must be on or off.".to_string()),
        },
        // hasClaudeKey / hasOpenAiKey and anything else are not writable here.
        _ => {}
    }
    Ok(())
}

fn validate_patch(patch: &Value) -> Result<Patch, String> {
    let obj = patch.as_object().ok_or_else(|| "Settings update must be an object.".to_string())?;
    let mut out = Patch::default();
    for (key, value) in obj {
        validate_field(&mut out, key, value)?;
    }
    Ok(out)
}

fn apply_patch(settings: &mut StoredSettings, patch: &Patch) {
    if let Some(v) = patch.ai_provider {
        settings.ai_provider = v;
    }
    if let Some(v) = patch.background {
        settings.background = v;
    }
    if let Some(v) = patch.theme {
        settings.theme = v;
    }
    if let Some(v) = patch.large_file_min_mb {
        settings.large_file_min_mb = v;
    }
    if let Some(v) = patch.confirm_before_clean {
        settings.confirm_before_clean = v;
    }
}

/// Lenient version for data read from disk: bad fields fall back to defaults instead of throwing.
fn sanitize_stored(raw: Option<Value>) -> StoredSettings {
    let mut result = StoredSettings::default();
    if let Some(Value::Object(map)) = raw {
        for (key, value) in map {
            let mut patch = Patch::default();
            if validate_field(&mut patch, &key, &value).is_ok() {
                apply_patch(&mut result, &patch);
            }
        }
    }
    result
}

fn stored_to_value(s: &StoredSettings) -> Value {
    serde_json::json!({
        "aiProvider": s.ai_provider.as_str(),
        "background": s.background.as_str(),
        "theme": s.theme.as_str(),
        "largeFileMinMb": s.large_file_min_mb,
        "confirmBeforeClean": s.confirm_before_clean,
    })
}

impl Background {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mist => "mist",
            Self::Grid => "grid",
            Self::Dots => "dots",
            Self::Grain => "grain",
        }
    }
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

/* ---------- settings cache ---------- */

fn load_settings(state: &AppState) -> StoredSettings {
    let mut guard = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = Some(sanitize_stored(read_json(&settings_file(state))));
    }
    guard.clone().unwrap_or_default()
}

fn load_keys(state: &AppState) -> std::collections::HashMap<String, String> {
    let mut guard = state.keys.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let mut keys = std::collections::HashMap::new();
        if let Some(Value::Object(map)) = read_json(&keys_file(state)) {
            for provider in ["claude", "chatgpt"] {
                if let Some(Value::String(v)) = map.get(provider) {
                    if !v.is_empty() {
                        keys.insert(provider.to_string(), v.clone());
                    }
                }
            }
        }
        *guard = Some(keys);
    }
    guard.clone().unwrap_or_default()
}

fn to_public(state: &AppState) -> Settings {
    let s = load_settings(state);
    let keys = load_keys(state);
    Settings::from_stored(s, keys.contains_key("claude"), keys.contains_key("chatgpt"))
}

pub fn get_settings(state: &AppState) -> Settings {
    to_public(state)
}

pub fn saved_theme(state: &AppState) -> Theme {
    load_settings(state).theme
}

pub fn set_settings(state: &AppState, patch: Value) -> Result<Settings, String> {
    let valid = validate_patch(&patch)?;
    let _write = state.write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = load_settings(state);
    apply_patch(&mut next, &valid);
    write_json(&settings_file(state), &stored_to_value(&next))?;
    *state.settings.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
    Ok(to_public(state))
}

/* ---------- secret storage ---------- */

#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    fn protect_raw(plain: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: plain.len() as u32,
                pbData: plain.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
            let ok = CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            );
            if ok == 0 || output.pbData.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData as *mut _);
            Some(bytes)
        }
    }

    fn unprotect_raw(data: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: data.len() as u32,
                pbData: data.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
            let ok = CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            );
            if ok == 0 || output.pbData.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData as *mut _);
            Some(bytes)
        }
    }

    /// Electron's safeStorage on Windows prefixes the DPAPI blob with "v10".
    pub fn encrypt(plain: &[u8]) -> Option<Vec<u8>> {
        let mut out = b"v10".to_vec();
        out.extend(protect_raw(plain)?);
        Some(out)
    }

    pub fn decrypt(stored: &[u8]) -> Option<Vec<u8>> {
        let body = stored.strip_prefix(b"v10").unwrap_or(stored);
        unprotect_raw(body)
    }
}

fn encryption_ready() -> bool {
    if cfg!(windows) || cfg!(target_os = "macos") {
        return true;
    }
    command_exists("secret-tool")
}

fn command_exists(name: &str) -> bool {
    let Some(paths) = env_nonempty("PATH") else { return false };
    let sep = if cfg!(windows) { ';' } else { ':' };
    paths.split(sep).any(|dir| {
        if dir.is_empty() {
            return false;
        }
        let candidate = std::path::Path::new(dir).join(name);
        candidate.is_file()
    })
}

#[cfg_attr(windows, allow(dead_code))]
fn keychain_store(provider: &str, key: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = vec![
            "add-generic-password".into(),
            "-U".into(),
            "-a".into(),
            provider.into(),
            "-s".into(),
            "NullDust Safe Storage".into(),
            "-w".into(),
            key.into(),
        ];
        run_command("/usr/bin/security", &args, Duration::from_secs(15)).ok
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let args: Vec<String> = vec![
            "store".into(),
            "--label=NullDust API key".into(),
            "service".into(),
            "nulldust".into(),
            "provider".into(),
            provider.into(),
        ];
        run_command_with_stdin("secret-tool", &args, Some(key.as_bytes().to_vec()), Duration::from_secs(15)).ok
    }
    #[cfg(not(unix))]
    {
        let _ = (provider, key);
        false
    }
}

fn keychain_load(provider: &str) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = vec![
            "find-generic-password".into(),
            "-a".into(),
            provider.into(),
            "-s".into(),
            "NullDust Safe Storage".into(),
            "-w".into(),
        ];
        let res = run_command("/usr/bin/security", &args, Duration::from_secs(15));
        if !res.ok {
            return None;
        }
        let v = res.stdout.trim_end_matches(['\r', '\n']).to_string();
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let args: Vec<String> =
            vec!["lookup".into(), "service".into(), "nulldust".into(), "provider".into(), provider.into()];
        let res = run_command("secret-tool", &args, Duration::from_secs(15));
        if !res.ok {
            return None;
        }
        let v = res.stdout.trim_end_matches(['\r', '\n']).to_string();
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = provider;
        None
    }
}

fn keychain_delete(provider: &str) {
    #[cfg(target_os = "macos")]
    {
        let args: Vec<String> = vec![
            "delete-generic-password".into(),
            "-a".into(),
            provider.into(),
            "-s".into(),
            "NullDust Safe Storage".into(),
        ];
        let _ = run_command("/usr/bin/security", &args, Duration::from_secs(15));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let args: Vec<String> =
            vec!["clear".into(), "service".into(), "nulldust".into(), "provider".into(), provider.into()];
        let _ = run_command("secret-tool", &args, Duration::from_secs(15));
    }
    #[cfg(not(unix))]
    {
        let _ = provider;
    }
}

/// Encrypts and encodes a key for storage in keys.json. Returns the stored string.
fn seal_secret(provider: &str, key: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        let _ = provider;
        let encrypted = dpapi::encrypt(key.as_bytes())
            .ok_or_else(|| "Secure storage is not available on this system, so the key was not saved.".to_string())?;
        Ok(base64::engine::general_purpose::STANDARD.encode(encrypted))
    }
    #[cfg(not(windows))]
    {
        if !encryption_ready() {
            return Err("Secure storage is not available on this system, so the key was not saved.".to_string());
        }
        if !keychain_store(provider, key) {
            return Err("Secure storage is not available on this system, so the key was not saved.".to_string());
        }
        Ok(format!("{KEYCHAIN_MARKER}{provider}"))
    }
}

fn open_secret(provider: &str, stored: &str) -> Result<String, String> {
    if let Some(marker_provider) = stored.strip_prefix(KEYCHAIN_MARKER) {
        let _ = provider;
        if !encryption_ready() {
            return Err("Secure storage is not available right now, so the saved API key cannot be read.".to_string());
        }
        return keychain_load(marker_provider)
            .ok_or_else(|| "The saved API key could not be unlocked. Please add it again in Settings.".to_string());
    }
    #[cfg(windows)]
    {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(stored)
            .map_err(|_| "The saved API key could not be unlocked. Please add it again in Settings.".to_string())?;
        let plain = dpapi::decrypt(&raw)
            .ok_or_else(|| "The saved API key could not be unlocked. Please add it again in Settings.".to_string())?;
        String::from_utf8(plain)
            .map_err(|_| "The saved API key could not be unlocked. Please add it again in Settings.".to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = provider;
        Err("The saved API key could not be unlocked. Please add it again in Settings.".to_string())
    }
}

fn check_key(provider: &str, key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if char_len(trimmed) < 20 || char_len(trimmed) > 512 || trimmed.chars().any(|c| c.is_whitespace()) {
        let name = if provider == "claude" { "Claude" } else { "OpenAI" };
        return Err(format!("That does not look like a valid {name} API key."));
    }
    Ok(trimmed.to_string())
}

/// `key = None` or blank removes the key. `key` is a JSON value from the renderer.
pub fn set_api_key(state: &AppState, provider: &str, key: Option<&Value>) -> Result<Settings, String> {
    if !matches!(provider, "claude" | "chatgpt") {
        return Err("Unknown assistant provider.".to_string());
    }
    if let Some(v) = key {
        if !v.is_string() && !v.is_null() {
            return Err("API key must be text.".to_string());
        }
    }
    let provided: Option<String> = match key {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };

    let _write = state.write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut keys = load_keys(state);
    let is_delete = match &provided {
        None => true,
        Some(s) => s.trim().is_empty(),
    };
    if is_delete {
        let was_keychain = keys.get(provider).map(|v| v.starts_with(KEYCHAIN_MARKER)).unwrap_or(false);
        keys.remove(provider);
        if was_keychain {
            keychain_delete(provider);
        }
    } else {
        let clean = check_key(provider, provided.as_deref().unwrap_or(""))?;
        if !encryption_ready() {
            return Err("Secure storage is not available on this system, so the key was not saved.".to_string());
        }
        let stored = seal_secret(provider, &clean)?;
        keys.insert(provider.to_string(), stored);
    }

    let mut obj = Map::new();
    for (k, v) in &keys {
        obj.insert(k.clone(), Value::String(v.clone()));
    }
    write_json(&keys_file(state), &Value::Object(obj))?;
    *state.keys.lock().unwrap_or_else(|e| e.into_inner()) = Some(keys);
    Ok(to_public(state))
}

/// Main-process only. Never send the result to the renderer or write it to a log.
pub fn get_api_key(state: &AppState, provider: AiProvider) -> Result<Option<String>, String> {
    let keys = load_keys(state);
    let stored = match keys.get(provider.as_str()) {
        Some(v) => v.clone(),
        None => return Ok(None),
    };
    open_secret(provider.as_str(), &stored).map(Some)
}
