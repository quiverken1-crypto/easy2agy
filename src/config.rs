use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_EXCLUDE_REGIONS_REGEX: &str = "(?i)香港|HK|Hong\\s?Kong|澳门|MO|Macau|俄罗斯|RU|Russia|伊朗|IR|朝鲜|KP|白俄|BY|中国|CN|剩余|流量|到期|过期|套餐|官网|网址|群组|通知|重置|距离|邀请|订阅|测试|Traffic|Expire|Reset|Direct|DIRECT|REJECT";
pub const INFO_NODE_EXCLUDE_REGEX: &str = "(?i)剩余|流量|到期|过期|套餐|官网|网址|群组|通知|重置|距离|邀请|订阅|Traffic|Expire|Reset|Direct|DIRECT|REJECT";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingMode {
    /// Only proxy Antigravity, Google, AI, GitHub and core developer services; domestic goes DIRECT.
    SmartAiOnly,
    /// Rule-based proxy: Antigravity + Google + overseas social media (YouTube, X, IG, TikTok, etc.) proxied; Chinese sites DIRECT.
    RuleSocial,
    /// Proxy all overseas traffic except known Chinese domestic domains and LAN IPs.
    GlobalOverseas,
}

impl Default for RoutingMode {
    fn default() -> Self {
        Self::RuleSocial
    }
}

/// Embedded or sidecar preset created by the family organizer using the Packer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetConfig {
    #[serde(default = "default_app_title")]
    pub app_title: String,
    #[serde(default = "default_greeting")]
    pub greeting: String,
    #[serde(default = "default_contact_note")]
    pub contact_note: String,
    #[serde(default)]
    pub subscription_url: String,
    #[serde(default)]
    pub backup_subscription_url: Option<String>,
    /// Optional URL hosting a small JSON file to remotely update subscription_url / notice without resending EXE.
    #[serde(default)]
    pub remote_config_url: Option<String>,
    /// Optional GitHub repository (`owner/repo`) for automatic OTA app updates & release sync.
    #[serde(default = "default_github_repo")]
    pub github_repo: Option<String>,
    #[serde(default)]
    pub routing_mode: RoutingMode,
    #[serde(default = "default_exclude_regex")]
    pub exclude_regions_regex: String,
    #[serde(default = "default_auto_update_hours")]
    pub auto_update_hours: u32,
    #[serde(default = "default_workspace_name")]
    pub family_workspace_name: String,
    #[serde(default)]
    pub extra_proxy_domains: Vec<String>,
    #[serde(default = "default_created_at")]
    pub created_at: DateTime<Utc>,
}

fn default_app_title() -> String {
    "Antigravity AI 助手".to_string()
}

fn default_greeting() -> String {
    "一键连好高速线路，随时打开 Antigravity 桌面端、Gemini 侧窗与 NotebookLM。".to_string()
}

fn default_contact_note() -> String {
    "遇到问题可点击左下角设置导出诊断包，或直接问右下角随身助手。".to_string()
}

fn default_exclude_regex() -> String {
    DEFAULT_EXCLUDE_REGIONS_REGEX.to_string()
}

fn default_auto_update_hours() -> u32 {
    12
}

fn default_workspace_name() -> String {
    "我的AI工作区".to_string()
}

fn default_created_at() -> DateTime<Utc> {
    Utc::now()
}

fn default_github_repo() -> Option<String> {
    Some("quiverken1-crypto/easy2agy".to_string())
}

impl PresetConfig {
    /// Merge an incoming installer preset with an existing installed preset during overwrite-upgrade.
    /// Keeps existing non-empty subscription / GitHub / remote URLs if the incoming preset left them blank,
    /// while adopting fresh non-empty values pushed by the organizer's new installer.
    pub fn merge_for_upgrade(existing: &PresetConfig, incoming: &PresetConfig) -> Self {
        let mut merged = incoming.clone();
        if merged.subscription_url.trim().is_empty() && !existing.subscription_url.trim().is_empty() {
            merged.subscription_url = existing.subscription_url.clone();
        }
        if merged.backup_subscription_url.as_deref().unwrap_or("").trim().is_empty() {
            merged.backup_subscription_url = existing.backup_subscription_url.clone();
        }
        if merged.remote_config_url.as_deref().unwrap_or("").trim().is_empty() {
            merged.remote_config_url = existing.remote_config_url.clone();
        }
        if merged.github_repo.as_deref().unwrap_or("").trim().is_empty() {
            merged.github_repo = existing.github_repo.clone();
        }
        if merged.family_workspace_name.trim().is_empty() {
            merged.family_workspace_name = existing.family_workspace_name.clone();
        }
        if merged.extra_proxy_domains.is_empty() && !existing.extra_proxy_domains.is_empty() {
            merged.extra_proxy_domains = existing.extra_proxy_domains.clone();
        }
        merged
    }
}

