//! Data contracts shared with the React renderer.
//! Mirrors `shared/types.ts`; field names are serialized in camelCase to match the original API.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfo {
    pub platform: String,
    pub arch: String,
    pub os_version: String,
    pub app_version: String,
    pub home_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskInfo {
    pub mount: String,
    pub label: String,
    pub total: u64,
    pub free: u64,
    pub used: u64,
    pub system: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    pub task: String,
    pub phase: String,
    pub done: u64,
    pub total: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
}

impl ScanProgress {
    pub fn new(task: &str, phase: impl Into<String>, done: u64, total: u64) -> Self {
        Self {
            task: task.to_string(),
            phase: phase.into(),
            done,
            total,
            current: None,
        }
    }

    pub fn with_current(mut self, current: impl Into<String>) -> Self {
        self.current = Some(current.into());
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JunkCategory {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub size: u64,
    pub count: u64,
    pub locations: Vec<String>,
    pub safe: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CleanResult {
    pub freed: u64,
    pub removed: u64,
    pub failed: u64,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceNode {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub kind: String,
    pub icon: String,
    pub reclaimable: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<SpaceNode>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LargeFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified: i64,
    pub accessed: i64,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateFile {
    pub path: String,
    pub modified: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: u64,
    pub files: Vec<DuplicateFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupItem {
    pub id: String,
    pub name: String,
    pub command: String,
    pub location: String,
    pub enabled: bool,
    pub impact: String,
    pub can_toggle: bool,
    pub needs_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publisher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    pub can_uninstall: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionStatus {
    pub provider: String,
    pub enabled: bool,
    pub realtime: Option<bool>,
    pub firewall: Option<bool>,
    pub definitions_updated: Option<i64>,
    pub last_scan: Option<i64>,
    pub score: i64,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiProvider {
    Claude,
    Chatgpt,
}

impl AiProvider {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude" => Some(Self::Claude),
            "chatgpt" => Some(Self::Chatgpt),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Chatgpt => "chatgpt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Background {
    Mist,
    Grid,
    Dots,
    Grain,
}

impl Background {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "mist" => Some(Self::Mist),
            "grid" => Some(Self::Grid),
            "dots" => Some(Self::Dots),
            "grain" => Some(Self::Grain),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Light,
    Dark,
    System,
}

impl Theme {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// Persisted part of the settings (no key-status flags).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StoredSettings {
    pub ai_provider: AiProvider,
    pub background: Background,
    pub theme: Theme,
    pub large_file_min_mb: u32,
    pub confirm_before_clean: bool,
}

impl Default for StoredSettings {
    fn default() -> Self {
        Self {
            ai_provider: AiProvider::Claude,
            background: Background::Mist,
            theme: Theme::System,
            large_file_min_mb: 500,
            confirm_before_clean: true,
        }
    }
}

/// Public settings shape returned to the renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub ai_provider: AiProvider,
    pub has_claude_key: bool,
    #[serde(rename = "hasOpenAiKey")]
    pub has_openai_key: bool,
    pub background: Background,
    pub theme: Theme,
    pub large_file_min_mb: u32,
    pub confirm_before_clean: bool,
}

impl Settings {
    pub fn from_stored(s: StoredSettings, has_claude: bool, has_openai: bool) -> Self {
        Self {
            ai_provider: s.ai_provider,
            has_claude_key: has_claude,
            has_openai_key: has_openai,
            background: s.background,
            theme: s.theme,
            large_file_min_mb: s.large_file_min_mb,
            confirm_before_clean: s.confirm_before_clean,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSuggestion {
    pub path: String,
    pub verdict: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAdvice {
    pub answer: String,
    pub suggestions: Vec<AiSuggestion>,
    pub provider: AiProvider,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TipsProfile {
    pub name: String,
    pub tagline: String,
    pub currency: String,
    pub presets: Vec<f64>,
    pub min: f64,
    pub max: f64,
    pub supporter_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TipCheckout {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UninstallResult {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackResult {
    pub ok: bool,
    pub via: String,
    pub message: String,
}
