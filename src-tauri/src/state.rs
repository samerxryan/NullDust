//! Shared application state: cached settings/keys, drive inventory, startup/app targets, tips cache, icon cache and HTTP client.

use std::collections::{HashMap, VecDeque};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;

use crate::models::{DiskInfo, StoredSettings, TipsProfile};
use crate::util::home_dir;

#[derive(Clone)]
pub struct WinTarget {
    /// "HKCU" or "HKLM"
    pub approved_hive: &'static str,
    pub approved_subkey: String,
    pub value_name: String,
    pub elevated: bool,
}

#[derive(Clone)]
#[allow(dead_code)]
pub struct MacTarget {
    pub label: String,
    pub plist: String,
    pub elevated: bool,
}

#[derive(Default)]
pub struct StartupState {
    pub win_targets: HashMap<String, WinTarget>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub mac_targets: HashMap<String, MacTarget>,
}

#[derive(Default)]
pub struct AppsState {
    /// id -> uninstall command read from the registry. The renderer only ever sends ids.
    pub win_commands: HashMap<String, String>,
    /// id -> .app path for macOS.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub mac_paths: HashMap<String, String>,
}

pub struct TipsCache {
    pub profile: Option<TipsProfile>,
    pub at: i64,
}

pub struct IconCache {
    pub map: HashMap<String, Option<String>>,
    pub order: VecDeque<String>,
}

pub struct Inner {
    /// App data folder: %APPDATA%\NullDust.
    pub data_dir: PathBuf,
    pub settings: Mutex<Option<StoredSettings>>,
    pub keys: Mutex<Option<HashMap<String, String>>>,
    /// Serializes settings / keys writes (settings.json and keys.json share one write chain in the original).
    pub write_lock: Mutex<()>,
    pub disks: Mutex<Option<(i64, Vec<DiskInfo>)>>,
    pub startup: Mutex<StartupState>,
    pub apps: Mutex<AppsState>,
    pub tips: AsyncMutex<TipsCache>,
    pub icons: Mutex<IconCache>,
    pub http: reqwest::Client,
}

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

impl Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

pub fn default_data_dir() -> PathBuf {
    let base = dirs::data_dir().unwrap_or_else(|| home_dir().join(".config"));
    base.join("NullDust")
}

impl AppState {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent(format!("NullDust/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        AppState(Arc::new(Inner {
            data_dir: default_data_dir(),
            settings: Mutex::new(None),
            keys: Mutex::new(None),
            write_lock: Mutex::new(()),
            disks: Mutex::new(None),
            startup: Mutex::new(StartupState::default()),
            apps: Mutex::new(AppsState::default()),
            tips: AsyncMutex::new(TipsCache { profile: None, at: 0 }),
            icons: Mutex::new(IconCache {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
            http,
        }))
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