impl Default for PresetConfig {
    fn default() -> Self {
        Self {
            app_title: default_app_title(),
            greeting: default_greeting(),
            contact_note: default_contact_note(),
            subscription_url: String::new(),
            backup_subscription_url: None,
            remote_config_url: None,
            github_repo: default_github_repo(),
            routing_mode: RoutingMode::RuleSocial,
            exclude_regions_regex: default_exclude_regex(),
            auto_update_hours: default_auto_update_hours(),
            family_workspace_name: default_workspace_name(),
            extra_proxy_domains: Vec::new(),
            created_at: default_created_at(),
        }
    }
}

/// Optional remote config JSON payload fetched from `remote_config_url`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteConfigUpdate {
    pub subscription_url: Option<String>,
    pub backup_subscription_url: Option<String>,
    pub github_repo: Option<String>,
    pub notice: Option<String>,
    pub extra_proxy_domains: Option<Vec<String>>,
}

/// Parsed from Clash subscription `subscription-userinfo` HTTP header.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubscriptionUserInfo {
    pub upload: u64,
    pub download: u64,
    pub total: u64,
    pub expire: Option<i64>,
}

impl SubscriptionUserInfo {
    pub fn parse_header(header: &str) -> Option<Self> {
        let mut info = Self::default();
        let mut found = false;
        for part in header.split(';') {
            let part = part.trim();
            if let Some((k, v)) = part.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                match key.as_str() {
                    "upload" => {
                        if let Ok(n) = val.parse::<u64>() {
                            info.upload = n;
                            found = true;
                        }
                    }
                    "download" => {
                        if let Ok(n) = val.parse::<u64>() {
                            info.download = n;
                            found = true;
                        }
                    }
                    "total" => {
                        if let Ok(n) = val.parse::<u64>() {
                            info.total = n;
                            found = true;
                        }
                    }
                    "expire" => {
                        if let Ok(n) = val.parse::<i64>() {
                            if n > 0 {
                                info.expire = Some(n);
                            }
                            found = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if found { Some(info) } else { None }
    }

    pub fn used_bytes(&self) -> u64 {
        self.upload.saturating_add(self.download)
    }

    pub fn remaining_bytes(&self) -> u64 {
        self.total.saturating_sub(self.used_bytes())
    }

    pub fn is_expired(&self) -> bool {
        if let Some(exp) = self.expire {
            Utc::now().timestamp() > exp
        } else {
            false
        }
    }

    pub fn is_out_of_traffic(&self) -> bool {
        self.total > 0 && self.used_bytes() >= self.total
    }

    pub fn summary_cn(&self) -> String {
        let mut parts = Vec::new();
        if self.total > 0 {
            let rem_gb = self.remaining_bytes() as f64 / (1024.0 * 1024.0 * 1024.0);
            let tot_gb = self.total as f64 / (1024.0 * 1024.0 * 1024.0);
            parts.push(format!("剩余 {:.1} GB / 共 {:.1} GB", rem_gb, tot_gb));
        }
        if let Some(exp) = self.expire {
            if let Some(dt) = DateTime::from_timestamp(exp, 0) {
                let days = (exp - Utc::now().timestamp()) / 86400;
                if days < 0 {
                    parts.push(format!("已于 {} 过期", dt.format("%Y-%m-%d")));
                } else {
                    parts.push(format!("有效期至 {}（还剩 {} 天）", dt.format("%Y-%m-%d"), days));
                }
            }
        }
        if parts.is_empty() {
            "订阅有效".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// Persistent Google web account profile (shares cookies across Gemini, NotebookLM, and Translate).
/// Displays the actual detected Google email/name instead of artificial preset categories.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountProfile {
    pub id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Kept for serde compatibility with older state.json files.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub note: Option<String>,
}

impl AccountProfile {
    pub fn display_label(&self, signed_in: bool) -> String {
        if let Some(ref e) = self.email {
            if !e.trim().is_empty() {
                return e.trim().to_string();
            }
        }
        if let Some(ref n) = self.display_name {
            if !n.trim().is_empty() {
                return n.trim().to_string();
            }
        }
        let legacy = self.label.trim();
        if !legacy.is_empty() && !is_legacy_synthetic_label(legacy) {
            return legacy.to_string();
        }
        if signed_in {
            "已登录 Google".to_string()
        } else {
            "未登录 Google".to_string()
        }
    }

    pub fn short_tag(&self) -> Option<String> {
        if let Some(ref e) = self.email {
            let trimmed = e.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.split('@').next().unwrap_or(trimmed).to_string());
            }
        }
        if let Some(ref n) = self.display_name {
            let trimmed = n.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }
}

pub fn is_legacy_synthetic_label(s: &str) -> bool {
    matches!(s.trim(), "家人常用号" | "共享主力号" | "默认账号")
}

pub fn default_account_profiles() -> Vec<AccountProfile> {
    vec![AccountProfile {
        id: "default".to_string(),
        email: None,
        display_name: None,
        label: String::new(),
        note: None,
    }]
}

fn default_active_account_id() -> String {
    "default".to_string()
}

pub fn unified_google_webview_subdir() -> &'static str {
    "shared_google"
}

pub fn account_webview_subdir(_account_id: &str) -> String {
    // Unify all Google/YouTube/NotebookLM/Translate/Browser windows onto a single shared
    // WebContext directory so cookies and sign-in state never split across legacy slots.
    unified_google_webview_subdir().to_string()
}

/// Heuristically check whether a WebView2/WKWebView profile directory already holds persistent cookies.
pub fn has_webview_session_cookies(install_dir: &Path, account_id: &str) -> bool {
    let subdir = account_webview_subdir(account_id);
    let base = install_dir.join("data").join("webview").join(&subdir);
    let candidates = [
        base.join("EBWebView").join("Default").join("Network").join("Cookies"),
        base.join("EBWebView").join("Default").join("Cookies"),
        base.join("Default").join("Network").join("Cookies"),
        base.join("WebsiteData"),
    ];
    for p in candidates {
        if let Ok(meta) = std::fs::metadata(&p) {
            if meta.is_dir() || meta.len() > 8 * 1024 {
                return true;
            }
        }
    }
    false
}

/// Remove persisted WebView cookie files for the shared Google profile during account sign-out.
pub fn clear_webview_session_cookies(install_dir: &Path) {
    let subdir = unified_google_webview_subdir();
    let base = install_dir.join("data").join("webview").join(subdir);
    let files = [
        base.join("EBWebView").join("Default").join("Network").join("Cookies"),
        base.join("EBWebView").join("Default").join("Network").join("Cookies-journal"),
        base.join("EBWebView").join("Default").join("Cookies"),
        base.join("EBWebView").join("Default").join("Cookies-journal"),
        base.join("Default").join("Network").join("Cookies"),
        base.join("Default").join("Network").join("Cookies-journal"),
    ];
    for p in files {
        let _ = std::fs::remove_file(&p);
    }
    let dirs_to_clear = [
        base.join("WebsiteData"),
        base.join("EBWebView").join("Default").join("Session Storage"),
    ];
    for d in dirs_to_clear {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Behavior when exiting the app regarding saving currently open child/sidecar windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitSaveMode {
    Ask,
    AlwaysSave,
    NeverSave,
}

impl Default for ExitSaveMode {
    fn default() -> Self {
        Self::Ask
    }
}

/// Snapshot of a single open managed window saved across app restarts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedWindowEntry {
    pub kind: String, // "gemini" | "translate" | "notebooklm" | "browser"
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub always_on_top: bool,
}

/// Saved open-window workspace state restored on next startup.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SavedSessionState {
    #[serde(default)]
    pub windows: Vec<SavedWindowEntry>,
}

/// Persistent local state stored in `<install_dir>/data/state.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalState {
    pub installed: bool,
    pub install_dir: PathBuf,
    pub agy_install_dir: Option<PathBuf>,
    pub routing_mode: RoutingMode,
    pub last_sub_update: Option<DateTime<Utc>>,
    pub sub_userinfo: Option<SubscriptionUserInfo>,
    pub selected_node: Option<String>,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub dismissed_login_guide: bool,
    #[serde(default)]
    pub custom_subscription_url: Option<String>,
    #[serde(default)]
    pub custom_backup_subscription_url: Option<String>,
    #[serde(default)]
    pub custom_remote_config_url: Option<String>,
    #[serde(default)]
    pub custom_github_repo: Option<String>,
    #[serde(default)]
    pub remote_notice: Option<String>,
    #[serde(default)]
    pub preset_created_at: Option<DateTime<Utc>>,
    #[serde(default = "default_true")]
    pub auto_heal_proxy: bool,
    #[serde(default = "default_true")]
    pub auto_route_mode: bool,
    /// When true (default), if another local Clash/proxy client is already running on this PC,
    /// Easy2AGY automatically yields and reuses that proxy without overwriting Windows system proxy.
    #[serde(default = "default_true")]
    pub yield_to_external_proxy: bool,
    #[serde(default)]
    pub auto_start_on_login: bool,
    #[serde(default = "default_true")]
    pub floating_helper_enabled: bool,
    #[serde(default)]
    pub dismissed_update_tag: Option<String>,
    #[serde(default)]
    pub seen_changelog_version: Option<String>,
    #[serde(default)]
    pub exit_save_mode: ExitSaveMode,
    #[serde(default)]
    pub saved_window_session: Option<SavedSessionState>,
    #[serde(default = "default_account_profiles")]
    pub accounts: Vec<AccountProfile>,
    #[serde(default = "default_active_account_id")]
    pub active_account_id: String,
    #[serde(default)]
    pub account_signed_out: bool,
    #[serde(default = "default_true")]
    pub auto_check_update_on_start: bool,
    #[serde(default)]
    pub custom_output_dir: Option<PathBuf>,
    #[serde(default)]
    pub custom_output_projects: Option<PathBuf>,
    #[serde(default)]
    pub custom_output_summaries: Option<PathBuf>,
    #[serde(default)]
    pub custom_output_converted: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

impl LocalState {
    pub fn new_installed(install_dir: PathBuf, preset: &PresetConfig) -> Self {
        Self {
            installed: true,
            install_dir,
            agy_install_dir: None,
            routing_mode: preset.routing_mode,
            last_sub_update: None,
            sub_userinfo: None,
            selected_node: None,
            minimize_to_tray: true,
            dismissed_login_guide: false,
            custom_subscription_url: None,
            custom_backup_subscription_url: None,
            custom_remote_config_url: None,
            custom_github_repo: None,
            remote_notice: None,
            preset_created_at: Some(preset.created_at),
            auto_heal_proxy: true,
            auto_route_mode: true,
            yield_to_external_proxy: true,
            auto_start_on_login: false,
            floating_helper_enabled: true,
            dismissed_update_tag: None,
            seen_changelog_version: None,
            exit_save_mode: ExitSaveMode::Ask,
            saved_window_session: None,
            accounts: default_account_profiles(),
            active_account_id: default_active_account_id(),
            account_signed_out: false,
            auto_check_update_on_start: true,
            custom_output_dir: None,
            custom_output_projects: None,
            custom_output_summaries: None,
            custom_output_converted: None,
        }
    }

    pub fn active_account(&self) -> AccountProfile {
        if let Some(found) = self.accounts.iter().find(|a| a.id == self.active_account_id) {
            return found.clone();
        }
        self.accounts
            .first()
            .cloned()
            .unwrap_or_else(|| default_account_profiles().remove(0))
    }

    pub fn ensure_accounts_valid(&mut self) {
        self.sanitize_accounts(None);
    }

    /// Clean up any legacy synthetic slots ("家人常用号" / "共享主力号") and empty legacy `acct_*`
    /// slots while preserving real detected accounts. All accounts share the unified `shared_google`
    /// WebView profile directory.
    pub fn sanitize_accounts(&mut self, _install_dir: Option<&Path>) {
        for acc in &mut self.accounts {
            if is_legacy_synthetic_label(&acc.label) {
                acc.label.clear();
                acc.note = None;
            }
            if acc.email.is_none() && acc.label.contains('@') {
                acc.email = Some(acc.label.trim().to_string());
            }
        }

        let has_any_named = self.accounts.iter().any(|acc| {
            acc.email
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
                || acc
                    .display_name
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                || (!acc.label.trim().is_empty() && !is_legacy_synthetic_label(&acc.label))
        });
        let primary_id = self
            .accounts
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_else(|| "default".to_string());
        self.accounts.retain(|acc| {
            let has_identity = acc
                .email
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
                || acc
                    .display_name
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                || (!acc.label.trim().is_empty() && !is_legacy_synthetic_label(&acc.label));
            if has_any_named {
                has_identity
            } else {
                acc.id == primary_id || has_identity
            }
        });

        if self.accounts.is_empty() {
            self.accounts = default_account_profiles();
        }
        if !self.accounts.iter().any(|a| a.id == self.active_account_id) {
            self.active_account_id = self.accounts[0].id.clone();
        }
    }

    /// Preserve all existing user configuration & preferences during an overwrite-upgrade installation.
    pub fn merge_for_upgrade(
        mut existing: Self,
        install_dir: PathBuf,
        preset: &PresetConfig,
    ) -> Self {
        existing.installed = true;
        existing.install_dir = install_dir;
        existing.preset_created_at = Some(preset.created_at);
        existing
    }

    pub fn effective_subscription_url(&self, preset: &PresetConfig) -> String {
        self.custom_subscription_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&preset.subscription_url)
            .trim()
            .to_string()
    }

    pub fn effective_backup_url(&self, preset: &PresetConfig) -> Option<String> {
        self.custom_backup_subscription_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(preset.backup_subscription_url.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
    }

    pub fn effective_remote_config_url(&self, preset: &PresetConfig) -> Option<String> {
        self.custom_remote_config_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(preset.remote_config_url.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.trim().to_string())
    }

    pub fn effective_github_repo(&self, preset: &PresetConfig) -> Option<String> {
        let raw = self
            .custom_github_repo
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(preset.github_repo.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("quiverken1-crypto/easy2agy");
        normalize_github_repo(raw)
    }

    pub fn load(install_dir: &Path) -> Option<Self> {
        let path = install_dir.join("data").join("state.json");
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let data_dir = self.install_dir.join("data");
        std::fs::create_dir_all(&data_dir)?;
        let path = data_dir.join("state.json");
        let tmp = data_dir.join("state.json.tmp");
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }
}

/// Normalize `"https://github.com/owner/repo.git"` or `"owner/repo"` into `"owner/repo"`.
pub fn normalize_github_repo(input: &str) -> Option<String> {
    let trimmed = input.trim().trim_end_matches('/').trim_end_matches(".git");
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("http://github.com/") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("github.com/") {
        rest
    } else {
        trimmed
    };
    let mut parts = path.split('/').filter(|s| !s.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?;
    if owner.contains(' ') || repo.contains(' ') {
        return None;
    }
    Some(format!("{}/{}", owner, repo))
}

/// Small pointer file in `%LOCALAPPDATA%\Easy2AGY\pointer.json` so re-opening
/// the downloaded EXE finds an existing installation automatically.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallPointer {
    pub install_dir: PathBuf,
}

impl InstallPointer {
    pub fn pointer_path() -> Option<PathBuf> {
        dirs::data_local_dir().map(|d| d.join("Easy2AGY").join("pointer.json"))
    }

    pub fn load() -> Option<Self> {
        let path = Self::pointer_path()?;
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(install_dir: &Path) -> anyhow::Result<()> {
        if let Some(path) = Self::pointer_path() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let ptr = Self {
                install_dir: install_dir.to_path_buf(),
            };
            std::fs::write(path, serde_json::to_string_pretty(&ptr)?)?;
        }
        Ok(())
    }
}

/// Redact sensitive tokens/URLs when producing shareable diagnostic reports.
pub fn redact_url(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return "(未配置)".to_string();
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let host = parsed.host_str().unwrap_or("***");
        format!("{}://{}/***（已脱敏）", parsed.scheme(), host)
    } else {
        "***（已脱敏）".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_subscription_userinfo_header() {
        let h = "upload=1073741824; download=2147483648; total=107374182400; expire=1893456000";
        let info = SubscriptionUserInfo::parse_header(h).expect("should parse");
        assert_eq!(info.upload, 1073741824);
        assert_eq!(info.download, 2147483648);
        assert_eq!(info.total, 107374182400);
        assert_eq!(info.expire, Some(1893456000));
        assert!(!info.is_out_of_traffic());
        assert!(info.summary_cn().contains("GB"));
    }

    #[test]
    fn redact_url_hides_token() {
        let u = "https://sub.example.com/api/v1/client/subscribe?token=secret123456";
        let r = redact_url(u);
        assert!(r.contains("sub.example.com"));
        assert!(!r.contains("secret123456"));
    }

    #[test]
    fn normalize_github_repo_variants() {
        assert_eq!(
            normalize_github_repo("https://github.com/quiverken1-crypto/easy2agy.git"),
            Some("quiverken1-crypto/easy2agy".to_string())
        );
        assert_eq!(
            normalize_github_repo("quiverken1-crypto/easy2agy/"),
            Some("quiverken1-crypto/easy2agy".to_string())
        );
        assert_eq!(normalize_github_repo(""), None);
    }

    #[test]
    fn upgrade_merge_preserves_user_state_and_fallback_preset() {
        let mut old_preset = PresetConfig::default();
        old_preset.subscription_url = "https://old-sub.example.com/clash".into();
        old_preset.github_repo = Some("quiverken1-crypto/easy2agy".into());

        let mut incoming_preset = PresetConfig::default();
        incoming_preset.subscription_url = String::new(); // blank incoming falls back to old
        incoming_preset.app_title = "新版助手".into();

        let merged_preset = PresetConfig::merge_for_upgrade(&old_preset, &incoming_preset);
        assert_eq!(merged_preset.subscription_url, "https://old-sub.example.com/clash");
        assert_eq!(merged_preset.github_repo.as_deref(), Some("quiverken1-crypto/easy2agy"));
        assert_eq!(merged_preset.app_title, "新版助手");

        let mut old_state = LocalState::new_installed(PathBuf::from(r"D:\Easy2AGY_App"), &old_preset);
        old_state.routing_mode = RoutingMode::SmartAiOnly;
        old_state.custom_subscription_url = Some("https://custom.example.com/sub".into());
        old_state.auto_start_on_login = true;
        old_state.floating_helper_enabled = false;
        old_state.selected_node = Some("日本 东京 01".into());

        let merged_state =
            LocalState::merge_for_upgrade(old_state, PathBuf::from(r"D:\Easy2AGY_App"), &merged_preset);
        assert_eq!(merged_state.routing_mode, RoutingMode::SmartAiOnly);
        assert_eq!(
            merged_state.custom_subscription_url.as_deref(),
            Some("https://custom.example.com/sub")
        );
        assert!(merged_state.auto_start_on_login);
        assert!(!merged_state.floating_helper_enabled);
        assert_eq!(merged_state.selected_node.as_deref(), Some("日本 东京 01"));
    }

    #[test]
    fn legacy_synthetic_account_labels_are_cleaned_up() {
        let preset = PresetConfig::default();
        let mut st = LocalState::new_installed(PathBuf::from(r"D:\Easy2AGY_App"), &preset);
        st.accounts = vec![
            AccountProfile {
                id: "family".into(),
                email: None,
                display_name: None,
                label: "家人常用号".into(),
                note: Some("日常默认账号".into()),
            },
            AccountProfile {
                id: "shared".into(),
                email: None,
                display_name: None,
                label: "共享主力号".into(),
                note: Some("切换".into()),
            },
        ];
        st.active_account_id = "shared".into();
        st.sanitize_accounts(None);
        assert_eq!(st.accounts.len(), 1);
        assert_eq!(st.accounts[0].id, "family");
        assert_eq!(st.accounts[0].display_label(false), "未登录 Google");
        assert_eq!(st.accounts[0].display_label(true), "已登录 Google");
        assert_eq!(st.active_account_id, "family");
        assert_eq!(account_webview_subdir("family"), "shared_google");
        assert_eq!(account_webview_subdir("default"), "shared_google");
        assert_eq!(account_webview_subdir("acct_12345"), "shared_google");
        assert_eq!(unified_google_webview_subdir(), "shared_google");
    }

    #[test]
    fn local_state_deserializes_without_output_fields_and_upgrade_preserves_them() {
        let legacy_json = r#"{
            "installed": true,
            "install_dir": "D:\\Easy2AGY_App",
            "agy_install_dir": null,
            "routing_mode": "rule_social",
            "last_sub_update": null,
            "sub_userinfo": null,
            "selected_node": null
        }"#;
        let parsed: LocalState =
            serde_json::from_str(legacy_json).expect("legacy state.json should deserialize");
        assert!(parsed.custom_output_dir.is_none());
        assert!(parsed.custom_output_projects.is_none());
        assert!(parsed.custom_output_summaries.is_none());
        assert!(parsed.custom_output_converted.is_none());

        let preset = PresetConfig::default();
        let mut upgraded_src = parsed;
        upgraded_src.custom_output_dir = Some(PathBuf::from(r"E:\AGY_Outputs"));
        upgraded_src.custom_output_projects = Some(PathBuf::from(r"E:\AGY_Projects"));
        upgraded_src.custom_output_summaries = Some(PathBuf::from(r"E:\AGY_Summaries"));
        upgraded_src.custom_output_converted = Some(PathBuf::from(r"E:\AGY_Converted"));

        let merged =
            LocalState::merge_for_upgrade(upgraded_src, PathBuf::from(r"D:\Easy2AGY_App"), &preset);
        assert_eq!(
            merged.custom_output_dir.as_deref(),
            Some(Path::new(r"E:\AGY_Outputs"))
        );
        assert_eq!(
            merged.custom_output_projects.as_deref(),
            Some(Path::new(r"E:\AGY_Projects"))
        );
        assert_eq!(
            merged.custom_output_summaries.as_deref(),
            Some(Path::new(r"E:\AGY_Summaries"))
        );
        assert_eq!(
            merged.custom_output_converted.as_deref(),
            Some(Path::new(r"E:\AGY_Converted"))
        );
    }

    #[test]
    fn sanitize_accounts_unifies_webview_subdir_and_prunes_empty_legacy_acct_slots() {
        let preset = PresetConfig::default();
        let mut st = LocalState::new_installed(PathBuf::from(r"D:\Easy2AGY_App"), &preset);
        st.accounts = vec![
            AccountProfile {
                id: "default".into(),
                email: Some("user@gmail.com".into()),
                display_name: None,
                label: String::new(),
                note: None,
            },
            AccountProfile {
                id: "acct_9988".into(),
                email: None,
                display_name: None,
                label: String::new(),
                note: None,
            },
        ];
        st.active_account_id = "acct_9988".into();
        st.sanitize_accounts(None);
        assert_eq!(st.accounts.len(), 1);
        assert_eq!(st.accounts[0].id, "default");
        assert_eq!(st.active_account_id, "default");
        assert_eq!(account_webview_subdir("acct_9988"), "shared_google");
    }

    #[test]
    fn exit_save_mode_and_saved_session_roundtrip_and_legacy_defaults() {
        let legacy_json = r#"{
            "installed": true,
            "install_dir": "D:\\Easy2AGY_App",
            "agy_install_dir": null,
            "routing_mode": "rule_social",
            "last_sub_update": null,
            "sub_userinfo": null,
            "selected_node": null
        }"#;
        let mut st: LocalState = serde_json::from_str(legacy_json).expect("legacy json parses");
        assert_eq!(st.exit_save_mode, ExitSaveMode::Ask);
        assert!(st.seen_changelog_version.is_none());
        assert!(st.saved_window_session.is_none());

        st.seen_changelog_version = Some("3.0.0-beta.20".into());
        st.exit_save_mode = ExitSaveMode::AlwaysSave;
        st.saved_window_session = Some(SavedSessionState {
            windows: vec![
                SavedWindowEntry {
                    kind: "gemini".into(),
                    title: None,
                    url: None,
                    always_on_top: true,
                },
                SavedWindowEntry {
                    kind: "notebooklm".into(),
                    title: Some("物理笔记".into()),
                    url: Some("https://notebooklm.google.com/notebook/abc".into()),
                    always_on_top: false,
                },
            ],
        });
        let encoded = serde_json::to_string(&st).unwrap();
        let decoded: LocalState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.exit_save_mode, ExitSaveMode::AlwaysSave);
        assert_eq!(decoded.seen_changelog_version.as_deref(), Some("3.0.0-beta.20"));
        assert_eq!(decoded.saved_window_session, st.saved_window_session);
    }
}
