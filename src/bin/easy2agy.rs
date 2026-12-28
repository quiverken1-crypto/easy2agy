#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{bail, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use chrono::Utc;
use easy2agy::antigravity::{
    build_staged_files_prompt, compare_semver,
    detect_agy_quota_from_logs, detect_local_antigravity, download_and_install_antigravity,
    ensure_family_workspace, ensure_family_workspace_isolated, fetch_latest_official_release,
    launch_antigravity, register_family_workspace_project_with_options,
    write_local_bridge_manifest, AgyQuotaStatus, AntigravityLocalInfo, AntigravityReleaseInfo,
};
use easy2agy::computer_use as cu;
use easy2agy::engineering::engineering_schema_json;
use easy2agy::auth::{
    check_auth_status, ensure_agy_cli, find_agy_cli, launch_cli_browser_login,
    query_internal_agy_plan, AuthStatusInfo, RemoteAuthManager, RemoteLoginState,
};
use easy2agy::config::{
    clear_webview_session_cookies, has_webview_session_cookies, normalize_github_repo, redact_url,
    unified_google_webview_subdir, AccountProfile, ExitSaveMode, InstallPointer, LocalState,
    PresetConfig, RemoteConfigUpdate, RoutingMode, SavedSessionState, SavedWindowEntry,
};
use easy2agy::diagnostics::{quick_probe_google, run_full_diagnostics, DiagnosticReport};
use easy2agy::logger::{LogEntry, StructuredLogger};
use easy2agy::mihomo::{
    fetch_and_save_subscription, set_progress, test_subscription_url, MihomoManager,
    MihomoRuntimeStatus, ProgressState, SubscriptionFetchResult,
};
use easy2agy::tools::{
    describe_picked_files, stage_files_for_workspace, PickedFileInfo, StagedFilesResult,
};
use easy2agy::uninstall::{
    execute_safe_uninstall, inspect_uninstall_plan, UninstallOutcome, UninstallPlan,
};
use easy2agy::updater::{
    check_github_release, cleanup_old_update_artifacts, download_and_stage_update,
    spawn_restarted_app, strip_windows_verbatim_prefix, wait_for_pid_exit, AppUpdateInfo,
    CURRENT_CHANGELOG_ITEMS, CURRENT_CHANGELOG_TITLE,
};
#[cfg(target_os = "windows")]
use easy2agy::win_sys::{
    apply_dwm_window_styling, force_bring_window_to_front, get_dwm_visible_rect,
    get_window_monitor_work_area, install_min_track_guard, set_exact_window_rect,
};
use easy2agy::win_sys::{
    allow_foreground_wakeup, compute_adaptive_window_geometry, copy_text_to_clipboard,
    detect_active_external_proxy, detect_running_processes, emergency_restore_registered_proxy,
    enable_system_proxy, get_cursor_physical_pos, get_primary_monitor_work_area,
    install_panic_hook, install_shutdown_proxy_listener, is_login_autostart_enabled,
    is_system_dark_mode, looks_like_easy2agy_proxy, open_folder_in_explorer, open_url_in_browser,
    pick_files_dialog, pick_folder_with_title, read_current_system_proxy,
    read_text_from_clipboard, recover_stale_proxy_if_needed, register_active_proxy_backup,
    restore_system_proxy, set_login_autostart, spawn_proxy_guard, stop_orphaned_mihomo_in_dir,
    trim_current_process_memory, trim_process_tree_memory, wait_for_process_exit_blocking,
    webview_data_dir_in, AdaptiveWindowSpec, ExternalProxyInfo, MonitorWorkArea,
    SingleInstanceGuard,
};
use easy2agy::{attach_parent_console_if_cli, bundle, APP_ICON_RGBA, APP_VERSION};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
#[cfg(target_os = "macos")]
use tao::platform::macos::WindowBuilderExtMacOS;
#[cfg(target_os = "windows")]
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Icon as WindowIcon, ResizeDirection, Theme, Window, WindowBuilder, WindowId};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconData, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use wry::dpi::{PhysicalPosition as WryPhysPos, PhysicalSize as WryPhysSize};
use wry::{DragDropEvent, Rect as WryRect, WebContext, WebView, WebViewBuilder};

const APP_HTML: &str = include_str!("../../ui/app.html");
const UNINSTALL_HTML: &str = include_str!("../../ui/uninstall.html");
const TABBAR_HTML: &str = include_str!("../../ui/tabbar.html");
const TABBAR_LOGICAL_H: f64 = 40.0;
const SUPPORT_EMAIL: &str = "quiverken1@gmail.com";
const PREFERRED_SERVER_PORT_START: u16 = 17951;
const PREFERRED_SERVER_PORT_END: u16 = 17965;

/// IMPORTANT: `webview` MUST be declared before `window` so Rust drops WebView2 before destroying HWND!
struct ManagedNativeWin {
    webview: WebView,
    window: Window,
    id: String,
    kind: String, // "gemini" | "notebooklm" | "translate" | "browser" | "account_login"
    account_id: String,
    account_label: String,
    title: String,
    custom_title: Option<String>,
    url: String,
    seq: u64,
    files: Vec<String>,
    always_on_top: bool,
    visible: bool,
    created_at: String,
}

struct TabEntry {
    webview: WebView,
    id: String,
    kind: String, // "notebooklm" | "browser"
    title: String,
    custom_title: Option<String>,
    url: String,
    seq: u64,
    files: Vec<String>,
    created_at: String,
}

/// Native multi-tab host window for NotebookLM and shared-cookie Web tabs.
/// IMPORTANT: `tabbar` and `tabs` MUST be declared before `window` so all child WebView2
/// controllers drop cleanly before the parent HWND is destroyed.
struct TabbedWin {
    tabbar: WebView,
    tabs: Vec<TabEntry>,
    active_tab_id: String,
    account_id: String,
    account_label: String,
    always_on_top: bool,
    last_focused_seq: u64,
    window: Window,
}

#[derive(Debug, Clone, Serialize)]
struct ManagedWindowInfo {
    id: String,
    kind: String,
    account_id: String,
    account_label: String,
    title: String,
    visible: bool,
    always_on_top: bool,
    files: Vec<String>,
    created_at: String,
    closeable: bool,
}

#[derive(Debug, Clone)]
enum AppEvent {
    ShowMain,
    LaunchAgy,
    OpenGemini {
        prompt: Option<String>,
        create_task: bool,
        toggle: bool,
        always_on_top: Option<bool>,
        account_id: Option<String>,
        account_label: Option<String>,
    },
    SpawnNotebook {
        title: Option<String>,
        url: Option<String>,
        files: Vec<String>,
        account_id: Option<String>,
        account_label: Option<String>,
    },
    OpenTranslate {
        text: Option<String>,
        toggle: bool,
        always_on_top: Option<bool>,
        account_id: String,
        account_label: String,
    },
    OpenBrowser {
        url: String,
        title: Option<String>,
        account_id: String,
        account_label: String,
    },
    SendEmbeddedFeedbackEmail {
        url: String,
        full_body: String,
        account_id: String,
        account_label: String,
    },
    FeedbackEmailResult {
        status: String,
        detail: String,
    },
    OpenAccountLogin {
        account_id: String,
        account_label: String,
        add_session: bool,
    },
    LogoutAccount,
    RefreshAccountDetect,
    GoogleAccountDetected {
        account_id: String,
        email: String,
        display_name: Option<String>,
    },
    WindowAction {
        id: String,
        action: String, // "focus" | "close" | "pin" | "toggle"
    },
    TabBarReady {
        win_id: WindowId,
    },
    TabSelect {
        win_id: WindowId,
        tab_id: String,
    },
    TabClose {
        win_id: WindowId,
        tab_id: String,
    },
    TabReorder {
        win_id: WindowId,
        tab_id: String,
        to_index: usize,
    },
    TabDetachOrMerge {
        source_win_id: WindowId,
        tab_id: String,
        screen_x: i32,
        screen_y: i32,
        force_new_window: bool,
    },
    TabNav {
        win_id: WindowId,
        action: String,
    },
    TabNew {
        win_id: WindowId,
        kind: String,
    },
    TabPinToggle {
        win_id: WindowId,
    },
    TabTitleChanged {
        win_id: WindowId,
        tab_id: String,
        title: String,
    },
    UiControl {
        navigate: Option<String>,
        theme: Option<String>,
        scale: Option<String>,
        spotlight_id: Option<String>,
        open_tool: Option<String>,
        show_main: bool,
    },
    NativeDragState(bool),
    NativeFilesDropped(Vec<PathBuf>),
    MainWindowDrag,
    MainWindowResize(ResizeDirection),
    MainWindowMinimize,
    MainWindowToggleMaximize,
    MainWindowClose,
    ThemeChanged(bool),
    QuotaMembershipDetected {
        source: String,
        kind: String,
        detail: String,
    },
    RestoreSavedSession,
    RequestExit,
    ConfirmQuit {
        save_windows: bool,
        dont_ask_again: bool,
    },
    SwitchFast,
    UpdateSub,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyTarget {
    Builtin(u16),
    ExternalPort(u16),
    ExternalTun,
}

impl ProxyTarget {
    fn port(self) -> Option<u16> {
        match self {
            Self::Builtin(p) | Self::ExternalPort(p) => Some(p),
            Self::ExternalTun => None,
        }
    }

    fn is_builtin(self) -> bool {
        matches!(self, Self::Builtin(_))
    }
}

#[derive(Debug, Clone, Default, Serialize)]
struct EgressGeoStatus {
    country_code: Option<String>,
    country_name: Option<String>,
    latency_ms: Option<u32>,
}

fn map_iso_country_to_cn(code: &str) -> String {
    match code.trim().to_ascii_uppercase().as_str() {
        "JP" => "日本",
        "US" => "美国",
        "SG" => "新加坡",
        "TW" => "台湾",
        "HK" => "香港",
        "MO" => "澳门",
        "KR" => "韩国",
        "GB" | "UK" => "英国",
        "DE" => "德国",
        "FR" => "法国",
        "NL" => "荷兰",
        "CA" => "加拿大",
        "AU" => "澳大利亚",
        "NZ" => "新西兰",
        "CN" => "中国",
        "IN" => "印度",
        "MY" => "马来西亚",
        "TH" => "泰国",
        "VN" => "越南",
        "PH" => "菲律宾",
        "ID" => "印度尼西亚",
        "CH" => "瑞士",
        "SE" => "瑞典",
        "NO" => "挪威",
        "FI" => "芬兰",
        "DK" => "丹麦",
        "IT" => "意大利",
        "ES" => "西班牙",
        "PT" => "葡萄牙",
        "IE" => "爱尔兰",
        "BE" => "比利时",
        "AT" => "奥地利",
        "PL" => "波兰",
        "CZ" => "捷克",
        "TR" => "土耳其",
        "AE" => "阿联酋",
        "IL" => "以色列",
        "BR" => "巴西",
        "AR" => "阿根廷",
        "MX" => "墨西哥",
        "RU" => "俄罗斯",
        "ZA" => "南非",
        other => return other.to_string(),
    }
    .to_string()
}

fn parse_cloudflare_trace_country(body: &str) -> Option<String> {
    for line in body.lines() {
        if let Some(val) = line.trim().strip_prefix("loc=") {
            let code = val.trim().to_ascii_uppercase();
            if code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()) {
                return Some(code);
            }
        }
    }
    None
}

fn parse_country_is_json(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let code = v.get("country")?.as_str()?.trim().to_ascii_uppercase();
    if code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        Some(code)
    } else {
        None
    }
}

async fn probe_egress_geo_latency(proxy_port: Option<u16>) -> Option<EgressGeoStatus> {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("Easy2AGY/{}", APP_VERSION))
        .timeout(Duration::from_secs(4));
    if let Some(p) = proxy_port {
        if let Ok(pr) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p)) {
            builder = builder.proxy(pr);
        }
    }
    let client = builder.build().ok()?;

    // Run Clash-standard lightweight HTTP 204 latency ping & egress-IP country lookup in parallel!
    let ping_fut = async {
        let t = Instant::now();
        match client
            .get("http://www.gstatic.com/generate_204")
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(r) if r.status().as_u16() == 204 || r.status().is_success() => {
                Some(t.elapsed().as_millis().clamp(1, 9999) as u32)
            }
            _ => None,
        }
    };

    let geo_fut = async {
        let t0 = Instant::now();
        if let Ok(resp) = client.get("https://www.cloudflare.com/cdn-cgi/trace").send().await {
            let ms = t0.elapsed().as_millis().clamp(1, 9999) as u32;
            if resp.status().is_success() {
                if let Ok(txt) = resp.text().await {
                    if let Some(code) = parse_cloudflare_trace_country(&txt) {
                        return Some((code, ms));
                    }
                }
            }
        }
        let t1 = Instant::now();
        if let Ok(resp) = client.get("https://api.country.is/").send().await {
            let ms = t1.elapsed().as_millis().clamp(1, 9999) as u32;
            if resp.status().is_success() {
                if let Ok(txt) = resp.text().await {
                    if let Some(code) = parse_country_is_json(&txt) {
                        return Some((code, ms));
                    }
                }
            }
        }
        None
    };

    let (ping_ms, geo_res) = tokio::join!(ping_fut, geo_fut);
    let (code, geo_ms) = geo_res?;
    Some(EgressGeoStatus {
        country_name: Some(map_iso_country_to_cn(&code)),
        country_code: Some(code),
        latency_ms: Some(ping_ms.unwrap_or(geo_ms)),
    })
}

#[derive(Clone)]
struct DailyController {
    token: String,
    server_port: Arc<RwLock<u16>>,
    current_exe: PathBuf,
    install_dir: PathBuf,
    preset: Arc<RwLock<PresetConfig>>,
    local_state: Arc<RwLock<LocalState>>,
    mihomo: Arc<Mutex<MihomoManager>>,
    proxy_guard: Arc<Mutex<Option<std::process::Child>>>,
    progress: Arc<RwLock<ProgressState>>,
    latest_agy: Arc<RwLock<Option<AntigravityReleaseInfo>>>,
    app_update: Arc<RwLock<AppUpdateInfo>>,
    quota_status: Arc<RwLock<AgyQuotaStatus>>,
    dismissed_quota_sig: Arc<RwLock<Option<String>>>,
    manual_builtin_override: Arc<AtomicBool>,
    remote_auth: Arc<RemoteAuthManager>,
    cached_local_agy: Arc<RwLock<Option<(Instant, AntigravityLocalInfo)>>>,
    cached_auth_status: Arc<RwLock<Option<(Instant, AuthStatusInfo)>>>,
    cached_autostart: Arc<AtomicBool>,
    egress_geo: Arc<RwLock<EgressGeoStatus>>,
    egress_last_checked: Arc<RwLock<Option<Instant>>>,
    egress_probe_inflight: Arc<AtomicBool>,
    logger: StructuredLogger,
    windows_snapshot: Arc<RwLock<Vec<ManagedWindowInfo>>>,
    event_cb: Arc<dyn Fn(AppEvent) + Send + Sync>,
}

impl DailyController {
    fn initialize(current_exe: PathBuf, event_cb: Arc<dyn Fn(AppEvent) + Send + Sync>) -> Self {
        Self::initialize_in_dir(current_exe, None, event_cb)
    }

    fn initialize_in_dir(
        current_exe: PathBuf,
        forced_install_dir: Option<PathBuf>,
        event_cb: Arc<dyn Fn(AppEvent) + Send + Sync>,
    ) -> Self {
        let is_isolated_test = forced_install_dir.is_some();
        let exe_dir = current_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let install_dir = if let Some(forced) = forced_install_dir {
            forced
        } else if exe_dir.join("data").join("state.json").exists() {
            exe_dir.clone()
        } else if let Some(ptr) = InstallPointer::load() {
            if ptr.install_dir.exists() {
                ptr.install_dir
            } else {
                exe_dir.clone()
            }
        } else {
            exe_dir.clone()
        };

        let (preset, _, _) = bundle::load_preset(&current_exe, Some(&install_dir));
        let mut local_state = LocalState::load(&install_dir)
            .unwrap_or_else(|| LocalState::new_installed(install_dir.clone(), &preset));
        let prev_accts = local_state.accounts.clone();
        local_state.sanitize_accounts(Some(&install_dir));
        if local_state.accounts != prev_accts {
            let _ = local_state.save();
        }
        if !is_isolated_test {
            local_state.auto_start_on_login = is_login_autostart_enabled();
            let backup_path = install_dir.join("data").join("proxy_backup.json");
            register_active_proxy_backup(&backup_path);
            let _ = recover_stale_proxy_if_needed(&backup_path);
        }
        let initial_autostart = local_state.auto_start_on_login;

        let logger = StructuredLogger::new(&install_dir);
        let token: String = rand::thread_rng()
            .sample_iter(&rand::distributions::Alphanumeric)
            .take(32)
            .map(char::from)
            .collect();

        let gh_repo = local_state.effective_github_repo(&preset);
        let init_update = AppUpdateInfo {
            current_version: APP_VERSION.to_string(),
            github_repo: gh_repo,
            ..Default::default()
        };

        let ws = if is_isolated_test {
            ensure_family_workspace_isolated(&install_dir, &preset.family_workspace_name)
        } else {
            ensure_family_workspace(&install_dir, &preset.family_workspace_name)
        };
        logger.ok(
            "CORE",
            format!(
                "Easy2AGY v{} 启动就绪 · 工作区 {}",
                APP_VERSION,
                ws.display()
            ),
        );

        Self {
            token,
            server_port: Arc::new(RwLock::new(0)),
            current_exe,
            install_dir: install_dir.clone(),
            preset: Arc::new(RwLock::new(preset)),
            local_state: Arc::new(RwLock::new(local_state)),
            mihomo: Arc::new(Mutex::new(MihomoManager::new(install_dir))),
            proxy_guard: Arc::new(Mutex::new(None)),
            progress: Arc::new(RwLock::new(ProgressState::default())),
            latest_agy: Arc::new(RwLock::new(None)),
            app_update: Arc::new(RwLock::new(init_update)),
            quota_status: Arc::new(RwLock::new(detect_agy_quota_from_logs())),
            dismissed_quota_sig: Arc::new(RwLock::new(None)),
            manual_builtin_override: Arc::new(AtomicBool::new(false)),
            remote_auth: Arc::new(RemoteAuthManager::new()),
            cached_local_agy: Arc::new(RwLock::new(None)),
            cached_auth_status: Arc::new(RwLock::new(None)),
            cached_autostart: Arc::new(AtomicBool::new(initial_autostart)),
            egress_geo: Arc::new(RwLock::new(EgressGeoStatus::default())),
            egress_last_checked: Arc::new(RwLock::new(None)),
            egress_probe_inflight: Arc::new(AtomicBool::new(false)),
            logger,
            windows_snapshot: Arc::new(RwLock::new(Vec::new())),
            event_cb,
        }
    }

    async fn clear_egress_geo(&self) {
        *self.egress_geo.write().await = EgressGeoStatus::default();
        *self.egress_last_checked.write().await = None;
    }

    fn spawn_egress_geo_refresh(&self, force: bool) {
        let ctrl = self.clone();
        tokio::spawn(async move {
            if !force {
                let fresh = ctrl
                    .egress_last_checked
                    .read()
                    .await
                    .map(|t| t.elapsed() < Duration::from_secs(90))
                    .unwrap_or(false);
                if fresh && ctrl.egress_geo.read().await.country_code.is_some() {
                    return;
                }
            }
            if ctrl
                .egress_probe_inflight
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let proxy_port = ctrl.active_proxy_port().await;
            let has_proxy = proxy_port.is_some() || ctrl.should_yield_to_external_proxy().await.is_some();
            if has_proxy {
                if let Some(geo) = probe_egress_geo_latency(proxy_port).await {
                    *ctrl.egress_geo.write().await = geo;
                    *ctrl.egress_last_checked.write().await = Some(Instant::now());
                }
            } else {
                *ctrl.egress_geo.write().await = EgressGeoStatus::default();
                *ctrl.egress_last_checked.write().await = None;
            }
            ctrl.egress_probe_inflight.store(false, Ordering::SeqCst);
        });
    }

    async fn active_proxy_port(&self) -> Option<u16> {
        {
            let mut m = self.mihomo.lock().await;
            if m.is_running() {
                return Some(m.mixed_port);
            }
        }
        let yield_on = self.local_state.read().await.yield_to_external_proxy;
        if yield_on {
            if let Some(ext) = detect_active_external_proxy() {
                return ext.port;
            }
        }
        None
    }

    async fn should_yield_to_external_proxy(&self) -> Option<ExternalProxyInfo> {
        if self.manual_builtin_override.load(Ordering::Relaxed) {
            return None;
        }
        if !self.local_state.read().await.yield_to_external_proxy {
            return None;
        }
        detect_active_external_proxy()
    }

    fn emit(&self, ev: AppEvent) {
        (self.event_cb)(ev);
    }

    fn proxy_backup_path(&self) -> PathBuf {
        self.install_dir.join("data").join("proxy_backup.json")
    }

    async fn ensure_proxy_guard_running(&self) {
        let mut g = self.proxy_guard.lock().await;
        let already_alive = g
            .as_mut()
            .map(|child| matches!(child.try_wait(), Ok(None)))
            .unwrap_or(false);
        if already_alive {
            return;
        }
        let backup = self.proxy_backup_path();
        if let Some(child) = spawn_proxy_guard(&self.current_exe, &backup, &self.install_dir) {
            *g = Some(child);
        }
    }

    async fn stop_proxy_guard(&self) {
        let mut g = self.proxy_guard.lock().await;
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    async fn invalidate_local_agy_cache(&self) {
        *self.cached_local_agy.write().await = None;
    }

    async fn invalidate_auth_cache(&self) {
        *self.cached_auth_status.write().await = None;
    }

    async fn get_local_antigravity_cached(
        &self,
        preferred_dir: Option<&Path>,
        force: bool,
    ) -> AntigravityLocalInfo {
        const TTL: Duration = Duration::from_secs(45);
        if !force {
            let hit = {
                let guard = self.cached_local_agy.read().await;
                guard.as_ref().and_then(|(ts, info)| {
                    if ts.elapsed() < TTL {
                        Some(info.clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(info) = hit {
                return info;
            }
        }
        let pref = preferred_dir.map(Path::to_path_buf);
        let root = self.install_dir.clone();
        let fresh = tokio::task::spawn_blocking(move || {
            detect_local_antigravity(pref.as_deref(), Some(&root))
        })
        .await
        .unwrap_or_default();
        *self.cached_local_agy.write().await = Some((Instant::now(), fresh.clone()));
        fresh
    }

    async fn get_auth_status_cached(&self, force: bool) -> AuthStatusInfo {
        const TTL: Duration = Duration::from_secs(600);
        if !force {
            let (hit, was_empty) = {
                let guard = self.cached_auth_status.read().await;
                match guard.as_ref() {
                    Some((ts, info)) if ts.elapsed() < TTL => (Some(info.clone()), false),
                    Some(_) => (None, false),
                    None => (None, true),
                }
            };
            if let Some(info) = hit {
                return info;
            }
            if was_empty {
                // Non-blocking cold path: return lightweight CLI-presence check immediately
                // and refresh full `agy login --status` in background so UI & RAM stay instant!
                let cli_opt = find_agy_cli(&self.install_dir);
                let quick = AuthStatusInfo {
                    cli_installed: cli_opt.is_some(),
                    cli_path: cli_opt.as_ref().map(|p| p.display().to_string()),
                    signed_in: false,
                    account_email: None,
                    status_text: if cli_opt.is_some() {
                        "正在检测授权状态...".into()
                    } else {
                        "尚未准备内部 AGY 引擎".into()
                    },
                };
                *self.cached_auth_status.write().await = Some((Instant::now(), quick.clone()));
                if cli_opt.is_some() {
                    let ctrl = self.clone();
                    tokio::spawn(async move {
                        let root = ctrl.install_dir.clone();
                        let fresh = tokio::task::spawn_blocking(move || check_auth_status(&root))
                            .await
                            .unwrap_or_default();
                        *ctrl.cached_auth_status.write().await = Some((Instant::now(), fresh));
                    });
                }
                return quick;
            }
        }
        let root = self.install_dir.clone();
        let fresh = tokio::task::spawn_blocking(move || check_auth_status(&root))
            .await
            .unwrap_or_default();
        *self.cached_auth_status.write().await = Some((Instant::now(), fresh.clone()));
        fresh
    }

    async fn cleanup_before_exit(&self) {
        self.remote_auth.cancel().await;
        let had_builtin = {
            let mut m = self.mihomo.lock().await;
            let running = m.is_running();
            m.stop();
            running
        };
        let bak = self.proxy_backup_path();
        let should_restore = bak.exists()
            || read_current_system_proxy()
                .map(|c| c.enabled && looks_like_easy2agy_proxy(&c.server))
                .unwrap_or(false);
        if should_restore {
            let _ = restore_system_proxy(&bak);
        }
        self.stop_proxy_guard().await;
        if had_builtin || should_restore {
            self.logger.info("CORE", "已安全关闭加速并恢复系统正常网络");
        } else {
            self.logger.info("CORE", "已安全退出（未改动外部代理设置）");
        }
    }

    async fn record_switched_fast_node(&self, node: &str) {
        let mut st = self.local_state.write().await;
        st.auto_route_mode = false;
        st.selected_node = Some(node.to_string());
        let _ = st.save();
    }

    async fn restore_saved_node_if_manual(&self) {
        let (is_auto, saved_node) = {
            let st = self.local_state.read().await;
            (st.auto_route_mode, st.selected_node.clone())
        };
        if is_auto {
            return;
        }
        let Some(node) = saved_node.filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let sel_res = {
            let m = self.mihomo.lock().await;
            m.select_proxy("AI-Select", &node).await
        };
        match sel_res {
            Ok(_) => {
                self.logger
                    .info("PROXY", format!("已保持手动固定线路 -> {}", node));
            }
            Err(e) => {
                self.logger.warn(
                    "PROXY",
                    format!("原固定线路「{}」不可用（{}），已自动切回智能优选", node, e),
                );
                let _ = self.mihomo.lock().await.reset_to_auto().await;
                let mut st = self.local_state.write().await;
                st.auto_route_mode = true;
                st.selected_node = None;
                let _ = st.save();
            }
        }
    }

    fn spawn_background_delay_warmup(&self) {
        let ctrl = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let count = {
                let mut m = ctrl.mihomo.lock().await;
                m.warm_up_ai_auto_delays().await
            };
            if count > 0 {
                ctrl.logger.info("PROXY", format!("后台已完成 {} 个合规节点延迟预热", count));
            }
        });
    }

    async fn boot_services(&self) {
        // 1. Trigger a fast background GitHub update check right at startup
        let upd_ctrl = self.clone();
        tokio::spawn(async move {
            let auto_check = upd_ctrl.local_state.read().await.auto_check_update_on_start;
            if auto_check {
                let _ = upd_ctrl.check_app_update_now().await;
            }
        });

        // 1b. If user already runs Clash Verge / FlClash / Mihomo Party / v2rayN, peacefully yield & reuse it!
        if let Some(ext) = self.should_yield_to_external_proxy().await {
            self.logger.ok(
                "PROXY",
                format!(
                    "检测到本机已运行 {}（{}），自动避让复用外部代理，不抢占系统代理",
                    ext.app_name, ext.server
                ),
            );
            self.spawn_egress_geo_refresh(true);
            let ext_port = ext.port;
            let _ = self.apply_remote_config_if_configured(ext_port).await;
            if let Ok(rel) = fetch_latest_official_release(ext_port).await {
                *self.latest_agy.write().await = Some(rel);
            }
            let need_recheck = {
                let u = self.app_update.read().await;
                u.last_checked.is_none() || u.last_error.is_some()
            };
            if need_recheck && self.local_state.read().await.auto_check_update_on_start {
                let _ = self.check_app_update_now().await;
            }
            return;
        }

        let preset = self.preset.read().await.clone();
        let state = self.local_state.read().await.clone();

        let (has_cached_provider, stale) = {
            let m = self.mihomo.lock().await;
            let p = m.provider_path();
            let cached_ok = std::fs::metadata(&p)
                .map(|meta| meta.len() > 200)
                .unwrap_or(false);
            let is_stale = state
                .last_sub_update
                .map(|t| (Utc::now() - t).num_hours() >= preset.auto_update_hours.max(1) as i64)
                .unwrap_or(true);
            (cached_ok, is_stale)
        };

        if has_cached_provider {
            // Instant-connect path: start Mihomo immediately from cached provider.yaml (zero 22s block!)
            match self.ensure_proxy_running().await {
                Ok(port) => {
                    self.logger
                        .ok("PROXY", format!("本地加速引擎已极速启动（端口 {}）", port));
                    self.spawn_background_delay_warmup();
                    self.spawn_egress_geo_refresh(true);
                }
                Err(e) => self.logger.warn("PROXY", format!("启动加速引擎失败：{}", e)),
            }

            let proxy_port = self.active_proxy_port().await;
            let remote_changed = self
                .apply_remote_config_if_configured(proxy_port)
                .await
                .unwrap_or(false);
            let eff_sub = {
                let p = self.preset.read().await.clone();
                self.local_state.read().await.effective_subscription_url(&p)
            };
            if (stale || remote_changed) && !eff_sub.is_empty() {
                let bg = self.clone();
                tokio::spawn(async move {
                    match bg.refresh_subscription(true).await {
                        Ok(r) => {
                            bg.logger.ok(
                                "PROXY",
                                format!(
                                    "后台已同步最新订阅：{} 个合规节点 / 共 {} 个",
                                    r.non_hk_estimate, r.node_count_estimate
                                ),
                            );
                            bg.spawn_background_delay_warmup();
                        }
                        Err(e) => bg.logger.warn("PROXY", format!("后台更新订阅失败（沿用本地缓存）：{}", e)),
                    }
                });
            }
        } else {
            // Fresh install: no provider.yaml yet — pull remote config & subscription first, then start
            let _ = self.apply_remote_config_if_configured(None).await;
            let eff_sub = {
                let p = self.preset.read().await.clone();
                self.local_state.read().await.effective_subscription_url(&p)
            };
            if !eff_sub.is_empty() {
                match self.refresh_subscription(false).await {
                    Ok(r) => self.logger.ok(
                        "PROXY",
                        format!(
                            "订阅已同步：{} 个合规节点 / 共 {} 个",
                            r.non_hk_estimate, r.node_count_estimate
                        ),
                    ),
                    Err(e) => self.logger.warn("PROXY", format!("启动拉取订阅失败：{}", e)),
                }
            }
            match self.ensure_proxy_running().await {
                Ok(port) => {
                    self.logger
                        .ok("PROXY", format!("本地加速引擎已托管（端口 {}）", port));
                    self.spawn_background_delay_warmup();
                    self.spawn_egress_geo_refresh(true);
                }
                Err(e) => self.logger.warn("PROXY", format!("等待订阅配置或引擎启动：{}", e)),
            }
        }

        let proxy_port = self.active_proxy_port().await;

        if let Ok(rel) = fetch_latest_official_release(proxy_port).await {
            *self.latest_agy.write().await = Some(rel);
        }

        // Re-check GitHub Releases through the now-active proxy if the initial check hadn't succeeded yet
        let need_recheck = {
            let u = self.app_update.read().await;
            u.last_checked.is_none() || u.last_error.is_some()
        };
        if need_recheck && self.local_state.read().await.auto_check_update_on_start {
            let _ = self.check_app_update_now().await;
        }
    }

    async fn check_app_update_now(&self) -> Result<AppUpdateInfo> {
        let preset = self.preset.read().await.clone();
        let state = self.local_state.read().await.clone();
        let Some(repo) = state.effective_github_repo(&preset) else {
            let mut cur = self.app_update.write().await;
            cur.current_version = APP_VERSION.to_string();
            cur.github_repo = None;
            cur.update_available = false;
            return Ok(cur.clone());
        };

        let proxy_port = self.active_proxy_port().await;

        match check_github_release(&repo, proxy_port).await {
            Ok(info) => {
                if info.update_available {
                    self.logger.ok(
                        "UPDATE",
                        format!(
                            "发现 GitHub 新版本 {}（仓库 {}），可一键同步升级",
                            info.latest_tag.as_deref().unwrap_or(""),
                            repo
                        ),
                    );
                } else {
                    self.logger.info(
                        "UPDATE",
                        format!("GitHub 同步检查完成（{}）：当前 v{} 已是最新", repo, APP_VERSION),
                    );
                }
                *self.app_update.write().await = info.clone();
                Ok(info)
            }
            Err(e) => {
                let msg = e.to_string();
                self.logger.warn("UPDATE", format!("检查 GitHub 更新失败：{}", msg));
                let mut cur = self.app_update.write().await;
                cur.current_version = APP_VERSION.to_string();
                cur.github_repo = Some(repo);
                cur.last_error = Some(msg.clone());
                Err(e)
            }
        }
    }

    async fn apply_remote_config_if_configured(&self, proxy_port: Option<u16>) -> Result<bool> {
        let preset = self.preset.read().await.clone();
        let mut state = self.local_state.read().await.clone();
        let Some(url) = state.effective_remote_config_url(&preset) else {
            return Ok(false);
        };
        let mut b = reqwest::Client::builder()
            .user_agent(format!("Easy2AGY/{}", APP_VERSION))
            .timeout(Duration::from_secs(12));
        if let Some(p) = proxy_port {
            b = b.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", p))?);
        }
        let remote: RemoteConfigUpdate = b.build()?.get(&url).send().await?.error_for_status()?.json().await?;
        let mut changed = false;
        if let Some(sub) = remote.subscription_url.filter(|s| !s.trim().is_empty()) {
            if state.custom_subscription_url.as_deref() != Some(sub.trim()) {
                state.custom_subscription_url = Some(sub.trim().to_string());
                changed = true;
            }
        }
        if let Some(bsub) = remote.backup_subscription_url.filter(|s| !s.trim().is_empty()) {
            state.custom_backup_subscription_url = Some(bsub.trim().to_string());
            changed = true;
        }
        if let Some(repo) = remote.github_repo.as_deref().and_then(normalize_github_repo) {
            if state.custom_github_repo.as_deref() != Some(repo.as_str()) {
                state.custom_github_repo = Some(repo);
                changed = true;
            }
        }
        if remote.notice != state.remote_notice {
            state.remote_notice = remote.notice;
            changed = true;
        }
        if let Some(extra) = remote.extra_proxy_domains {
            self.preset.write().await.extra_proxy_domains = extra;
            changed = true;
        }
        if changed {
            let _ = state.save();
            *self.local_state.write().await = state;
            self.logger.ok("UPDATE", "已同步远程配置更新");
        }
        Ok(changed)
    }

    async fn refresh_subscription(&self, reload_if_running: bool) -> Result<SubscriptionFetchResult> {
        let preset = self.preset.read().await.clone();
        let state = self.local_state.read().await.clone();
        let sub_url = state.effective_subscription_url(&preset);
        let backup_url = state.effective_backup_url(&preset);

        let (provider_path, was_running) = {
            let mut m = self.mihomo.lock().await;
            let running = m.is_running();
            (m.provider_path(), running)
        };
        let proxy_port = self.active_proxy_port().await;

        let res = fetch_and_save_subscription(
            &sub_url,
            backup_url.as_deref(),
            &provider_path,
            proxy_port,
        )
        .await?;

        {
            let mut st = self.local_state.write().await;
            st.last_sub_update = Some(Utc::now());
            if res.userinfo.is_some() {
                st.sub_userinfo = res.userinfo.clone();
            }
            let _ = st.save();
        }

        if reload_if_running && was_running {
            let routing = self.local_state.read().await.routing_mode;
            {
                let m = self.mihomo.lock().await;
                let _ = m.reload(&preset, routing).await;
            }
            self.restore_saved_node_if_manual().await;
        }
        Ok(res)
    }

    async fn ensure_proxy_running(&self) -> Result<u16> {
        Ok(self.ensure_proxy_ready(false).await?.port().unwrap_or(0))
    }

    async fn ensure_proxy_ready(&self, force_builtin: bool) -> Result<ProxyTarget> {
        if !force_builtin {
            if let Some(ext) = self.should_yield_to_external_proxy().await {
                return Ok(match ext.port {
                    Some(p) => ProxyTarget::ExternalPort(p),
                    None => ProxyTarget::ExternalTun,
                });
            }
        }
        let preset = self.preset.read().await.clone();
        let routing = self.local_state.read().await.routing_mode;
        let (port, just_started) = {
            let mut m = self.mihomo.lock().await;
            if !m.is_running() {
                if !m.core_exe_path().exists() {
                    m.ensure_binary(&self.current_exe, self.progress.clone())
                        .await?;
                }
                if !m.provider_path().exists() {
                    drop(m);
                    self.refresh_subscription(false).await?;
                    let mut m2 = self.mihomo.lock().await;
                    m2.start(&preset, routing).await?;
                    (m2.mixed_port, true)
                } else {
                    m.start(&preset, routing).await?;
                    (m.mixed_port, true)
                }
            } else {
                (m.mixed_port, false)
            }
        };
        if just_started {
            self.restore_saved_node_if_manual().await;
        }
        enable_system_proxy(port, &self.proxy_backup_path())?;
        self.ensure_proxy_guard_running().await;
        Ok(ProxyTarget::Builtin(port))
    }

    fn build_account_views(&self, state: &LocalState) -> Vec<AccountView> {
        state
            .accounts
            .iter()
            .enumerate()
            .map(|(idx, acc)| {
                let has_cookies =
                    !state.account_signed_out && has_webview_session_cookies(&self.install_dir, &acc.id);
                let signed_in = !state.account_signed_out && (acc.email.is_some() || has_cookies);
                AccountView {
                    id: acc.id.clone(),
                    email: acc.email.clone(),
                    display_name: acc.display_name.clone(),
                    label: acc.display_label(signed_in),
                    short_tag: acc.short_tag(),
                    signed_in,
                    is_primary: idx == 0,
                }
            })
            .collect()
    }

    fn format_account_for_window(&self, state: &LocalState, acc: &AccountProfile) -> String {
        if state.accounts.len() <= 1 {
            return String::new();
        }
        let has_cookies = has_webview_session_cookies(&self.install_dir, &acc.id);
        acc.short_tag()
            .unwrap_or_else(|| acc.display_label(acc.email.is_some() || has_cookies))
    }

    async fn resolve_active_email_for_support(&self) -> (String, String, Option<String>) {
        let st = self.local_state.read().await;
        let acc = st.active_account();
        let acc_id = acc.id.clone();
        let acc_label = self.format_account_for_window(&st, &acc);
        let mut email = acc.email.clone().filter(|s| !s.trim().is_empty());
        drop(st);
        if email.is_none() {
            let auth = self.get_auth_status_cached(false).await;
            email = auth.account_email.filter(|s| !s.trim().is_empty());
        }
        (acc_id, acc_label, email)
    }

    async fn build_windows_list(&self) -> Vec<ManagedWindowInfo> {
        let mut list = Vec::new();
        let procs = detect_running_processes();
        list.push(ManagedWindowInfo {
            id: "agy-desktop".into(),
            kind: "antigravity".into(),
            account_id: "desktop".into(),
            account_label: String::new(),
            title: "Antigravity".into(),
            visible: procs.antigravity_running,
            always_on_top: false,
            files: Vec::new(),
            created_at: String::new(),
            closeable: false,
        });
        let dynamic = self.windows_snapshot.read().await.clone();
        list.extend(dynamic);
        list
    }

    async fn snapshot(&self) -> DailyStatus {
        let preset = self.preset.read().await.clone();
        let state = self.local_state.read().await.clone();
        let mihomo_status = {
            let mut m = self.mihomo.lock().await;
            m.query_status().await
        };
        let local_agy = self
            .get_local_antigravity_cached(state.agy_install_dir.as_deref(), false)
            .await;
        let auth_status = self.get_auth_status_cached(false).await;
        let latest = self.latest_agy.read().await.clone();
        let update_available = match (local_agy.version.as_deref(), latest.as_ref()) {
            (Some(cur), Some(rel)) => compare_semver(cur, &rel.version) < 0,
            _ => false,
        };
        let eff_sub = state.effective_subscription_url(&preset);
        let eff_backup = state.effective_backup_url(&preset).map(|u| redact_url(&u));
        let eff_remote = state.effective_remote_config_url(&preset).map(|u| redact_url(&u));
        let eff_gh = state.effective_github_repo(&preset);
        let windows = self.build_windows_list().await;
        let account_views = self.build_account_views(&state);
        let active_view = account_views
            .iter()
            .find(|a| a.id == state.active_account_id)
            .or_else(|| account_views.first());
        let active_account_label = active_view
            .map(|a| a.label.clone())
            .unwrap_or_else(|| "未登录 Google".to_string());
        let active_account_signed_in = active_view.map(|a| a.signed_in).unwrap_or(false);

        let has_saved_session = state
            .saved_window_session
            .as_ref()
            .map(|s| !s.windows.is_empty())
            .unwrap_or(false);
        let external_proxy = if !mihomo_status.running {
            detect_active_external_proxy()
        } else {
            None
        };
        let egress_geo = if mihomo_status.running || external_proxy.is_some() {
            self.egress_geo.read().await.clone()
        } else {
            EgressGeoStatus::default()
        };

        DailyStatus {
            app_version: APP_VERSION.to_string(),
            platform: if cfg!(target_os = "macos") {
                "macos".to_string()
            } else {
                "windows".to_string()
            },
            app_title: preset.app_title,
            greeting: preset.greeting,
            remote_notice: state.remote_notice,
            redacted_subscription: redact_url(&eff_sub),
            redacted_backup_subscription: eff_backup,
            redacted_remote_config: eff_remote,
            github_repo: eff_gh,
            routing_mode: state.routing_mode,
            minimize_to_tray: state.minimize_to_tray,
            auto_heal_proxy: state.auto_heal_proxy,
            auto_route_mode: state.auto_route_mode,
            yield_to_external_proxy: state.yield_to_external_proxy,
            external_proxy,
            egress_country: egress_geo.country_name,
            egress_country_code: egress_geo.country_code,
            egress_latency_ms: egress_geo.latency_ms,
            auto_start_on_login: self.cached_autostart.load(Ordering::Relaxed),
            floating_helper_enabled: state.floating_helper_enabled,
            auto_check_update_on_start: state.auto_check_update_on_start,
            seen_changelog_version: state.seen_changelog_version.clone(),
            dismissed_update_tag: state.dismissed_update_tag.clone(),
            current_changelog_title: CURRENT_CHANGELOG_TITLE.to_string(),
            current_changelog_items: CURRENT_CHANGELOG_ITEMS.iter().map(|s| s.to_string()).collect(),
            exit_save_mode: state.exit_save_mode,
            has_saved_session,
            support_email: SUPPORT_EMAIL.to_string(),
            accounts: account_views,
            active_account_id: state.active_account_id.clone(),
            active_account_label,
            active_account_signed_in,
            sub_userinfo_summary: state.sub_userinfo.as_ref().map(|i| i.summary_cn()),
            sub_used_gb: state
                .sub_userinfo
                .as_ref()
                .map(|i| (i.used_bytes() as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0),
            sub_total_gb: state
                .sub_userinfo
                .as_ref()
                .filter(|i| i.total > 0)
                .map(|i| (i.total as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0),
            sub_expired: state.sub_userinfo.as_ref().map(|i| i.is_expired()).unwrap_or(false),
            sub_out_of_traffic: state
                .sub_userinfo
                .as_ref()
                .map(|i| i.is_out_of_traffic())
                .unwrap_or(false),
            last_sub_update: state
                .last_sub_update
                .map(|t| t.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string()),
            mihomo: mihomo_status,
            antigravity: local_agy,
            latest_agy_version: latest.map(|r| r.version),
            agy_update_available: update_available,
            app_update: self.app_update.read().await.clone(),
            quota: self.quota_status.read().await.clone(),
            auth_status,
            remote_login: self.remote_auth.get_state().await,
            progress: self.progress.read().await.clone(),
            windows,
            bridge_port: *self.server_port.read().await,
        }
    }

    async fn build_ai_diag_bundle(&self) -> serde_json::Value {
        let snap = self.snapshot().await;
        let logs = self.logger.recent(Some("ALL"), 60);
        serde_json::json!({
            "schema": "easy2agy.diag.v3",
            "generated_at": Utc::now().to_rfc3339(),
            "app_version": snap.app_version,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "github_repo": snap.github_repo,
            "update_available": snap.app_update.update_available,
            "latest_tag": snap.app_update.latest_tag,
            "routing_mode": snap.routing_mode,
            "auto_route_mode": snap.auto_route_mode,
            "auto_heal_proxy": snap.auto_heal_proxy,
            "auto_start_on_login": snap.auto_start_on_login,
            "mihomo": {
                "running": snap.mihomo.running,
                "version": snap.mihomo.mihomo_version,
                "mixed_port": snap.mihomo.mixed_port,
                "active_node": snap.mihomo.active_node,
                "active_delay_ms": snap.mihomo.active_delay_ms,
                "eligible_nodes": snap.mihomo.eligible_node_count,
                "total_nodes": snap.mihomo.total_node_count,
                "last_error": snap.mihomo.last_error,
            },
            "antigravity": snap.antigravity,
            "quota": snap.quota,
            "windows": snap.windows,
            "subscription": snap.redacted_subscription,
            "recent_logs": logs,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
struct AccountView {
    id: String,
    email: Option<String>,
    display_name: Option<String>,
    label: String,
    short_tag: Option<String>,
    signed_in: bool,
    is_primary: bool,
}

#[derive(Serialize)]
struct DailyStatus {
    app_version: String,
    platform: String,
    app_title: String,
    greeting: String,
    remote_notice: Option<String>,
    redacted_subscription: String,
    redacted_backup_subscription: Option<String>,
    redacted_remote_config: Option<String>,
    github_repo: Option<String>,
    routing_mode: RoutingMode,
    minimize_to_tray: bool,
    auto_heal_proxy: bool,
    auto_route_mode: bool,
    yield_to_external_proxy: bool,
    external_proxy: Option<ExternalProxyInfo>,
    egress_country: Option<String>,
    egress_country_code: Option<String>,
    egress_latency_ms: Option<u32>,
    auto_start_on_login: bool,
    floating_helper_enabled: bool,
    auto_check_update_on_start: bool,
    seen_changelog_version: Option<String>,
    dismissed_update_tag: Option<String>,
    current_changelog_title: String,
    current_changelog_items: Vec<String>,
    exit_save_mode: ExitSaveMode,
    has_saved_session: bool,
    support_email: String,
    accounts: Vec<AccountView>,
    active_account_id: String,
    active_account_label: String,
    active_account_signed_in: bool,
    sub_userinfo_summary: Option<String>,
    sub_used_gb: Option<f64>,
    sub_total_gb: Option<f64>,
    sub_expired: bool,
    sub_out_of_traffic: bool,
    last_sub_update: Option<String>,
    mihomo: MihomoRuntimeStatus,
    antigravity: AntigravityLocalInfo,
    latest_agy_version: Option<String>,
    agy_update_available: bool,
    app_update: AppUpdateInfo,
    quota: AgyQuotaStatus,
    auth_status: AuthStatusInfo,
    remote_login: RemoteLoginState,
    progress: ProgressState,
    windows: Vec<ManagedWindowInfo>,
    bridge_port: u16,
}

#[derive(Serialize)]
struct ApiResp<T: Serialize> {
    ok: bool,
    message: Option<String>,
    data: Option<T>,
}

fn ok_json<T: Serialize>(data: T, msg: Option<String>) -> Json<ApiResp<T>> {
    Json(ApiResp { ok: true, message: msg, data: Some(data) })
}

fn err_json<T: Serialize>(msg: impl Into<String>) -> Json<ApiResp<T>> {
    Json(ApiResp { ok: false, message: Some(msg.into()), data: None })
}

fn check_auth(headers: &HeaderMap, token: &str) -> Result<(), StatusCode> {
    if headers.get("x-easy2agy-token").and_then(|v| v.to_str().ok()) == Some(token) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Deserialize)]
struct IndexQ {
    token: Option<String>,
}

async fn handle_index(
    State(c): State<Arc<DailyController>>,
    Query(q): Query<IndexQ>,
) -> impl IntoResponse {
    if q.token.as_deref() != Some(c.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Html("<h1>Unauthorized</h1>".to_string()));
    }
    (StatusCode::OK, Html(APP_HTML.replace("__EASY2AGY_TOKEN__", &c.token)))
}

async fn handle_status(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.snapshot().await, None))
}

// ==================== PROXY & SUBSCRIPTION ====================

async fn handle_proxy_start(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.manual_builtin_override.store(true, Ordering::Relaxed);
    match c.ensure_proxy_ready(true).await {
        Ok(target) => {
            let p = target.port().unwrap_or(17890);
            c.logger.ok("PROXY", format!("内置加速引擎已手动接管（端口 {}）", p));
            c.spawn_egress_geo_refresh(true);
            Ok(ok_json(c.snapshot().await, Some("已切换为内置线路".into())))
        }
        Err(e) => {
            c.manual_builtin_override.store(false, Ordering::Relaxed);
            c.logger.err("PROXY", format!("启动加速失败：{}", e));
            Ok(err_json(e.to_string()))
        }
    }
}

async fn handle_proxy_stop(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.manual_builtin_override.store(false, Ordering::Relaxed);
    c.cleanup_before_exit().await;
    c.clear_egress_geo().await;
    if c.should_yield_to_external_proxy().await.is_some() {
        c.spawn_egress_geo_refresh(true);
    }
    Ok(ok_json(c.snapshot().await, Some("已关闭加速并恢复正常网络".into())))
}

async fn handle_probe_egress(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<EgressGeoStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let proxy_port = c.active_proxy_port().await;
    let has_proxy = proxy_port.is_some() || c.should_yield_to_external_proxy().await.is_some();
    if !has_proxy {
        c.clear_egress_geo().await;
        return Ok(ok_json(EgressGeoStatus::default(), None));
    }
    if let Some(geo) = probe_egress_geo_latency(proxy_port).await {
        *c.egress_geo.write().await = geo.clone();
        *c.egress_last_checked.write().await = Some(Instant::now());
        return Ok(ok_json(geo, None));
    }
    Ok(ok_json(c.egress_geo.read().await.clone(), None))
}

async fn handle_switch_fast(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match c.ensure_proxy_ready(false).await {
        Ok(target) if target.is_builtin() => {}
        Ok(_) => {
            return Ok(ok_json(
                c.snapshot().await,
                Some("当前网络已畅通，无需切换；如需使用内置线路请点「改用内置线路」".into()),
            ));
        }
        Err(e) => return Ok(err_json(e.to_string())),
    }
    let res = c.mihomo.lock().await.switch_to_next_fast_node().await;
    match res {
        Ok((n, ms)) => {
            c.record_switched_fast_node(&n).await;
            c.spawn_egress_geo_refresh(true);
            c.logger.ok("PROXY", format!("已切换至高速合规节点：{} ({}ms)", n, ms));
            Ok(ok_json(c.snapshot().await, Some(format!("已切至高速线路：{} ({}ms)", n, ms))))
        }
        Err(e) => {
            c.logger.warn("PROXY", format!("自动切线失败：{}", e));
            Ok(err_json(e.to_string()))
        }
    }
}

async fn handle_progress(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<ProgressState>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.progress.read().await.clone(), None))
}

async fn handle_test_all_nodes(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match c.ensure_proxy_ready(false).await {
        Ok(target) if target.is_builtin() => {}
        Ok(_) => {
            return Ok(ok_json(
                c.snapshot().await,
                Some("当前网络已畅通；如需测速内置节点请先点「改用内置线路」".into()),
            ));
        }
        Err(e) => return Ok(err_json(e.to_string())),
    }
    let res = c
        .mihomo
        .lock()
        .await
        .test_all_nodes_latency_with_progress(c.progress.clone())
        .await;
    match res {
        Ok(st) => {
            let alive = st.nodes.iter().filter(|n| n.delay_ms.is_some()).count();
            c.logger.ok("PROXY", format!("全节点测速完成：{}/{} 可用", alive, st.nodes.len()));
            Ok(ok_json(
                c.snapshot().await,
                Some(format!("测速完成：{} / {} 个节点可用", alive, st.nodes.len())),
            ))
        }
        Err(e) => {
            easy2agy::mihomo::set_progress(&c.progress, false, "", "", 0).await;
            Ok(err_json(e.to_string()))
        }
    }
}

#[derive(Deserialize)]
struct TestSubReq {
    url: String,
}

async fn handle_test_sub(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<TestSubReq>,
) -> Result<Json<ApiResp<SubscriptionFetchResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match test_subscription_url(&req.url).await {
        Ok(r) => {
            let mut msg = format!(
                "验证通过（{}）：共 {} 个节点，{} 个合规节点",
                r.format_label, r.node_count_estimate, r.non_hk_estimate
            );
            if let Some(ref u) = r.userinfo {
                msg.push_str(&format!(" · {}", u.summary_cn()));
            }
            Ok(ok_json(r, Some(msg)))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize)]
struct NodeReq {
    node: String,
}

async fn handle_select_node(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<NodeReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let builtin_running = c.mihomo.lock().await.is_running();
    if !builtin_running {
        return Ok(err_json("内置加速当前未运行，请先点「开启」或「改用内置」后再选节点"));
    }
    let is_auto = req.node == "AI-Auto";
    let res = {
        let m = c.mihomo.lock().await;
        if is_auto {
            m.reset_to_auto().await
        } else {
            m.select_proxy("AI-Select", &req.node).await
        }
    };
    match res {
        Ok(_) => {
            {
                let mut st = c.local_state.write().await;
                st.auto_route_mode = is_auto;
                st.selected_node = if is_auto { None } else { Some(req.node.clone()) };
                let _ = st.save();
            }
            if is_auto {
                c.logger.ok("PROXY", "已恢复自动优选最快合规线路");
            } else {
                c.logger.info("PROXY", format!("已手动固定线路 -> {}", req.node));
            }
            c.spawn_egress_geo_refresh(true);
            Ok(ok_json(
                c.snapshot().await,
                Some(if is_auto { "已恢复自动优选".into() } else { format!("已固定线路：{}", req.node) }),
            ))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize)]
struct RoutingReq {
    mode: RoutingMode,
}

async fn handle_routing_mode(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<RoutingReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    {
        let mut st = c.local_state.write().await;
        st.routing_mode = req.mode;
        let _ = st.save();
    }
    let preset = c.preset.read().await.clone();
    let mut reloaded = false;
    {
        let mut m = c.mihomo.lock().await;
        if m.is_running() {
            let _ = m.reload(&preset, req.mode).await;
            reloaded = true;
        }
    }
    if reloaded {
        c.restore_saved_node_if_manual().await;
    }
    c.logger.info("PROXY", format!("分流模式切换为 {:?}", req.mode));
    Ok(ok_json(c.snapshot().await, Some("分流规则已切换".into())))
}

async fn handle_sub_update(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let proxy_port = c.active_proxy_port().await;
    let _ = c.apply_remote_config_if_configured(proxy_port).await;
    let res = c.refresh_subscription(true).await;
    if let Ok(rel) = fetch_latest_official_release(proxy_port).await {
        *c.latest_agy.write().await = Some(rel);
    }
    match res {
        Ok(r) => {
            c.logger.ok("PROXY", format!("订阅刷新成功：{}/{} 个合规节点", r.non_hk_estimate, r.node_count_estimate));
            Ok(ok_json(
                c.snapshot().await,
                Some(format!("订阅已更新：{} 个合规节点 / 共 {} 个", r.non_hk_estimate, r.node_count_estimate)),
            ))
        }
        Err(e) => {
            c.logger.err("PROXY", format!("刷新订阅失败：{}", e));
            Ok(err_json(e.to_string()))
        }
    }
}

#[derive(Deserialize)]
struct CustomSubReq {
    subscription_url: String,
    backup_subscription_url: Option<String>,
    remote_config_url: Option<String>,
}

async fn handle_set_custom_sub(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<CustomSubReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    if req.subscription_url.trim().is_empty() {
        return Ok(err_json("主订阅链接不能为空"));
    }
    {
        let mut st = c.local_state.write().await;
        st.custom_subscription_url = Some(req.subscription_url.trim().to_string());
        if let Some(b) = req.backup_subscription_url {
            st.custom_backup_subscription_url = if b.trim().is_empty() { None } else { Some(b.trim().to_string()) };
        }
        if let Some(r) = req.remote_config_url {
            st.custom_remote_config_url = if r.trim().is_empty() { None } else { Some(r.trim().to_string()) };
        }
        let _ = st.save();
    }
    match c.refresh_subscription(true).await {
        Ok(r) => {
            let _ = c.ensure_proxy_running().await;
            c.logger.ok("PROXY", format!("已更换订阅并生效：{}/{} 合规节点", r.non_hk_estimate, r.node_count_estimate));
            Ok(ok_json(
                c.snapshot().await,
                Some(format!("新订阅已生效（{} 个合规节点）", r.non_hk_estimate)),
            ))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

// ==================== GITHUB OTA SYNC & UPDATE ====================

async fn handle_update_status(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<AppUpdateInfo>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.app_update.read().await.clone(), None))
}

#[derive(Deserialize)]
struct RepoReq {
    github_repo: String,
}

async fn handle_set_github_repo(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<RepoReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let trimmed = req.github_repo.trim();
    let normalized = if trimmed.is_empty() {
        None
    } else {
        match normalize_github_repo(trimmed) {
            Some(r) => Some(r),
            None => return Ok(err_json("格式应为 用户名/仓库名，例如 quiverken1-crypto/easy2agy")),
        }
    };
    {
        let mut st = c.local_state.write().await;
        st.custom_github_repo = normalized.clone();
        let _ = st.save();
    }
    c.logger.info(
        "UPDATE",
        format!("GitHub 同步仓库已更新为：{}", normalized.as_deref().unwrap_or("(未绑定)")),
    );
    let _ = c.check_app_update_now().await;
    Ok(ok_json(c.snapshot().await, Some("GitHub 仓库已保存并完成检测".into())))
}

async fn handle_update_check(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match c.check_app_update_now().await {
        Ok(info) => {
            let msg = if info.update_available {
                format!("发现新版本 {}，可点击一键更新", info.latest_tag.as_deref().unwrap_or(""))
            } else if info.github_repo.is_none() {
                "尚未绑定 GitHub 仓库（可在设置中填入 用户名/仓库名）".into()
            } else {
                format!("当前 v{} 已是最新版本", APP_VERSION)
            };
            Ok(ok_json(c.snapshot().await, Some(msg)))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_update_apply(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let info = c.app_update.read().await.clone();
    if !info.update_available {
        return Ok(err_json("当前没有可安装的 GitHub 新版本"));
    }
    let proxy_port = c.active_proxy_port().await;
    c.logger.info(
        "UPDATE",
        format!("开始从 GitHub 下载并安装 {}", info.latest_tag.as_deref().unwrap_or("新版本")),
    );
    match download_and_stage_update(
        &c.install_dir,
        &c.current_exe,
        &info,
        proxy_port,
        c.progress.clone(),
    )
    .await
    {
        Ok(new_exe) => {
            c.logger.ok("UPDATE", "新版本替换完成，正在自动重启");
            let ctrl = c.clone();
            tokio::spawn(async move {
                ctrl.cleanup_before_exit().await;
                let _ = spawn_restarted_app(&new_exe);
                tokio::time::sleep(Duration::from_millis(180)).await;
                ctrl.emit(AppEvent::Quit);
            });
            Ok(ok_json(true, Some("更新包校验通过，正在自动重启至新版本...".into())))
        }
        Err(e) => {
            c.logger.err("UPDATE", format!("自动升级失败：{}", e));
            Ok(err_json(e.to_string()))
        }
    }
}

// ==================== ANTIGRAVITY & AUTH ====================

async fn launch_or_drive_antigravity(
    c: &Arc<DailyController>,
    prompt: Option<String>,
    files: Vec<PathBuf>,
    submit: bool,
) -> Result<String> {
    set_progress(
        &c.progress,
        true,
        "正在打开 Antigravity",
        "正在自动选择默认项目并同步工作区...",
        35,
    )
    .await;
    let proxy_port = match c.active_proxy_port().await {
        Some(p) => Some(p),
        None => {
            if c.should_yield_to_external_proxy().await.is_some() {
                None
            } else {
                let has_cached = {
                    let m = c.mihomo.lock().await;
                    std::fs::metadata(m.provider_path())
                        .map(|meta| meta.len() > 200)
                        .unwrap_or(false)
                };
                if has_cached {
                    tokio::time::timeout(Duration::from_secs(3), c.ensure_proxy_ready(false))
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .and_then(|t| t.port())
                } else {
                    None
                }
            }
        }
    };
    let state = c.local_state.read().await.clone();
    let preset = c.preset.read().await.clone();
    let local_agy = detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    if !local_agy.installed && cu::find_antigravity_desktop_window().is_none() {
        set_progress(&c.progress, false, "", "", 0).await;
        bail!("尚未检测到 Antigravity 客户端，请先点击首页「安装并打开 Antigravity」自动安装");
    }
    let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
    let _ = register_family_workspace_project_with_options(
        &ws,
        &preset.family_workspace_name,
        true,
    );
    let exe_opt = local_agy.exe_path.map(PathBuf::from);
    let ws_name = preset.family_workspace_name.clone();
    let cache_dir = c.install_dir.join("data").join("cu_cache");
    let joined = tokio::task::spawn_blocking(move || {
        cu::drive_antigravity_task(
            exe_opt.as_deref(),
            proxy_port,
            &ws,
            easy2agy::antigravity::EASY2AGY_PROJECT_ID,
            &ws_name,
            prompt.as_deref(),
            &files,
            submit,
            Some(&cache_dir),
        )
    })
    .await;
    set_progress(&c.progress, false, "", "", 0).await;
    let res = joined.map_err(|e| anyhow::anyhow!("唤起 Antigravity 任务异常：{}", e))??;
    c.logger.ok("AGY", format!("{} ({})", res.detail, res.method));
    Ok(res.detail)
}

async fn handle_agy_launch(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let state = c.local_state.read().await.clone();
    let local_agy =
        detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    if !local_agy.installed {
        let port = match c.ensure_proxy_running().await {
            Ok(p) => p,
            Err(e) => return Ok(err_json(e.to_string())),
        };
        match download_and_install_antigravity(
            &c.install_dir,
            &c.current_exe,
            port,
            c.progress.clone(),
        )
        .await
        {
            Ok(info) => {
                if let Some(ref p) = info.exe_path {
                    if let Some(parent) = Path::new(p).parent() {
                        let mut st = c.local_state.write().await;
                        st.agy_install_dir = Some(parent.to_path_buf());
                        let _ = st.save();
                    }
                }
                c.invalidate_local_agy_cache().await;
            }
            Err(e) => return Ok(err_json(e.to_string())),
        }
    }
    match launch_or_drive_antigravity(&c, None, Vec::new(), false).await {
        Ok(detail) => Ok(ok_json(c.snapshot().await, Some(detail))),
        Err(e) => {
            c.logger.warn("AGY", format!("启动 Antigravity 失败：{}", e));
            Ok(err_json(e.to_string()))
        }
    }
}

async fn handle_agy_update(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let port = match c.ensure_proxy_running().await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    match download_and_install_antigravity(
        &c.install_dir,
        &c.current_exe,
        port,
        c.progress.clone(),
    )
    .await
    {
        Ok(info) => {
            if let Some(ref p) = info.exe_path {
                if let Some(parent) = Path::new(p).parent() {
                    let mut st = c.local_state.write().await;
                    st.agy_install_dir = Some(parent.to_path_buf());
                    let _ = st.save();
                }
            }
            c.invalidate_local_agy_cache().await;
            c.logger.ok("AGY", format!("Antigravity 已升级至 v{}", info.version.as_deref().unwrap_or("最新")));
            Ok(ok_json(
                c.snapshot().await,
                Some(format!("已升级至最新版 v{}", info.version.as_deref().unwrap_or("最新"))),
            ))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_browser_login(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let port = match c.ensure_proxy_running().await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    if let Some(cli) = find_agy_cli(&c.install_dir) {
        if let Err(e) = launch_cli_browser_login(&cli, port) {
            return Ok(err_json(e.to_string()));
        }
        c.invalidate_auth_cache().await;
        return Ok(ok_json(c.snapshot().await, Some("已拉起浏览器登录页面".into())));
    }
    let state = c.local_state.read().await.clone();
    let preset = c.preset.read().await.clone();
    let local_agy =
        detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    if let Some(exe) = local_agy.exe_path {
        let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
        let _ = launch_antigravity(Path::new(&exe), (port > 0).then_some(port), Some(&ws));
        return Ok(ok_json(c.snapshot().await, Some("已打开客户端，在客户端内点 Sign in 登录即可".into())));
    }
    Ok(err_json("尚未安装 Antigravity 客户端，请先点击打开 Antigravity 自动安装"))
}

async fn handle_remote_start(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<RemoteLoginState>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let port = match c.ensure_proxy_running().await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let agy_exe = match ensure_agy_cli(&c.install_dir, Some(port), c.progress.clone()).await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    match c.remote_auth.start_no_browser_login(agy_exe, port).await {
        Ok(st) => Ok(ok_json(st, None)),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize)]
struct CodeReq {
    code: String,
}

async fn handle_remote_submit(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<CodeReq>,
) -> Result<Json<ApiResp<RemoteLoginState>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.invalidate_auth_cache().await;
    match c.remote_auth.submit_code(&req.code).await {
        Ok(st) => Ok(ok_json(st, None)),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_remote_cancel(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<RemoteLoginState>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.remote_auth.cancel().await;
    c.invalidate_auth_cache().await;
    Ok(ok_json(c.remote_auth.get_state().await, None))
}

// ==================== SHARED GOOGLE ACCOUNT SWITCHER ====================

#[derive(Deserialize)]
struct AccountSelectReq {
    id: String,
}

async fn handle_account_select(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<AccountSelectReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let label = {
        let mut st = c.local_state.write().await;
        st.sanitize_accounts(Some(&c.install_dir));
        let Some(acc) = st.accounts.iter().find(|a| a.id == req.id).cloned() else {
            return Ok(err_json("未找到该账号"));
        };
        st.active_account_id = acc.id.clone();
        st.account_signed_out = false;
        let _ = st.save();
        let has_cookies = has_webview_session_cookies(&c.install_dir, &acc.id);
        acc.display_label(acc.email.is_some() || has_cookies)
    };
    c.logger.ok("ACCOUNT", format!("已切换当前登录账号 -> {}", label));
    Ok(ok_json(c.snapshot().await, Some(format!("已切换至 {}", label))))
}

async fn handle_account_add_login(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_running().await;
    let (acc_id, acc_label, cur_signed) = {
        let mut st = c.local_state.write().await;
        st.sanitize_accounts(Some(&c.install_dir));
        let cur = st.active_account();
        let cur_signed = !st.account_signed_out
            && (cur.email.is_some() || has_webview_session_cookies(&c.install_dir, &cur.id));
        if !cur_signed {
            // Current slot isn't logged in yet — just sign in directly to it!
            st.account_signed_out = false;
            let _ = st.save();
            (cur.id.clone(), cur.display_label(false), false)
        } else {
            // Create a fresh persistent Google session slot; auto-pruned if closed without signing in.
            let new_id = format!("acct_{}", rand::random::<u32>() % 100000);
            st.accounts.push(AccountProfile {
                id: new_id.clone(),
                email: None,
                display_name: None,
                label: String::new(),
                note: None,
            });
            st.active_account_id = new_id.clone();
            st.account_signed_out = false;
            let _ = st.save();
            (new_id, "登录其他账号".to_string(), true)
        }
    };
    c.logger.info("ACCOUNT", format!("打开 Google 登录窗口（slot={}, add_session={}）", acc_id, cur_signed));
    c.emit(AppEvent::OpenAccountLogin {
        account_id: acc_id,
        account_label: acc_label,
        add_session: cur_signed,
    });
    Ok(ok_json(
        c.snapshot().await,
        Some("已打开 Google 登录窗口，登录后自动识别账号并在全部窗体共用".into()),
    ))
}

async fn handle_accounts_refresh(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<AccountView>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.emit(AppEvent::RefreshAccountDetect);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let state = c.local_state.read().await.clone();
    Ok(ok_json(
        c.build_account_views(&state),
        Some("已刷新当前共用 Google 账号状态".into()),
    ))
}

#[derive(Deserialize)]
struct AccountRemoveReq {
    id: String,
}

async fn handle_account_remove(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<AccountRemoveReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let removed_label = {
        let mut st = c.local_state.write().await;
        st.sanitize_accounts(Some(&c.install_dir));
        if st.accounts.len() <= 1 {
            return Ok(err_json("至少保留一个登录槽位"));
        }
        let Some(pos) = st.accounts.iter().position(|a| a.id == req.id) else {
            return Ok(err_json("未找到该账号"));
        };
        let removed = st.accounts.remove(pos);
        if st.active_account_id == req.id {
            st.active_account_id = st.accounts[0].id.clone();
        }
        let _ = st.save();
        removed.display_label(true)
    };
    c.logger.info("ACCOUNT", format!("已移除切换账号记录：{}", removed_label));
    Ok(ok_json(
        c.snapshot().await,
        Some(format!("已移除 {}", removed_label)),
    ))
}

async fn handle_account_logout(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let prev_label = {
        let mut st = c.local_state.write().await;
        let active = st.active_account();
        let label = active.display_label(true);
        if let Some(acc) = st.accounts.iter_mut().find(|a| a.id == active.id) {
            acc.email = None;
            acc.display_name = None;
            acc.label.clear();
        }
        st.account_signed_out = true;
        st.sanitize_accounts(Some(&c.install_dir));
        let _ = st.save();
        label
    };
    c.logger.ok("ACCOUNT", format!("已退出当前 Google 账号：{}", prev_label));
    c.emit(AppEvent::LogoutAccount);
    let dir = c.install_dir.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(260)).await;
        clear_webview_session_cookies(&dir);
    });
    Ok(ok_json(
        c.snapshot().await,
        Some("已退出当前 Google 账号".into()),
    ))
}

#[derive(Deserialize)]
struct AccountLoginReq {
    id: Option<String>,
}

async fn handle_account_open_login(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<AccountLoginReq>>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_running().await;
    let target_id = body.and_then(|b| b.0.id);
    let (acc_id, acc_label, add_session) = {
        let mut st = c.local_state.write().await;
        let acc = if let Some(id) = target_id {
            st.accounts
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let signed = !st.account_signed_out
            && (acc.email.is_some() || has_webview_session_cookies(&c.install_dir, &acc.id));
        st.account_signed_out = false;
        let _ = st.save();
        (acc.id.clone(), acc.display_label(signed), signed)
    };
    c.logger.info("ACCOUNT", format!("打开 Google 登录窗口（{}）", acc_label));
    c.emit(AppEvent::OpenAccountLogin {
        account_id: acc_id,
        account_label: acc_label,
        add_session,
    });
    Ok(ok_json(
        true,
        Some("已打开 Google 登录窗口，登录一次后所有窗体通用".into()),
    ))
}

async fn handle_agy_cli_prepare(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let port_opt = match c.ensure_proxy_ready(false).await {
        Ok(t) => t.port(),
        Err(_) => c.active_proxy_port().await,
    };
    let agy_exe = match ensure_agy_cli(&c.install_dir, port_opt, c.progress.clone()).await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let auth = c.get_auth_status_cached(true).await;
    if !auth.signed_in {
        let port_for_login = port_opt.unwrap_or(0);
        let _ = launch_cli_browser_login(&agy_exe, port_for_login);
        c.invalidate_auth_cache().await;
        c.logger.ok("AGY", "已准备内部 agy 引擎并拉起官方浏览器授权");
        return Ok(ok_json(
            c.snapshot().await,
            Some("内部 AGY 引擎已就绪，请在弹出的浏览器中完成一次授权登录！".into()),
        ));
    }
    c.logger.ok("AGY", "内部 agy 引擎已就绪并完成授权");
    Ok(ok_json(c.snapshot().await, Some("内部 AGY 随身引擎已连接就绪！".into())))
}

// ==================== MULTI-WINDOW & AGY LOCAL CONTROL BRIDGE ====================

#[derive(Deserialize, Default)]
struct GeminiOpenReq {
    prompt: Option<String>,
    #[serde(default)]
    create_task: bool,
    #[serde(default)]
    toggle: bool,
    always_on_top: Option<bool>,
    account_id: Option<String>,
}

async fn handle_agent_gemini_open(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<GeminiOpenReq>>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_running().await;
    let req = body.map(|b| b.0).unwrap_or_default();
    let (acc_id, acc_win_label) = {
        let st = c.local_state.read().await;
        let acc = if let Some(ref id) = req.account_id {
            st.accounts.iter().find(|a| a.id == *id).cloned().unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let win_lb = c.format_account_for_window(&st, &acc);
        (acc.id, win_lb)
    };
    let mode_tag = if req.create_task { "task" } else { "chat" };
    c.logger.agy(
        "BRIDGE",
        format!(
            "展开 Gemini 外展侧窗 (mode={}, prompt={})",
            mode_tag,
            req.prompt.as_deref().unwrap_or("(无)")
        ),
    );
    c.emit(AppEvent::OpenGemini {
        prompt: req.prompt,
        create_task: req.create_task,
        toggle: req.toggle,
        always_on_top: req.always_on_top,
        account_id: Some(acc_id),
        account_label: Some(acc_win_label),
    });
    Ok(ok_json(true, Some("Gemini 外展侧窗已响应".into())))
}

#[derive(Deserialize, Default)]
struct TranslateOpenReq {
    text: Option<String>,
    #[serde(default)]
    toggle: bool,
    always_on_top: Option<bool>,
    account_id: Option<String>,
}

async fn handle_agent_translate_open(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<TranslateOpenReq>>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_running().await;
    let req = body.map(|b| b.0).unwrap_or_default();
    let (acc_id, acc_win_label) = {
        let st = c.local_state.read().await;
        let acc = if let Some(ref id) = req.account_id {
            st.accounts
                .iter()
                .find(|a| a.id == *id)
                .cloned()
                .unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let win_lb = c.format_account_for_window(&st, &acc);
        (acc.id, win_lb)
    };
    c.logger.agy(
        "BRIDGE",
        format!(
            "切换贴靠谷歌翻译侧窗 (toggle={}, text_len={})",
            req.toggle,
            req.text.as_deref().map(|s| s.len()).unwrap_or(0)
        ),
    );
    c.emit(AppEvent::OpenTranslate {
        text: req.text,
        toggle: req.toggle,
        always_on_top: req.always_on_top,
        account_id: acc_id,
        account_label: acc_win_label,
    });
    Ok(ok_json(true, Some("谷歌翻译侧窗已响应".into())))
}

async fn handle_agent_translate_clipboard(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let raw = tokio::task::spawn_blocking(read_text_from_clipboard)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Ok(err_json("剪贴板里暂时没有文字，先复制一段再试"));
    }
    let _ = c.ensure_proxy_running().await;
    let (acc_id, acc_win_label) = {
        let st = c.local_state.read().await;
        let acc = st.active_account();
        (acc.id.clone(), c.format_account_for_window(&st, &acc))
    };
    c.logger.agy(
        "BRIDGE",
        format!("读取剪贴板并翻译（{} 字）", trimmed.chars().count()),
    );
    c.emit(AppEvent::OpenTranslate {
        text: Some(trimmed),
        toggle: false,
        always_on_top: None,
        account_id: acc_id,
        account_label: acc_win_label,
    });
    Ok(ok_json(true, Some("已将剪贴板文字送入翻译侧窗".into())))
}

#[derive(Deserialize)]
struct BrowserOpenReq {
    url: String,
    title: Option<String>,
    account_id: Option<String>,
}

fn normalize_browser_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("请输入要打开的网址");
    }
    let candidate = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        bail!("仅支持打开 http 或 https 网页链接");
    } else {
        format!("https://{}", trimmed)
    };
    let parsed = url::Url::parse(&candidate).map_err(|_| anyhow::anyhow!("网址格式不正确"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("仅支持打开 http 或 https 网页链接");
    }
    Ok(parsed.to_string())
}

async fn handle_agent_browser_open(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<BrowserOpenReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let url = match normalize_browser_url(&req.url) {
        Ok(u) => u,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let _ = c.ensure_proxy_running().await;
    let (acc_id, acc_win_label) = {
        let st = c.local_state.read().await;
        let acc = if let Some(ref id) = req.account_id {
            st.accounts
                .iter()
                .find(|a| a.id == *id)
                .cloned()
                .unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let win_lb = c.format_account_for_window(&st, &acc);
        (acc.id, win_lb)
    };
    c.logger.info("BROWSER", format!("在共用浏览器中打开：{}", url));
    c.emit(AppEvent::OpenBrowser {
        url,
        title: req.title,
        account_id: acc_id,
        account_label: acc_win_label,
    });
    Ok(ok_json(true, Some("已在共用 Cookie 内置浏览器中打开".into())))
}

#[derive(Deserialize, Default)]
struct NotebookOpenReq {
    title: Option<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    pick_files: bool,
    account_id: Option<String>,
}

async fn handle_agent_notebooklm_open(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<NotebookOpenReq>>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_running().await;
    let req = body.map(|b| b.0).unwrap_or_default();
    let (acc_id, acc_win_label) = {
        let st = c.local_state.read().await;
        let acc = if let Some(ref id) = req.account_id {
            st.accounts.iter().find(|a| a.id == *id).cloned().unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let win_lb = c.format_account_for_window(&st, &acc);
        (acc.id, win_lb)
    };

    let mut file_paths: Vec<PathBuf> = req.files.iter().map(PathBuf::from).collect();
    if req.pick_files && file_paths.is_empty() {
        file_paths = tokio::task::spawn_blocking(|| pick_files_dialog("选择要导入学习笔记本的资料"))
            .await
            .unwrap_or_default();
    }

    let mut staged_names: Vec<String> = Vec::new();
    let mut staged_folder: Option<String> = None;
    if !file_paths.is_empty() {
        let ws_name = c.preset.read().await.family_workspace_name.clone();
        let ws = ensure_family_workspace(&c.install_dir, &ws_name);
        if let Ok(staged) = stage_files_for_workspace(&ws, &file_paths, Some("导入 NotebookLM 学习笔记本")) {
            staged_names = staged.files.clone();
            staged_folder = Some(staged.staged_dir.clone());
            open_folder_in_explorer(Path::new(&staged.staged_dir));
        }
    }

    c.logger.agy(
        "BRIDGE",
        format!(
            "单开独立 NotebookLM 窗体 (标题={}, 文件数={})",
            req.title.as_deref().unwrap_or("默认"),
            staged_names.len()
        ),
    );
    c.emit(AppEvent::SpawnNotebook {
        title: req.title.clone(),
        url: None,
        files: staged_names.clone(),
        account_id: Some(acc_id),
        account_label: Some(acc_win_label),
    });

    Ok(ok_json(
        serde_json::json!({
            "opened": true,
            "files": staged_names,
            "staged_dir": staged_folder,
        }),
        Some(if staged_names.is_empty() {
            "已新开独立 NotebookLM 窗体".into()
        } else {
            format!("已新开 NotebookLM 并准备好 {} 份文件，直接拖入右侧窗口即可导入", staged_names.len())
        }),
    ))
}

#[derive(Deserialize)]
struct WinActReq {
    id: String,
    action: String,
}

async fn handle_agent_window_action(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<WinActReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    if req.id == "agy-desktop" {
        c.emit(AppEvent::LaunchAgy);
        return Ok(ok_json(true, Some("正在置前 Antigravity".into())));
    }
    let msg = if req.action == "close" {
        Some("已关闭并移除该窗口".into())
    } else {
        None
    };
    c.emit(AppEvent::WindowAction {
        id: req.id,
        action: req.action,
    });
    Ok(ok_json(true, msg))
}

async fn handle_agent_windows(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<ManagedWindowInfo>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.build_windows_list().await, None))
}

#[derive(Deserialize, Default)]
struct UiControlReq {
    navigate: Option<String>,
    theme: Option<String>,
    scale: Option<String>,
    spotlight_id: Option<String>,
    open_tool: Option<String>,
    #[serde(default)]
    show_main: bool,
}

async fn handle_agent_ui_control(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<UiControlReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.logger.agy(
        "BRIDGE",
        format!(
            "前端调控 navigate={:?} theme={:?} scale={:?} open_tool={:?}",
            req.navigate, req.theme, req.scale, req.open_tool
        ),
    );
    c.emit(AppEvent::UiControl {
        navigate: req.navigate,
        theme: req.theme,
        scale: req.scale,
        spotlight_id: req.spotlight_id,
        open_tool: req.open_tool,
        show_main: req.show_main,
    });
    Ok(ok_json(true, Some("前端界面指令已执行".into())))
}

#[derive(Deserialize)]
struct QuotaReq {
    limit_reached: bool,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    source: Option<String>,
    message: Option<String>,
    reset_hint: Option<String>,
}

async fn handle_agent_quota(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<QuotaReq>,
) -> Result<Json<ApiResp<AgyQuotaStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let kind_val = req.kind.clone().or_else(|| {
        if req.limit_reached {
            Some("quota".into())
        } else {
            None
        }
    });
    let is_membership = kind_val.as_deref() == Some("membership");
    let next = AgyQuotaStatus {
        limit_reached: req.limit_reached,
        kind: kind_val,
        source: req.source.or_else(|| {
            if req.limit_reached {
                Some("antigravity".into())
            } else {
                None
            }
        }),
        message: req.message.or_else(|| {
            if req.limit_reached {
                Some(if is_membership {
                    "检测到当前账号会员权益已失效或过期".into()
                } else {
                    "Antigravity 当前周期额度已达上限".into()
                })
            } else {
                None
            }
        }),
        reset_hint: req.reset_hint.or_else(|| {
            if req.limit_reached {
                Some(if is_membership {
                    "可用当前账号直接发邮件给 quiverken1@gmail.com 处理".into()
                } else {
                    "稍后自动恢复 · 可先用 Gemini 或发邮件反馈".into()
                })
            } else {
                None
            }
        }),
        detected_at: if req.limit_reached {
            Some(chrono::Local::now().format("%H:%M").to_string())
        } else {
            None
        },
    };
    let prev_sig = {
        let prev = c.quota_status.read().await;
        format!(
            "{}|{}|{}",
            prev.kind.as_deref().unwrap_or(""),
            prev.source.as_deref().unwrap_or(""),
            prev.message.as_deref().unwrap_or("")
        )
    };
    *c.quota_status.write().await = next.clone();
    if req.limit_reached {
        *c.dismissed_quota_sig.write().await = None;
        c.logger.warn(
            "QUOTA",
            next.message
                .as_deref()
                .unwrap_or("Antigravity 当前周期额度已达上限"),
        );
    } else {
        if prev_sig != "||" {
            *c.dismissed_quota_sig.write().await = Some(prev_sig);
        }
        c.logger.ok("QUOTA", "额度与权益提醒已清除");
    }
    Ok(ok_json(next, None))
}

#[derive(Deserialize)]
struct LogQ {
    level: Option<String>,
    limit: Option<usize>,
}

async fn handle_logs_get(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Query(q): Query<LogQ>,
) -> Result<Json<ApiResp<Vec<LogEntry>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.logger.recent(q.level.as_deref(), q.limit.unwrap_or(100)), None))
}

async fn handle_diag_bundle(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.build_ai_diag_bundle().await, None))
}

// ==================== FLOATING HELPER, UNIFIED ACTION EXECUTOR & AGY PLANNER ====================

#[derive(Deserialize)]
struct AssistReq {
    text: String,
}

#[derive(Deserialize)]
struct ExecuteActionsReq {
    actions: Vec<serde_json::Value>,
}

#[derive(Serialize)]
struct AssistRes {
    reply: String,
    trace: String,
    #[serde(default)]
    executed_actions: Vec<String>,
    #[serde(default)]
    need_agy_setup: bool,
    #[serde(default)]
    open_agy_desktop: bool,
    #[serde(default)]
    quota_limited: bool,
    #[serde(default)]
    membership_expired: bool,
}

/// Unified internal + Computer-Use engineering executor shared by:
/// 1) Floating helper fast-path,
/// 2) Internal `agy` CLI structured action plans,
/// 3) Direct `POST /api/agent/execute` & `POST /api/engineering/invoke` callers.
fn normalize_engineering_action(action: &serde_json::Value) -> (String, serde_json::Value) {
    if let Some(op) = action.get("op").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let params = action
            .get("params")
            .cloned()
            .filter(|v| v.is_object())
            .unwrap_or_else(|| action.clone());
        return (op.to_string(), params);
    }
    let legacy = action
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let mapped = match legacy {
        "ui_control" => "ui.control",
        "open_translate" => "window.open_translate",
        "open_gemini" => "window.open_gemini",
        "open_notebook" => "window.open_notebook",
        "open_browser" => "window.open_browser",
        "window_action" => {
            let act = action.get("action").and_then(|v| v.as_str()).unwrap_or("focus");
            match act {
                "close" => "window.close",
                "pin" => "window.pin",
                "toggle" => "window.toggle",
                _ => "window.focus",
            }
        }
        "proxy_heal" => "proxy.heal",
        "proxy_speedtest" => "proxy.speedtest",
        "proxy_auto_route" => "proxy.auto_route",
        "proxy_routing_mode" => "proxy.set_routing_mode",
        "proxy_toggle" => "proxy.toggle",
        "account_switch" => "account.switch",
        "account_login" => "account.login",
        "run_diag" => "diag.run",
        "diag_fix" => "diag.fix",
        "check_update" => "update.check",
        "apply_update" => "update.apply",
        "open_folder" => "folder.open",
        "toggle_setting" => "settings.set",
        "dismiss_quota" => "quota.dismiss",
        "launch_agy" => "agy.open_project",
        other => other,
    };
    (mapped.to_string(), action.clone())
}

async fn execute_engineering_op(
    c: &Arc<DailyController>,
    op: &str,
    params: &serde_json::Value,
) -> (String, Option<String>, Option<serde_json::Value>) {
    match op {
        "ui.control" => {
            let (tag, note) = execute_legacy_action(c, "ui_control", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "window.list" => {
            let wins = c.build_windows_list().await;
            let cnt = wins.len();
            (
                format!("window.list({})", cnt),
                Some(format!("当前监视窗共有 {} 个窗体。", cnt)),
                serde_json::to_value(&wins).ok(),
            )
        }
        "window.open_translate" => {
            let (tag, note) = execute_legacy_action(c, "open_translate", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "window.open_gemini" => {
            let (tag, note) = execute_legacy_action(c, "open_gemini", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "window.open_notebook" => {
            let (tag, note) = execute_legacy_action(c, "open_notebook", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "window.open_browser" => {
            let (tag, note) = execute_legacy_action(c, "open_browser", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "window.focus" | "window.close" | "window.pin" | "window.toggle" => {
            let act = op.strip_prefix("window.").unwrap_or("focus");
            let mut merged = params.clone();
            if let Some(obj) = merged.as_object_mut() {
                obj.insert("action".into(), serde_json::json!(act));
            }
            let (tag, note) = execute_legacy_action(c, "window_action", &merged).await;
            (tag, note, Some(serde_json::json!({"action": act})))
        }
        "proxy.status" => {
            let status = c.mihomo.lock().await.query_status().await;
            let msg = if status.running {
                format!(
                    "加速已开启 · 当前节点：{}{}",
                    status.active_node.as_deref().unwrap_or("自动优选"),
                    status.active_delay_ms.map(|d| format!("（{} ms）", d)).unwrap_or_default()
                )
            } else {
                "加速当前未开启。".to_string()
            };
            ("proxy.status".into(), Some(msg), serde_json::to_value(&status).ok())
        }
        "proxy.list_nodes" => {
            let _ = c.ensure_proxy_running().await;
            let status = c.mihomo.lock().await.query_status().await;
            let cnt = status.nodes.len();
            let supported = status.nodes.iter().filter(|n| n.region_supported).count();
            (
                format!("proxy.list_nodes({})", cnt),
                Some(format!("当前共有 {} 个节点（其中 {} 个支持 Google 与 AI）。", cnt, supported)),
                serde_json::to_value(&status.nodes).ok(),
            )
        }
        "proxy.select_node" => {
            let _ = c.ensure_proxy_running().await;
            let exact = params.get("node").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            let query = params.get("query").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
            let target_node: Option<String> = if let Some(n) = exact {
                Some(n.to_string())
            } else if let Some(q) = query {
                let status = c.mihomo.lock().await.query_status().await;
                let ql = q.to_lowercase();
                let mut candidates: Vec<_> = status
                    .nodes
                    .into_iter()
                    .filter(|n| {
                        let nl = n.name.to_lowercase();
                        let match_kw = nl.contains(&ql)
                            || (q == "日本" && (nl.contains("jp") || nl.contains("tokyo") || nl.contains("osaka") || nl.contains("东京")))
                            || (q == "新加坡" && (nl.contains("sg") || nl.contains("singapore") || nl.contains("狮城")))
                            || (q == "美国" && (nl.contains("us") || nl.contains("usa") || nl.contains("洛杉矶") || nl.contains("硅谷")))
                            || (q == "台湾" && (nl.contains("tw") || nl.contains("taiwan") || nl.contains("台北")))
                            || (q == "韩国" && (nl.contains("kr") || nl.contains("korea") || nl.contains("首尔")))
                            || (q == "欧洲" && (nl.contains("uk") || nl.contains("de") || nl.contains("fr") || nl.contains("nl") || nl.contains("英国") || nl.contains("德国")));
                        match_kw
                    })
                    .collect();
                candidates.sort_by_key(|n| (!n.region_supported, n.delay_ms.unwrap_or(99999)));
                candidates.first().map(|n| n.name.clone())
            } else {
                None
            };
            match target_node {
                Some(name) => {
                    let is_auto = name == "AI-Auto";
                    let sel_res = {
                        let m = c.mihomo.lock().await;
                        if is_auto {
                            m.reset_to_auto().await
                        } else {
                            m.select_proxy("AI-Select", &name).await
                        }
                    };
                    match sel_res {
                        Ok(_) => {
                            let mut st = c.local_state.write().await;
                            st.auto_route_mode = is_auto;
                            st.selected_node = if is_auto { None } else { Some(name.clone()) };
                            let _ = st.save();
                            c.logger.ok("PROXY", format!("工程接口切换节点 -> {}", name));
                            (
                                format!("proxy.select_node({})", name),
                                Some(format!("已为您切换到线路：{}", name)),
                                Some(serde_json::json!({"selected": name})),
                            )
                        }
                        Err(e) => ("proxy.select_node(err)".into(), Some(format!("切换节点失败：{}", e)), None),
                    }
                }
                None => (
                    "proxy.select_node(not_found)".into(),
                    Some("未找到匹配的地区节点，您可以打开「线路」页查看全部可用节点。".into()),
                    None,
                ),
            }
        }
        "proxy.heal" => {
            let (tag, note) = execute_legacy_action(c, "proxy_heal", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "proxy.speedtest" => {
            let (tag, note) = execute_legacy_action(c, "proxy_speedtest", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "proxy.auto_route" => {
            let (tag, note) = execute_legacy_action(c, "proxy_auto_route", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "proxy.set_routing_mode" => {
            let (tag, note) = execute_legacy_action(c, "proxy_routing_mode", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "proxy.toggle" => {
            let (tag, note) = execute_legacy_action(c, "proxy_toggle", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "proxy.refresh_subscription" => match c.refresh_subscription(true).await {
            Ok(r) => (
                "proxy.refresh_subscription(ok)".into(),
                Some(format!("订阅已更新：{} 个可用节点 / 共 {} 个。", r.non_hk_estimate, r.node_count_estimate)),
                serde_json::to_value(&r).ok(),
            ),
            Err(e) => ("proxy.refresh_subscription(err)".into(), Some(format!("刷新订阅失败：{}", e)), None),
        },
        "account.list" => {
            let st = c.local_state.read().await.clone();
            let views = c.build_account_views(&st);
            let cur = views.iter().find(|a| a.id == st.active_account_id).or_else(|| views.first());
            let msg = cur
                .map(|a| format!("当前账号状态：{}", a.label))
                .unwrap_or_else(|| "尚未登录 Google 账号。".into());
            ("account.list".into(), Some(msg), serde_json::to_value(&views).ok())
        }
        "account.login" => {
            let (tag, note) = execute_legacy_action(c, "account_login", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "account.switch" => {
            let (tag, note) = execute_legacy_action(c, "account_switch", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "account.logout" => {
            {
                let mut st = c.local_state.write().await;
                let active_id = st.active_account_id.clone();
                if let Some(acc) = st.accounts.iter_mut().find(|a| a.id == active_id) {
                    acc.email = None;
                    acc.display_name = None;
                    acc.label.clear();
                }
                st.account_signed_out = true;
                st.sanitize_accounts(Some(&c.install_dir));
                let _ = st.save();
            }
            c.emit(AppEvent::LogoutAccount);
            let dir = c.install_dir.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(260)).await;
                clear_webview_session_cookies(&dir);
            });
            (
                "account.logout".into(),
                Some("已为您退出当前 Google 账号。".into()),
                Some(serde_json::json!({"ok": true})),
            )
        }
        "folder.open" => {
            let (tag, note) = execute_legacy_action(c, "open_folder", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "diag.run" => {
            let (tag, note) = execute_legacy_action(c, "run_diag", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "diag.fix" => {
            let (tag, note) = execute_legacy_action(c, "diag_fix", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "update.check" => {
            let (tag, note) = execute_legacy_action(c, "check_update", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "update.apply" => {
            let (tag, note) = execute_legacy_action(c, "apply_update", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "settings.get" => {
            let st = c.local_state.read().await.clone();
            let obj = serde_json::json!({
                "auto_start_on_login": is_login_autostart_enabled(),
                "minimize_to_tray": st.minimize_to_tray,
                "auto_heal_proxy": st.auto_heal_proxy,
                "auto_route_mode": st.auto_route_mode,
                "floating_helper_enabled": st.floating_helper_enabled,
                "auto_check_update_on_start": st.auto_check_update_on_start,
                "routing_mode": st.routing_mode,
            });
            ("settings.get".into(), Some("已读取当前设置。".into()), Some(obj))
        }
        "settings.set" => {
            let (tag, note) = execute_legacy_action(c, "toggle_setting", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "quota.dismiss" => {
            let (tag, note) = execute_legacy_action(c, "dismiss_quota", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "logs.query" => {
            let level = params.get("level").and_then(|v| v.as_str()).unwrap_or("ALL");
            let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(50) as usize;
            let entries = c.logger.recent(Some(level), limit.clamp(1, 200));
            ("logs.query".into(), Some(format!("已返回 {} 条日志。", entries.len())), serde_json::to_value(&entries).ok())
        }
        "agy.ask" => {
            let prompt = params
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let files: Vec<PathBuf> = params
                .get("files")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let submit = params.get("submit").and_then(|v| v.as_bool()).unwrap_or(true);
            let ws_name = c.preset.read().await.family_workspace_name.clone();
            let ctrl = c.clone();
            tokio::spawn(async move {
                if let Err(e) = launch_or_drive_antigravity(&ctrl, prompt, files, submit).await {
                    ctrl.logger.warn("AGY", format!("执行 agy.ask 失败：{}", e));
                }
            });
            (
                "agy.ask".into(),
                Some(format!("已打开 Antigravity「{}」并自动填入后续任务执行。", ws_name)),
                Some(serde_json::json!({
                    "project_id": easy2agy::antigravity::EASY2AGY_PROJECT_ID,
                    "project_name": ws_name,
                    "submitted": submit,
                })),
            )
        }
        "agy.launch" | "agy.open_project" => {
            let prompt_opt = params
                .get("prompt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let ws_name = c.preset.read().await.family_workspace_name.clone();
            if let Some(p) = prompt_opt {
                let ctrl = c.clone();
                tokio::spawn(async move {
                    if let Err(e) = launch_or_drive_antigravity(&ctrl, Some(p), Vec::new(), true).await {
                        ctrl.logger.warn("AGY", format!("打开 Antigravity 并执行任务失败：{}", e));
                    }
                });
                return (
                    "agy.ask".into(),
                    Some(format!("已打开 Antigravity「{}」并自动填入后续任务执行。", ws_name)),
                    Some(serde_json::json!({
                        "project_id": easy2agy::antigravity::EASY2AGY_PROJECT_ID,
                        "project_name": ws_name,
                    })),
                );
            }
            let ws = ensure_family_workspace(&c.install_dir, &ws_name);
            let _ = register_family_workspace_project_with_options(&ws, &ws_name, true);
            c.emit(AppEvent::LaunchAgy);
            (
                "agy.open_project".into(),
                Some(format!("正在打开 Antigravity 并进入项目「{}」。", ws_name)),
                Some(serde_json::json!({
                    "project_id": easy2agy::antigravity::EASY2AGY_PROJECT_ID,
                    "project_name": ws_name,
                    "workspace": ws.display().to_string(),
                })),
            )
        }
        "agy.update" => {
            let port = match c.ensure_proxy_running().await {
                Ok(p) => p,
                Err(e) => return ("agy.update(err)".into(), Some(e.to_string()), None),
            };
            match download_and_install_antigravity(
                &c.install_dir,
                &c.current_exe,
                port,
                c.progress.clone(),
            )
            .await
            {
                Ok(info) => {
                    if let Some(ref p) = info.exe_path {
                        if let Some(parent) = Path::new(p).parent() {
                            let mut st = c.local_state.write().await;
                            st.agy_install_dir = Some(parent.to_path_buf());
                            let _ = st.save();
                        }
                    }
                    let ver = info.version.as_deref().unwrap_or("最新");
                    c.logger.ok("AGY", format!("工程接口升级 Antigravity -> v{}", ver));
                    (
                        "agy.update(ok)".into(),
                        Some(format!("Antigravity 已升级至最新版 v{}", ver)),
                        serde_json::to_value(&info).ok(),
                    )
                }
                Err(e) => ("agy.update(err)".into(), Some(e.to_string()), None),
            }
        }
        "agy.send_files" => {
            let paths: Vec<PathBuf> = params
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let instr = params.get("instruction").and_then(|v| v.as_str());
            match dispatch_files_to_antigravity(c, &paths, instr).await {
                Ok((staged, msg)) => (
                    format!("agy.send_files({})", staged.files.len()),
                    Some(msg),
                    serde_json::to_value(&staged).ok(),
                ),
                Err(e) => ("agy.send_files(err)".into(), Some(e.to_string()), None),
            }
        }
        // Computer-Use operations (UIA element localization + virtual clicks + visual screenshot assistance)
        "cu.list_windows" => {
            let wins = tokio::task::spawn_blocking(cu::list_desktop_windows)
                .await
                .unwrap_or_default();
            let preview: Vec<String> = wins.iter().take(6).map(|w| w.title.clone()).collect();
            (
                format!("cu.list_windows({})", wins.len()),
                Some(format!("检测到 {} 个可见窗口：{}", wins.len(), preview.join("、"))),
                serde_json::to_value(&wins).ok(),
            )
        }
        "cu.inspect_window" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let query = params.get("query").and_then(|v| v.as_str()).map(str::to_string);
            let max_el = params.get("max_elements").and_then(|v| v.as_u64()).unwrap_or(60) as usize;
            match tokio::task::spawn_blocking(move || -> Result<cu::WindowInspectResult> {
                let target = cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("未找到匹配的桌面窗口"))?;
                cu::inspect_window_elements(target.hwnd, query.as_deref(), max_el)
            })
            .await
            {
                Ok(Ok(rep)) => (
                    format!("cu.inspect_window({})", rep.elements.len()),
                    Some(format!("已在「{}」定位到 {} 个交互控件。", rep.window.title, rep.elements.len())),
                    serde_json::to_value(&rep).ok(),
                ),
                Ok(Err(e)) => ("cu.inspect_window(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.inspect_window(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.screenshot" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let annotate = params.get("annotate").and_then(|v| v.as_bool()).unwrap_or(false);
            let draw_grid = params.get("draw_grid").and_then(|v| v.as_bool()).unwrap_or(true);
            let install_dir = c.install_dir.clone();
            match tokio::task::spawn_blocking(move || -> Result<cu::ScreenshotResult> {
                let target_hwnd = if hwnd_opt.is_some() || process.is_some() || title_q.is_some() {
                    cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref()).map(|w| w.hwnd)
                } else {
                    None
                };
                let elems = if annotate {
                    target_hwnd
                        .and_then(|h| cu::inspect_window_elements(h, None, 40).ok())
                        .map(|r| r.elements)
                } else {
                    None
                };
                cu::capture_window_screenshot(&install_dir, target_hwnd, elems.as_deref(), draw_grid)
            })
            .await
            {
                Ok(Ok(shot)) => (
                    "cu.screenshot".into(),
                    Some(format!("已截取窗口画面（{}x{}）。", shot.width, shot.height)),
                    serde_json::to_value(&shot).ok(),
                ),
                Ok(Err(e)) => ("cu.screenshot(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.screenshot(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.click_element" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let query = params.get("query").and_then(|v| v.as_str()).map(str::to_string);
            let aid = params.get("automation_id").and_then(|v| v.as_str()).map(str::to_string);
            let ct = params.get("control_type").and_then(|v| v.as_str()).map(str::to_string);
            let idx = params.get("index").and_then(|v| v.as_u64()).map(|v| v as usize);
            let fallback = params.get("fallback_snapback").and_then(|v| v.as_bool()).unwrap_or(false);
            match tokio::task::spawn_blocking(move || -> Result<cu::CuActionResult> {
                let target = cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("未找到匹配的桌面窗口"))?;
                cu::click_element_in_window(
                    target.hwnd,
                    query.as_deref(),
                    aid.as_deref(),
                    ct.as_deref(),
                    idx,
                    fallback,
                )
            })
            .await
            {
                Ok(Ok(r)) => ("cu.click_element".into(), Some(r.detail.clone()), serde_json::to_value(&r).ok()),
                Ok(Err(e)) => ("cu.click_element(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.click_element(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.set_element_value" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let query = params.get("query").and_then(|v| v.as_str()).map(str::to_string);
            let aid = params.get("automation_id").and_then(|v| v.as_str()).map(str::to_string);
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let press_enter = params.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false);
            match tokio::task::spawn_blocking(move || -> Result<cu::CuActionResult> {
                let target = cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("未找到匹配的桌面窗口"))?;
                cu::set_element_value_in_window(target.hwnd, query.as_deref(), aid.as_deref(), &text, press_enter)
            })
            .await
            {
                Ok(Ok(r)) => ("cu.set_element_value".into(), Some(r.detail.clone()), serde_json::to_value(&r).ok()),
                Ok(Err(e)) => ("cu.set_element_value(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.set_element_value(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.virtual_click" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let x = params.get("x").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let y = params.get("y").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let button = params.get("button").and_then(|v| v.as_str()).unwrap_or("left").to_string();
            let clicks = params.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
            let mode = params.get("mode").and_then(|v| v.as_str()).unwrap_or("background").to_string();
            match tokio::task::spawn_blocking(move || cu::virtual_click_coords(hwnd_opt, x, y, &button, clicks, &mode)).await {
                Ok(Ok(r)) => ("cu.virtual_click".into(), Some(r.detail.clone()), serde_json::to_value(&r).ok()),
                Ok(Err(e)) => ("cu.virtual_click(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.virtual_click(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.type_text" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let press_enter = params.get("press_enter").and_then(|v| v.as_bool()).unwrap_or(false);
            match tokio::task::spawn_blocking(move || -> Result<cu::CuActionResult> {
                let target_hwnd = if hwnd_opt.is_some() || process.is_some() || title_q.is_some() {
                    cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref()).map(|w| w.hwnd)
                } else {
                    None
                };
                cu::type_text_into_window(target_hwnd, &text, press_enter)
            })
            .await
            {
                Ok(Ok(r)) => ("cu.type_text".into(), Some(r.detail.clone()), serde_json::to_value(&r).ok()),
                Ok(Err(e)) => ("cu.type_text(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.type_text(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.hotkey" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            let keys: Vec<String> = params
                .get("keys")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            match tokio::task::spawn_blocking(move || -> Result<cu::CuActionResult> {
                let target_hwnd = if hwnd_opt.is_some() || process.is_some() || title_q.is_some() {
                    cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref()).map(|w| w.hwnd)
                } else {
                    None
                };
                cu::send_hotkey(target_hwnd, &keys)
            })
            .await
            {
                Ok(Ok(r)) => ("cu.hotkey".into(), Some(r.detail.clone()), serde_json::to_value(&r).ok()),
                Ok(Err(e)) => ("cu.hotkey(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.hotkey(err)".into(), Some(e.to_string()), None),
            }
        }
        "cu.focus_window" => {
            let hwnd_opt = params.get("hwnd").and_then(|v| v.as_i64()).map(|v| v as isize);
            let process = params.get("process").and_then(|v| v.as_str()).map(str::to_string);
            let title_q = params.get("title_contains").and_then(|v| v.as_str()).map(str::to_string);
            match tokio::task::spawn_blocking(move || -> Result<String> {
                let target = cu::find_window(hwnd_opt, process.as_deref(), title_q.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("未找到匹配的桌面窗口"))?;
                cu::focus_window(target.hwnd)?;
                Ok(target.title)
            })
            .await
            {
                Ok(Ok(t)) => ("cu.focus_window".into(), Some(format!("已将「{}」切到前台。", t)), Some(serde_json::json!({"title": t}))),
                Ok(Err(e)) => ("cu.focus_window(err)".into(), Some(e.to_string()), None),
                Err(e) => ("cu.focus_window(err)".into(), Some(e.to_string()), None),
            }
        }
        _ => (format!("unknown({})", op), Some(format!("暂不支持该工程操作：{}", op)), None),
    }
}

async fn execute_agent_action(
    c: &Arc<DailyController>,
    action: &serde_json::Value,
) -> (String, Option<String>) {
    let (op, params) = normalize_engineering_action(action);
    let (tag, note, _) = execute_engineering_op(c, &op, &params).await;
    (tag, note)
}

async fn execute_legacy_action(
    c: &Arc<DailyController>,
    kind: &str,
    action: &serde_json::Value,
) -> (String, Option<String>) {
    match kind {
        "ui_control" => {
            let navigate = action.get("navigate").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let theme = action.get("theme").and_then(|v| v.as_str()).filter(|s| matches!(*s, "dark" | "light")).map(str::to_string);
            let scale = action.get("scale").and_then(|v| v.as_str()).filter(|s| matches!(*s, "normal" | "large")).map(str::to_string);
            let open_tool = action.get("open_tool").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let spotlight_id = action.get("spotlight_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
            let show_main = action.get("show_main").and_then(|v| v.as_bool()).unwrap_or(true);

            let mut parts = Vec::new();
            if let Some(ref nav) = navigate {
                parts.push(format!("navigate:{}", nav));
            }
            if let Some(ref t) = theme {
                parts.push(format!("theme:{}", t));
            }
            if let Some(ref s) = scale {
                parts.push(format!("scale:{}", s));
            }
            if let Some(ref ot) = open_tool {
                parts.push(format!("tool:{}", ot));
            }
            c.logger.agy("BRIDGE", format!("内部控制 ui_control ({})", parts.join(", ")));
            c.emit(AppEvent::UiControl {
                navigate,
                theme,
                scale,
                spotlight_id,
                open_tool,
                show_main,
            });
            (format!("ui_control({})", parts.join(",")), None)
        }
        "open_translate" => {
            let _ = c.ensure_proxy_running().await;
            let text = action.get("text").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let toggle = action.get("toggle").and_then(|v| v.as_bool()).unwrap_or(false);
            let always_on_top = action.get("always_on_top").and_then(|v| v.as_bool());
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            c.logger.agy("BRIDGE", format!("内部控制 open_translate (toggle={}, has_text={})", toggle, text.is_some()));
            c.emit(AppEvent::OpenTranslate {
                text,
                toggle,
                always_on_top,
                account_id: acc_id,
                account_label: acc_win_label,
            });
            ("open_translate".into(), Some("已为您展开一体式谷歌翻译侧窗。".into()))
        }
        "open_gemini" => {
            let _ = c.ensure_proxy_running().await;
            let prompt = action.get("prompt").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let create_task = action.get("create_task").and_then(|v| v.as_bool()).unwrap_or(false);
            let toggle = action.get("toggle").and_then(|v| v.as_bool()).unwrap_or(false);
            let always_on_top = action.get("always_on_top").and_then(|v| v.as_bool());
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            c.logger.agy("BRIDGE", format!("内部控制 open_gemini (task={}, toggle={})", create_task, toggle));
            c.emit(AppEvent::OpenGemini {
                prompt,
                create_task,
                toggle,
                always_on_top,
                account_id: Some(acc_id),
                account_label: Some(acc_win_label),
            });
            (
                format!("open_gemini(task={})", create_task),
                Some(if create_task {
                    "已按您的要求展开右侧 Gemini 外展侧窗并填好定时任务。".into()
                } else {
                    "已按您的要求展开右侧 Gemini 外展侧窗。".into()
                }),
            )
        }
        "open_notebook" => {
            let _ = c.ensure_proxy_running().await;
            let title = action.get("title").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let pick_files = action.get("pick_files").and_then(|v| v.as_bool()).unwrap_or(false);
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            let mut staged_names = Vec::new();
            if pick_files {
                let picked = tokio::task::spawn_blocking(|| pick_files_dialog("选择要导入 NotebookLM 的文件"))
                    .await
                    .unwrap_or_default();
                if !picked.is_empty() {
                    let ws_name = c.preset.read().await.family_workspace_name.clone();
                    let ws = ensure_family_workspace(&c.install_dir, &ws_name);
                    if let Ok(st) = stage_files_for_workspace(&ws, &picked, title.as_deref()) {
                        staged_names = st.files;
                        open_folder_in_explorer(Path::new(&st.staged_dir));
                    }
                }
            }
            c.emit(AppEvent::SpawnNotebook {
                title: title.or_else(|| Some("学习笔记本".into())),
                url: None,
                files: staged_names.clone(),
                account_id: Some(acc_id),
                account_label: Some(acc_win_label),
            });
            let note = if staged_names.is_empty() {
                "已为您单开一个新的 NotebookLM 独立窗体。".to_string()
            } else {
                format!("已单开 NotebookLM 并备好 {} 份资料，直接拖进窗口即可学习。", staged_names.len())
            };
            (format!("open_notebook(files={})", staged_names.len()), Some(note))
        }
        "open_browser" => {
            let raw_url = action.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
            match normalize_browser_url(raw_url) {
                Ok(url) => {
                    let _ = c.ensure_proxy_running().await;
                    let title = action.get("title").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    let (acc_id, acc_win_label) = {
                        let st = c.local_state.read().await;
                        let acc = st.active_account();
                        (acc.id.clone(), c.format_account_for_window(&st, &acc))
                    };
                    c.logger.info("BROWSER", format!("随身助手在共用浏览器打开：{}", url));
                    c.emit(AppEvent::OpenBrowser {
                        url: url.clone(),
                        title,
                        account_id: acc_id,
                        account_label: acc_win_label,
                    });
                    (format!("open_browser({})", url), Some(format!("已在内置浏览器中打开 {}（自动共用 Google 登录）", url)))
                }
                Err(e) => ("open_browser(invalid_url)".into(), Some(format!("无法打开网页：{}", e))),
            }
        }
        "window_action" => {
            let act = action.get("action").and_then(|v| v.as_str()).unwrap_or("focus").to_string();
            let target_id = action.get("id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let target_kind = action.get("kind").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());

            let resolved_id = if let Some(id) = target_id {
                Some(id)
            } else if let Some(k) = target_kind {
                if k == "antigravity" {
                    Some("agy-desktop".into())
                } else {
                    let snap = c.windows_snapshot.read().await;
                    snap.iter()
                        .find(|w| w.kind == k && w.visible)
                        .or_else(|| snap.iter().find(|w| w.kind == k))
                        .map(|w| w.id.clone())
                }
            } else {
                None
            };

            match resolved_id {
                Some(id) if id == "agy-desktop" => {
                    c.emit(AppEvent::LaunchAgy);
                    ("window_action(agy-desktop,focus)".into(), Some("正在为您置前 Antigravity 桌面端。".into()))
                }
                Some(id) => {
                    c.emit(AppEvent::WindowAction {
                        id: id.clone(),
                        action: act.clone(),
                    });
                    (format!("window_action({},{})", id, act), Some("已为您操作对应窗口。".into()))
                }
                None => {
                    ("window_action(not_found)".into(), Some("当前没有找到已打开的对应窗口。".into()))
                }
            }
        }
        "proxy_heal" => {
            match c.ensure_proxy_ready(false).await {
                Ok(t) if t.is_builtin() => {}
                Ok(_) => {
                    return (
                        "proxy_heal(external)".into(),
                        Some("当前已自动复用本机 Clash，请在 Clash 客户端中切换节点。".into()),
                    );
                }
                Err(e) => {
                    return ("proxy_heal(warn)".into(), Some(format!("切线遇到提示：{}", e)));
                }
            }
            match c.mihomo.lock().await.switch_to_next_fast_node().await {
                Ok((node, ms)) => {
                    c.record_switched_fast_node(&node).await;
                    c.logger.ok("PROXY", format!("随身助手自动切换节点 -> {} ({}ms)", node, ms));
                    ("proxy_heal(ok)".into(), Some(format!("已为您切换到更快的合规线路：{}（{} ms）。", node, ms)))
                }
                Err(e) => ("proxy_heal(warn)".into(), Some(format!("切线遇到提示：{}。建议打开线路页或设置刷新订阅。", e))),
            }
        }
        "proxy_speedtest" => {
            if c.should_yield_to_external_proxy().await.is_some() && !c.mihomo.lock().await.is_running() {
                return (
                    "proxy_speedtest(external)".into(),
                    Some("当前已自动复用本机 Clash，请在 Clash 中测速；如需测速内置节点可先在线路页点击「改用内置」。".into()),
                );
            }
            let ctrl = c.clone();
            tokio::spawn(async move {
                if matches!(ctrl.ensure_proxy_ready(false).await, Ok(t) if t.is_builtin()) {
                    let _ = ctrl
                        .mihomo
                        .lock()
                        .await
                        .test_all_nodes_latency_with_progress(ctrl.progress.clone())
                        .await;
                }
            });
            c.emit(AppEvent::UiControl {
                navigate: Some("network".into()),
                theme: None,
                scale: None,
                spotlight_id: Some("btnSpeedTest".into()),
                open_tool: None,
                show_main: true,
            });
            ("proxy_speedtest(started)".into(), Some("已为您启动全节点一键测速，顶部进度条与线路页会实时显示结果。".into()))
        }
        "proxy_auto_route" => {
            let res = c.mihomo.lock().await.reset_to_auto().await;
            match res {
                Ok(_) => {
                    let mut st = c.local_state.write().await;
                    st.auto_route_mode = true;
                    st.selected_node = None;
                    let _ = st.save();
                    c.logger.ok("PROXY", "随身助手已恢复自动优选最快合规线路");
                    ("proxy_auto_route(ok)".into(), Some("已为您恢复「自动优选」最快合规线路。".into()))
                }
                Err(e) => ("proxy_auto_route(err)".into(), Some(format!("恢复自动优选失败：{}", e))),
            }
        }
        "proxy_routing_mode" => {
            let mode_str = action.get("mode").and_then(|v| v.as_str()).unwrap_or("rule_social");
            let (mode, cn) = match mode_str {
                "smart_ai_only" => (RoutingMode::SmartAiOnly, "专注 AI"),
                "global_overseas" => (RoutingMode::GlobalOverseas, "全局海外"),
                _ => (RoutingMode::RuleSocial, "规则代理（推荐）"),
            };
            {
                let mut st = c.local_state.write().await;
                st.routing_mode = mode;
                let _ = st.save();
            }
            let preset = c.preset.read().await.clone();
            let mut reloaded = false;
            {
                let mut m = c.mihomo.lock().await;
                if m.is_running() {
                    let _ = m.reload(&preset, mode).await;
                    reloaded = true;
                }
            }
            if reloaded {
                c.restore_saved_node_if_manual().await;
            }
            c.logger.ok("PROXY", format!("随身助手切换分流模式 -> {:?}", mode));
            (format!("proxy_routing_mode({})", mode_str), Some(format!("已将分流规则切换为「{}」并生效。", cn)))
        }
        "proxy_toggle" => {
            let want_on = action.get("running").and_then(|v| v.as_bool()).unwrap_or(true);
            if want_on {
                match c.ensure_proxy_running().await {
                    Ok(p) => (format!("proxy_toggle(on:{})", p), Some("网络加速已开启并自动托管。".into())),
                    Err(e) => ("proxy_toggle(err)".into(), Some(format!("开启加速失败：{}", e))),
                }
            } else {
                c.cleanup_before_exit().await;
                ("proxy_toggle(off)".into(), Some("已暂停本地加速并恢复正常网络。".into()))
            }
        }
        "account_switch" => {
            let mut switched_to: Option<String> = None;
            let mut open_login_slot: Option<(String, String, bool)> = None;
            {
                let mut st = c.local_state.write().await;
                st.sanitize_accounts(Some(&c.install_dir));
                if st.accounts.len() >= 2 {
                    let cur_idx = st.accounts.iter().position(|a| a.id == st.active_account_id).unwrap_or(0);
                    let next_idx = (cur_idx + 1) % st.accounts.len();
                    let next = st.accounts[next_idx].clone();
                    st.active_account_id = next.id.clone();
                    let _ = st.save();
                    let signed = next.email.is_some() || has_webview_session_cookies(&c.install_dir, &next.id);
                    switched_to = Some(next.display_label(signed));
                } else {
                    let cur = st.active_account();
                    let cur_signed = cur.email.is_some() || has_webview_session_cookies(&c.install_dir, &cur.id);
                    open_login_slot = Some((cur.id.clone(), cur.display_label(cur_signed), cur_signed));
                }
            }
            if let Some(label) = switched_to {
                c.logger.ok("ACCOUNT", format!("随身助手已切换账号 -> {}", label));
                (format!("account_switch({})", label), Some(format!("已切换到 {}，全部内置窗体自动共用此登录态。", label)))
            } else if let Some((aid, alabel, add_session)) = open_login_slot {
                let _ = c.ensure_proxy_running().await;
                c.emit(AppEvent::OpenAccountLogin {
                    account_id: aid,
                    account_label: alabel,
                    add_session,
                });
                ("account_login".into(), Some("已打开共用 Google 登录窗口，登录一次后所有窗体自动同步。".into()))
            } else {
                ("account_switch(noop)".into(), None)
            }
        }
        "account_login" => {
            let _ = c.ensure_proxy_running().await;
            let (aid, alabel, add_session) = {
                let st = c.local_state.read().await;
                let cur = st.active_account();
                let signed = cur.email.is_some() || has_webview_session_cookies(&c.install_dir, &cur.id);
                (cur.id.clone(), cur.display_label(signed), signed)
            };
            c.emit(AppEvent::OpenAccountLogin {
                account_id: aid,
                account_label: alabel,
                add_session,
            });
            ("account_login".into(), Some("已为您打开共用 Google 登录窗口，登录完成后会自动识别邮箱并同步全部窗体。".into()))
        }
        "run_diag" => {
            c.emit(AppEvent::UiControl {
                navigate: None,
                theme: None,
                scale: None,
                spotlight_id: None,
                open_tool: Some("diagnostics".into()),
                show_main: true,
            });
            ("run_diag".into(), Some("已为您打开设置并启动一键体检，逐项检测网络、节点与客户端状态。".into()))
        }
        "diag_fix" => {
            let proxy_port = c.active_proxy_port().await;
            let _ = c.apply_remote_config_if_configured(proxy_port).await;
            let _ = c.refresh_subscription(true).await;
            let mut detail = "已检查本地配置，当前与本机 Clash 和平共存，未修改系统代理".to_string();
            if let Ok(target) = c.ensure_proxy_ready(false).await {
                if let ProxyTarget::Builtin(port) = target {
                    let _ = enable_system_proxy(port, &c.proxy_backup_path());
                    if let Ok((node, ms)) = c.mihomo.lock().await.switch_to_next_fast_node().await {
                        c.record_switched_fast_node(&node).await;
                        detail = format!("已完成全自动修复并切至高速节点 {}（{} ms）", node, ms);
                    } else {
                        detail = format!("已完成内置加速修复并同步系统代理（端口 {}）", port);
                    }
                }
            }
            c.logger.ok("DIAG", format!("随身助手一键自动修复：{}", detail));
            ("diag_fix(ok)".into(), Some(detail))
        }
        "check_update" => match c.check_app_update_now().await {
            Ok(info) if info.update_available => {
                c.emit(AppEvent::UiControl {
                    navigate: Some("home".into()),
                    theme: None,
                    scale: None,
                    spotlight_id: None,
                    open_tool: None,
                    show_main: true,
                });
                (
                    "check_update(available)".into(),
                    Some(format!(
                        "检测到新版本 {}，已在主界面弹出「立即更新」按钮，您也可以直接对我说「立即更新」。",
                        info.latest_tag.as_deref().unwrap_or("")
                    )),
                )
            }
            Ok(_) => ("check_update(latest)".into(), Some(format!("当前 v{} 已经是最新版本。", APP_VERSION))),
            Err(e) => ("check_update(err)".into(), Some(format!("检查更新提示：{}", e))),
        },
        "apply_update" => {
            let _ = c.check_app_update_now().await;
            let info = c.app_update.read().await.clone();
            if !info.update_available {
                ("apply_update(latest)".into(), Some(format!("当前 v{} 已是最新版本，无需升级。", APP_VERSION)))
            } else {
                let proxy_port = c.active_proxy_port().await;
                let ctrl = c.clone();
                let tag = info.latest_tag.clone().unwrap_or_else(|| "新版本".into());
                tokio::spawn(async move {
                    if let Ok(new_exe) = download_and_stage_update(
                        &ctrl.install_dir,
                        &ctrl.current_exe,
                        &info,
                        proxy_port,
                        ctrl.progress.clone(),
                    )
                    .await
                    {
                        ctrl.logger.ok("UPDATE", "随身助手完成新版本下载，正在自动重启");
                        ctrl.cleanup_before_exit().await;
                        let _ = spawn_restarted_app(&new_exe);
                        tokio::time::sleep(Duration::from_millis(180)).await;
                        ctrl.emit(AppEvent::Quit);
                    }
                });
                (format!("apply_update({})", tag), Some(format!("正在后台下载并安装 {}，顶部会显示实时进度，完成后自动重启。", tag)))
            }
        }
        "open_folder" => {
            let target = action.get("target").and_then(|v| v.as_str()).unwrap_or("workspace");
            let dir = match target {
                "workspace" => {
                    let ws_name = c.preset.read().await.family_workspace_name.clone();
                    ensure_family_workspace(&c.install_dir, &ws_name)
                }
                "logs" => c.logger.log_dir(),
                _ => c.install_dir.clone(),
            };
            let _ = std::fs::create_dir_all(&dir);
            open_folder_in_explorer(&dir);
            (format!("open_folder({})", target), Some(format!("已在资源管理器中为您打开：{}", dir.display())))
        }
        "toggle_setting" => {
            let key = action.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let val = action.get("value").and_then(|v| v.as_bool()).unwrap_or(true);
            let mut st = c.local_state.write().await;
            let label = match key {
                "auto_start_on_login" => {
                    if let Err(e) = set_login_autostart(val, &c.current_exe) {
                        return ("toggle_setting(err)".into(), Some(format!("设置开机自启失败：{}", e)));
                    }
                    st.auto_start_on_login = val;
                    "开机静默启动"
                }
                "minimize_to_tray" => {
                    st.minimize_to_tray = val;
                    "关闭窗口缩小到托盘"
                }
                "auto_heal_proxy" => {
                    st.auto_heal_proxy = val;
                    "断流自动切线"
                }
                "floating_helper_enabled" => {
                    st.floating_helper_enabled = val;
                    "随身悬浮助手"
                }
                "auto_check_update_on_start" => {
                    st.auto_check_update_on_start = val;
                    "启动自动检查更新"
                }
                _ => return ("toggle_setting(unknown)".into(), None),
            };
            let _ = st.save();
            (format!("toggle_setting({}={})", key, val), Some(format!("已{}「{}」。", if val { "开启" } else { "关闭" }, label)))
        }
        "dismiss_quota" => {
            *c.quota_status.write().await = AgyQuotaStatus::default();
            ("dismiss_quota".into(), Some("已清除额度与权益提醒横幅。".into()))
        }
        "compose_support_email" => {
            let reason = action
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("general");
            let detail = action.get("detail").and_then(|v| v.as_str());
            let (acc_id, acc_label, email_opt) = c.resolve_active_email_for_support().await;
            let (gmail_url, _, _) = build_support_gmail_url(email_opt.as_deref(), reason, detail);
            c.emit(AppEvent::OpenBrowser {
                url: gmail_url,
                title: Some(format!("发邮件反馈 · {}", SUPPORT_EMAIL)),
                account_id: acc_id,
                account_label: acc_label,
            });
            (
                format!("compose_support_email({})", reason),
                Some(format!("已用当前登录账号打开邮件编辑窗口，收件人已自动填好 {}。", SUPPORT_EMAIL)),
            )
        }
        "launch_agy" => {
            c.emit(AppEvent::LaunchAgy);
            ("launch_agy".into(), Some("正在为您打开 Antigravity 桌面端并进入家庭工作区。".into()))
        }
        _ => (format!("unknown({})", kind), None),
    }
}

fn extract_translate_text(raw: &str) -> Option<String> {
    for kw in ["翻译一下", "帮我翻译", "请翻译", "翻译成中文", "翻译成英文", "翻译"] {
        if let Some(pos) = raw.find(kw) {
            let tail = raw[pos + kw.len()..]
                .trim()
                .trim_start_matches([':', '：', ' ', '「', '“', '"'])
                .trim_end_matches(['」', '”', '"']);
            if !tail.is_empty()
                && !matches!(
                    tail,
                    "窗" | "窗口" | "侧窗" | "工具" | "软件" | "页面" | "一下"
                )
                && !tail.starts_with("窗")
                && !tail.starts_with("侧窗")
            {
                return Some(tail.to_string());
            }
        }
    }
    None
}

fn extract_first_url(raw: &str) -> Option<String> {
    let re = regex::Regex::new(r#"https?://[^\s"'<>）)]+"#).ok()?;
    re.find(raw).map(|m| m.as_str().to_string())
}

/// Fast local intent extractor covering all core internal controls (works in 0ms even offline / without agy CLI).
/// Returns `(actions, friendly_reply_parts)` when matched.
fn extract_agy_followup_intent(raw: &str) -> Option<(bool, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_lowercase();
    let prefixes = [
        "打开antigravity",
        "打开 antigravity",
        "启动antigravity",
        "启动 antigravity",
        "唤起antigravity",
        "唤起 antigravity",
        "打开agy",
        "打开 agy",
        "启动agy",
        "启动 agy",
        "唤起agy",
        "唤起 agy",
        "让antigravity",
        "让 antigravity",
        "用antigravity",
        "用 antigravity",
        "交给antigravity",
        "交给 antigravity",
        "在antigravity",
        "在 antigravity",
        "让agy",
        "让 agy",
        "用agy",
        "用 agy",
        "交给agy",
        "交给 agy",
        "在agy",
        "在 agy",
        "启动主程序",
        "打开桌面端",
        "打开我的项目",
        "打开工作区项目",
    ];

    let mut matched_end: Option<usize> = None;
    for kw in prefixes {
        if let Some(pos) = low.find(kw) {
            // Avoid accidentally matching unrelated words before the trigger if not a polite prefix
            let before = trimmed[..pos].trim();
            let before_ok = before.is_empty()
                || before.ends_with("帮我")
                || before.ends_with("给我")
                || before.ends_with("请")
                || before.ends_with("麻烦")
                || before.ends_with("可以")
                || before.ends_with("先")
                || before.ends_with("去")
                || before.ends_with('，')
                || before.ends_with(',');
            if before_ok || kw.contains("agy") || kw.contains("antigravity") {
                matched_end = Some(pos + kw.len());
                break;
            }
        }
    }
    let end_byte = matched_end?;
    let mut tail = trimmed.get(end_byte..).unwrap_or("").trim().to_string();
    // Strip leading punctuation and connector phrases like "，并帮我" / "，顺便" / "去" / "里"
    for lead in [
        "，", ",", "。", ":", "：", "；", ";", " ", "并", "然后", "顺便", "接着", "再",
        "直接", "去", "里", "里面", "中", "桌面端", "客户端", "主程序",
    ] {
        loop {
            let next = tail.trim_start_matches(lead).trim().to_string();
            if next == tail {
                break;
            }
            tail = next;
        }
    }
    let clean_tail = tail.trim();
    if clean_tail.is_empty()
        || matches!(
            clean_tail,
            "项目" | "工作区" | "软件" | "窗口" | "一下" | "吧" | "啊" | "呢"
        )
    {
        Some((true, None))
    } else {
        Some((true, Some(clean_tail.to_string())))
    }
}

fn match_local_control_actions(raw: &str) -> (Vec<serde_json::Value>, Vec<String>) {
    let low = raw.to_ascii_lowercase();
    let mut actions: Vec<serde_json::Value> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // 1. UI theme & font scale (combine into one ui_control if both present)
    let mut ui_nav: Option<&'static str> = None;
    let mut ui_theme: Option<&'static str> = None;
    let mut ui_scale: Option<&'static str> = None;
    let mut ui_tool: Option<&'static str> = None;
    let mut ui_spot: Option<&'static str> = None;

    let has_font_word = raw.contains("字") || raw.contains("文字");
    if raw.contains("大字")
        || raw.contains("字太小")
        || raw.contains("字小")
        || (has_font_word && (raw.contains("调大") || raw.contains("放大") || raw.contains("变大") || raw.contains("大一点") || raw.contains("大些")))
    {
        ui_scale = Some("large");
        ui_spot = Some("btnScale");
        notes.push("已切换到「关怀大字」模式".into());
    } else if raw.contains("小字")
        || raw.contains("字太大")
        || raw.contains("字大")
        || (has_font_word && (raw.contains("调小") || raw.contains("缩小") || raw.contains("变小") || raw.contains("小一点") || raw.contains("小些") || raw.contains("正常") || raw.contains("默认") || raw.contains("恢复")))
    {
        ui_scale = Some("normal");
        ui_spot = Some("btnScale");
        notes.push("已恢复标准字号".into());
    }

    if raw.contains("浅色") || raw.contains("白色主题") || raw.contains("亮色") || raw.contains("白天模式") {
        ui_theme = Some("light");
        notes.push("已切换为浅色主题".into());
    } else if raw.contains("深色") || raw.contains("暗色") || raw.contains("夜间模式") || raw.contains("黑色主题") {
        ui_theme = Some("dark");
        notes.push("已切换为 Antigravity 深色主题".into());
    }

    // Navigation & Modals
    if raw.contains("关闭弹窗") || raw.contains("关掉弹窗") {
        ui_tool = Some("close_modals");
        notes.push("已关闭当前弹窗".into());
    } else if raw.contains("打开设置") || raw.contains("进入设置") || raw == "设置" {
        ui_tool = Some("settings");
        notes.push("已打开设置页面".into());
    } else if raw.contains("关闭设置") || raw.contains("退出设置") {
        ui_tool = Some("close_settings");
        notes.push("已关闭设置页面".into());
    } else if raw.contains("空间") || raw.contains("工作台") || raw.contains("监视窗") || raw.contains("监视") || raw.contains("打开了哪些窗") || raw.contains("多开管理") {
        ui_nav = Some("monitor");
        ui_spot = Some("nav-monitor");
        notes.push("已切换到「空间」".into());
    } else if raw.contains("打开线路") || raw.contains("查看线路") || raw.contains("线路页") || raw == "线路" {
        ui_nav = Some("network");
        notes.push("已切换到「线路」页面".into());
    } else if raw.contains("回首页") || raw.contains("回到首页") || raw.contains("开始页") || raw == "首页" {
        ui_nav = Some("home");
        notes.push("已返回「开始」首页".into());
    }

    if ui_nav.is_some() || ui_theme.is_some() || ui_scale.is_some() || ui_tool.is_some() {
        actions.push(serde_json::json!({
            "type": "ui_control",
            "navigate": ui_nav,
            "theme": ui_theme,
            "scale": ui_scale,
            "open_tool": ui_tool,
            "spotlight_id": ui_spot,
            "show_main": true,
        }));
    }

    // 2. Window close / delete / pin actions (check BEFORE open_translate / open_gemini!)
    let want_close = raw.contains("关闭")
        || raw.contains("关掉")
        || raw.contains("关了")
        || raw.contains("收起")
        || raw.contains("隐藏")
        || raw.contains("删掉")
        || raw.contains("删除")
        || raw.contains("移除")
        || raw.contains("去掉");
    let want_pin = raw.contains("置顶");
    if want_close && raw.contains("翻译") {
        actions.push(serde_json::json!({ "type": "window_action", "kind": "translate", "action": "close" }));
    } else if want_pin && raw.contains("翻译") {
        actions.push(serde_json::json!({ "type": "window_action", "kind": "translate", "action": "pin" }));
    } else if raw.contains("翻译") {
        let text = extract_translate_text(raw);
        actions.push(serde_json::json!({ "type": "open_translate", "text": text, "toggle": false }));
    }

    if want_close && (low.contains("gemini") || raw.contains("侧窗")) {
        actions.push(serde_json::json!({ "type": "window_action", "kind": "gemini", "action": "close" }));
    } else if want_pin && (low.contains("gemini") || raw.contains("侧窗")) {
        actions.push(serde_json::json!({ "type": "window_action", "kind": "gemini", "action": "pin" }));
    } else if low.contains("gemini")
        || raw.contains("杰米尼")
        || raw.contains("侧窗")
        || (raw.contains("建") && raw.contains("任务"))
        || (raw.contains("提醒") && raw.contains("任务"))
    {
        let is_task = raw.contains("任务") || raw.contains("提醒") || raw.contains("定时");
        let cleaned = clean_gemini_prompt(raw);
        actions.push(serde_json::json!({
            "type": "open_gemini",
            "prompt": cleaned,
            "create_task": is_task,
            "toggle": false,
        }));
    }

    // 3. NotebookLM
    if want_close && (raw.contains("笔记本") || low.contains("notebook")) {
        actions.push(serde_json::json!({ "type": "window_action", "kind": "notebooklm", "action": "close" }));
    } else if raw.contains("笔记本") || low.contains("notebook") || raw.contains("导文件") || raw.contains("复习资料") {
        let pick_files = raw.contains("导") || raw.contains("文件") || raw.contains("资料");
        actions.push(serde_json::json!({
            "type": "open_notebook",
            "title": "学习笔记本",
            "pick_files": pick_files,
        }));
    }

    // 4. Built-in shared-cookie Browser / YouTube
    if low.contains("youtube") || raw.contains("油管") {
        actions.push(serde_json::json!({
            "type": "open_browser",
            "url": "https://www.youtube.com",
            "title": "YouTube",
        }));
    } else if let Some(u) = extract_first_url(raw) {
        actions.push(serde_json::json!({ "type": "open_browser", "url": u }));
    }

    // 5. Proxy controls (Heal / Speedtest / Auto-route / Specific Region / Routing mode / Toggle)
    if raw.contains("测速") {
        actions.push(serde_json::json!({ "type": "proxy_speedtest" }));
    } else if raw.contains("自动优选") || raw.contains("恢复自动线路") {
        actions.push(serde_json::json!({ "type": "proxy_auto_route" }));
    } else if (raw.contains("切") || raw.contains("换") || raw.contains("用"))
        && (raw.contains("日本") || raw.contains("新加坡") || raw.contains("美国") || raw.contains("台湾") || raw.contains("欧洲") || raw.contains("韩国"))
    {
        let q = if raw.contains("日本") {
            "日本"
        } else if raw.contains("新加坡") {
            "新加坡"
        } else if raw.contains("美国") {
            "美国"
        } else if raw.contains("台湾") {
            "台湾"
        } else if raw.contains("韩国") {
            "韩国"
        } else {
            "欧洲"
        };
        actions.push(serde_json::json!({ "op": "proxy.select_node", "params": { "query": q } }));
    } else if raw.contains("专注ai") || low.contains("专注 ai") {
        actions.push(serde_json::json!({ "type": "proxy_routing_mode", "mode": "smart_ai_only" }));
    } else if raw.contains("全局海外") || raw.contains("全局代理") {
        actions.push(serde_json::json!({ "type": "proxy_routing_mode", "mode": "global_overseas" }));
    } else if raw.contains("规则代理") || raw.contains("规则分流") {
        actions.push(serde_json::json!({ "type": "proxy_routing_mode", "mode": "rule_social" }));
    } else if raw.contains("换线") || raw.contains("换快线") || raw.contains("换一条") || raw.contains("网慢") || raw.contains("连不上") || raw.contains("卡顿") {
        actions.push(serde_json::json!({ "type": "proxy_heal" }));
    } else if raw.contains("关闭加速") || raw.contains("暂停加速") || raw.contains("关掉代理") {
        actions.push(serde_json::json!({ "type": "proxy_toggle", "running": false }));
    } else if raw.contains("开启加速") || raw.contains("启动加速") {
        actions.push(serde_json::json!({ "type": "proxy_toggle", "running": true }));
    }

    // 7. Diagnostics & Auto-Fix
    if raw.contains("自动修复") || raw.contains("一键修复") || raw.contains("修复网络") {
        actions.push(serde_json::json!({ "type": "diag_fix" }));
    } else if raw.contains("体检") || raw.contains("诊断") {
        actions.push(serde_json::json!({ "type": "run_diag" }));
    }

    // 8. Accounts
    if raw.contains("退出账号") || raw.contains("退出登录") || raw.contains("注销账号") {
        actions.push(serde_json::json!({ "op": "account.logout", "params": {} }));
    } else if raw.contains("切换账号") || raw.contains("换号") || raw.contains("换个号") {
        actions.push(serde_json::json!({ "type": "account_switch" }));
    } else if raw.contains("登录账号") || raw.contains("登录google") || low.contains("登录 google") {
        actions.push(serde_json::json!({ "type": "account_login" }));
    }

    // 8. Workspace / Log Folders
    if raw.contains("打开工作区") || raw.contains("家庭工作区") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "workspace" }));
    } else if raw.contains("打开日志") || raw.contains("日志目录") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "logs" }));
    }

    // 9. Settings toggles
    if raw.contains("开机自启") || raw.contains("开机启动") {
        let val = !(raw.contains("关闭") || raw.contains("取消"));
        actions.push(serde_json::json!({ "type": "toggle_setting", "key": "auto_start_on_login", "value": val }));
    }
    if raw.contains("缩小到托盘") || raw.contains("最小化到托盘") {
        let val = !(raw.contains("关闭") || raw.contains("取消"));
        actions.push(serde_json::json!({ "type": "toggle_setting", "key": "minimize_to_tray", "value": val }));
    }

    // 10. Updates & Antigravity Desktop
    if low.contains("升级antigravity")
        || low.contains("更新antigravity")
        || low.contains("升级 antigravity")
        || low.contains("更新 antigravity")
        || low.contains("升级agy")
        || low.contains("更新agy")
    {
        actions.push(serde_json::json!({ "op": "agy.update", "params": {} }));
    } else if raw.contains("立即更新") || raw.contains("一键更新") || raw.contains("马上升级") {
        actions.push(serde_json::json!({ "type": "apply_update" }));
    } else if raw.contains("检查更新") || raw.contains("有没有更新") || raw.contains("新版本") {
        actions.push(serde_json::json!({ "type": "check_update" }));
    }
    if let Some((_, followup_opt)) = extract_agy_followup_intent(raw) {
        if let Some(task) = followup_opt {
            actions.push(serde_json::json!({
                "op": "agy.ask",
                "params": { "prompt": task, "submit": true }
            }));
        } else {
            actions.push(serde_json::json!({ "op": "agy.open_project", "params": {} }));
        }
    }
    if (raw.contains("看看") || raw.contains("列出") || raw.contains("有哪些")) && (raw.contains("窗口") || raw.contains("软件") || raw.contains("应用")) && !raw.contains("监视") {
        actions.push(serde_json::json!({ "op": "cu.list_windows", "params": {} }));
    }
    if raw.contains("关闭额度提示") || raw.contains("清除额度") {
        actions.push(serde_json::json!({ "type": "dismiss_quota" }));
    }
    if (raw.contains("发邮件") || raw.contains("反馈") || raw.contains("联系管理员"))
        && (raw.contains("额度") || raw.contains("会员") || raw.contains("权益") || low.contains("quiverken1"))
    {
        let reason = if raw.contains("会员") || raw.contains("权益") {
            "membership_expired"
        } else {
            "agy_quota"
        };
        actions.push(serde_json::json!({ "type": "compose_support_email", "reason": reason, "detail": raw }));
    }

    (actions, notes)
}

fn looks_like_question_or_open_ended(raw: &str) -> bool {
    raw.contains('？')
        || raw.contains('?')
        || raw.contains("怎么")
        || raw.contains("如何")
        || raw.contains("为什么")
        || raw.contains("是什么")
        || raw.contains("解释")
        || raw.contains("帮我写")
        || raw.contains("推荐")
        || raw.contains("介绍")
}

async fn handle_engineering_schema(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(engineering_schema_json(), None))
}

#[derive(Deserialize, Default)]
struct EngineeringCallItem {
    op: String,
    #[serde(default)]
    params: serde_json::Value,
}

#[derive(Deserialize, Default)]
struct EngineeringInvokeReq {
    op: Option<String>,
    #[serde(default)]
    params: serde_json::Value,
    #[serde(default)]
    calls: Vec<EngineeringCallItem>,
}

async fn handle_engineering_invoke(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<EngineeringInvokeReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let mut queue: Vec<EngineeringCallItem> = Vec::new();
    if let Some(op) = req.op.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        queue.push(EngineeringCallItem {
            op: op.to_string(),
            params: if req.params.is_null() {
                serde_json::json!({})
            } else {
                req.params
            },
        });
    }
    queue.extend(req.calls);
    if queue.is_empty() {
        return Ok(err_json("请提供 op 或 calls 数组"));
    }

    let mut results = Vec::with_capacity(queue.len());
    for item in queue {
        let p = if item.params.is_null() {
            serde_json::json!({})
        } else {
            item.params
        };
        let (tag, message, data) = execute_engineering_op(&c, item.op.trim(), &p).await;
        results.push(serde_json::json!({
            "op": item.op,
            "tag": tag,
            "message": message,
            "data": data,
        }));
    }
    if results.len() == 1 {
        let single = results.pop().unwrap();
        let msg = single.get("message").and_then(|v| v.as_str()).map(str::to_string);
        return Ok(ok_json(single, msg));
    }
    Ok(ok_json(serde_json::json!({ "results": results }), None))
}

async fn handle_cu_windows(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<cu::DesktopWindowInfo>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let wins = tokio::task::spawn_blocking(cu::list_desktop_windows)
        .await
        .unwrap_or_default();
    Ok(ok_json(wins, None))
}

#[derive(Deserialize, Default)]
struct CuInspectReq {
    hwnd: Option<isize>,
    process: Option<String>,
    title_contains: Option<String>,
    query: Option<String>,
    max_elements: Option<usize>,
}

async fn handle_cu_inspect(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<CuInspectReq>,
) -> Result<Json<ApiResp<cu::WindowInspectResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match tokio::task::spawn_blocking(move || -> Result<cu::WindowInspectResult> {
        let target = cu::find_window(req.hwnd, req.process.as_deref(), req.title_contains.as_deref())
            .ok_or_else(|| anyhow::anyhow!("未找到匹配的桌面窗口"))?;
        cu::inspect_window_elements(target.hwnd, req.query.as_deref(), req.max_elements.unwrap_or(60))
    })
    .await
    {
        Ok(Ok(rep)) => Ok(ok_json(rep, None)),
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(format!("UIA 控件检测异常：{}", e))),
    }
}

#[derive(Deserialize, Default)]
struct CuScreenshotReq {
    hwnd: Option<isize>,
    process: Option<String>,
    title_contains: Option<String>,
    #[serde(default)]
    annotate: bool,
    #[serde(default = "default_true")]
    draw_grid: bool,
}

fn default_true() -> bool {
    true
}

async fn handle_cu_screenshot(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<CuScreenshotReq>>,
) -> Result<Json<ApiResp<cu::ScreenshotResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let install_dir = c.install_dir.clone();
    match tokio::task::spawn_blocking(move || -> Result<cu::ScreenshotResult> {
        let target_hwnd = if req.hwnd.is_some() || req.process.is_some() || req.title_contains.is_some() {
            cu::find_window(req.hwnd, req.process.as_deref(), req.title_contains.as_deref()).map(|w| w.hwnd)
        } else {
            None
        };
        let elems = if req.annotate {
            target_hwnd
                .and_then(|h| cu::inspect_window_elements(h, None, 40).ok())
                .map(|r| r.elements)
        } else {
            None
        };
        cu::capture_window_screenshot(&install_dir, target_hwnd, elems.as_deref(), req.draw_grid)
    })
    .await
    {
        Ok(Ok(shot)) => Ok(ok_json(shot, None)),
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(format!("窗口截图异常：{}", e))),
    }
}

#[derive(Deserialize)]
struct CuActReq {
    action: String, // "click_element" | "set_element_value" | "virtual_click" | "type_text" | "hotkey" | "focus_window"
    #[serde(default)]
    params: serde_json::Value,
}

async fn handle_cu_act(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<CuActReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let op = format!("cu.{}", req.action.trim().trim_start_matches("cu."));
    let p = if req.params.is_null() {
        serde_json::json!({})
    } else {
        req.params
    };
    let (tag, msg, data) = execute_engineering_op(&c, &op, &p).await;
    if tag.contains("(err)") {
        return Ok(err_json(msg.unwrap_or_else(|| "桌面操作失败".into())));
    }
    Ok(ok_json(
        serde_json::json!({ "op": op, "tag": tag, "message": msg, "data": data }),
        msg,
    ))
}

async fn handle_agent_execute(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ExecuteActionsReq>,
) -> Result<Json<ApiResp<AssistRes>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    if req.actions.is_empty() {
        return Ok(err_json("actions 不能为空"));
    }
    let mut traces = Vec::new();
    let mut notes = Vec::new();
    for act in &req.actions {
        let (tr, note) = execute_agent_action(&c, act).await;
        traces.push(tr);
        if let Some(n) = note {
            notes.push(n);
        }
    }
    let reply = if notes.is_empty() {
        "已执行全部内部控制指令。".to_string()
    } else {
        notes.join("\n")
    };
    Ok(ok_json(
        AssistRes {
            reply,
            trace: format!("BRIDGE -> {}", traces.join(" ; ")),
            executed_actions: traces,
            need_agy_setup: false,
            open_agy_desktop: false,
            quota_limited: false,
            membership_expired: false,
        },
        None,
    ))
}

fn humanize_action_trace(executed: &[String]) -> String {
    let mut labels: Vec<String> = Vec::new();
    let mut push_unique = |s: &str| {
        if !s.is_empty() && !labels.iter().any(|x| x == s) {
            labels.push(s.to_string());
        }
    };

    for raw in executed {
        let tag = raw.trim();
        if let Some(inner) = tag.strip_prefix("ui_control(").and_then(|s| s.strip_suffix(')')) {
            for part in inner.split(',') {
                let p = part.trim();
                match p {
                    "scale:large" => push_unique("调大字体"),
                    "scale:normal" => push_unique("恢复标准字号"),
                    "theme:light" => push_unique("浅色主题"),
                    "theme:dark" => push_unique("深色主题"),
                    "navigate:home" => push_unique("返回首页"),
                    "navigate:monitor" => push_unique("打开空间"),
                    "navigate:network" => push_unique("打开线路"),
                    "tool:study_notebook" => push_unique("建学习笔记本"),
                    "tool:workspace_upload" => push_unique("上传文件"),
                    "tool:settings" => push_unique("打开设置"),
                    "tool:close_settings" => push_unique("关闭设置"),
                    "tool:diagnostics" => push_unique("一键体检"),
                    "tool:close_modals" => push_unique("关闭弹窗"),
                    _ => {}
                }
            }
        } else if tag.starts_with("open_translate") {
            push_unique("谷歌翻译侧窗");
        } else if tag.starts_with("open_gemini") {
            push_unique("Gemini 侧窗");
        } else if tag.starts_with("open_notebook") {
            push_unique("学习笔记本");
        } else if tag.starts_with("open_browser") {
            push_unique("内置浏览器");
        } else if tag.starts_with("proxy_heal") {
            push_unique("切换更快线路");
        } else if tag.starts_with("proxy_speedtest") {
            push_unique("全节点测速");
        } else if tag.starts_with("proxy_auto_route") {
            push_unique("恢复自动优选");
        } else if tag.starts_with("proxy_routing_mode") {
            push_unique("切换分流模式");
        } else if tag.starts_with("proxy_toggle") {
            push_unique("加速开关");
        } else if tag.starts_with("run_diag") {
            push_unique("一键体检");
        } else if tag.starts_with("diag_fix") {
            push_unique("自动修复");
        } else if tag.starts_with("check_update") {
            push_unique("检查更新");
        } else if tag.starts_with("apply_update") {
            push_unique("下载更新");
        } else if tag.starts_with("launch_agy") {
            push_unique("打开 Antigravity");
        } else if tag.starts_with("open_folder") {
            push_unique("打开文件夹");
        } else if tag.starts_with("window_action") {
            push_unique("窗口控制");
        } else if tag.starts_with("account_login") || tag.starts_with("account_switch") {
            push_unique("Google 账号");
        } else if tag.starts_with("toggle_setting") {
            push_unique("更新设置");
        } else if tag.starts_with("dismiss_quota") {
            push_unique("清除提示");
        } else if tag.starts_with("compose_support_email") {
            push_unique("打开反馈邮件");
        } else if tag.starts_with("proxy.select_node") {
            push_unique("切换线路节点");
        } else if tag.starts_with("proxy.list_nodes") {
            push_unique("查看节点");
        } else if tag.starts_with("proxy.refresh_subscription") {
            push_unique("刷新订阅");
        } else if tag.starts_with("agy.ask") {
            push_unique("打开 Antigravity 执行任务");
        } else if tag.starts_with("agy.update") {
            push_unique("升级 Antigravity");
        } else if tag.starts_with("agy.open_project") || tag.starts_with("agy.launch") {
            push_unique("打开项目");
        } else if tag.starts_with("agy.send_files") {
            push_unique("发送文件到 Antigravity");
        } else if tag.starts_with("cu.list_windows") {
            push_unique("枚举桌面窗口");
        } else if tag.starts_with("cu.inspect_window") {
            push_unique("定位窗口控件");
        } else if tag.starts_with("cu.screenshot") {
            push_unique("截取窗口画面");
        } else if tag.starts_with("cu.click_element") || tag.starts_with("cu.virtual_click") {
            push_unique("元素虚拟点击");
        } else if tag.starts_with("cu.set_element_value") || tag.starts_with("cu.type_text") {
            push_unique("注入文本");
        } else if tag.starts_with("cu.hotkey") {
            push_unique("发送快捷键");
        } else if tag.starts_with("cu.focus_window") {
            push_unique("置前窗口");
        } else if tag.starts_with("window.close") {
            push_unique("删除侧窗");
        }
    }

    if labels.is_empty() {
        String::new()
    } else {
        format!("已执行：{}", labels.join(" · "))
    }
}

async fn handle_agent_assist(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<AssistReq>,
) -> Result<Json<ApiResp<AssistRes>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let raw = req.text.trim();
    if raw.is_empty() {
        return Ok(err_json("请先输入或说出您的需求"));
    }
    c.logger.agy("BRIDGE", format!("随身助手收到指令：「{}」", raw));

    // Step 1: Try instant local control matcher (0ms latency, covers all 23 internal capabilities!).
    // If the message is NOT an open-ended question (or explicitly targets Gemini), execute immediately!
    let (local_actions, local_notes) = match_local_control_actions(raw);
    let has_explicit_gemini = local_actions
        .iter()
        .any(|a| a.get("type").and_then(|v| v.as_str()) == Some("open_gemini"));
    let has_explicit_agy_task = local_actions
        .iter()
        .any(|a| matches!(a.get("op").and_then(|v| v.as_str()), Some("agy.ask" | "agy.open_project")));
    let agy_cli_opt = find_agy_cli(&c.install_dir);

    if !local_actions.is_empty() && (has_explicit_gemini || has_explicit_agy_task || !looks_like_question_or_open_ended(raw) || agy_cli_opt.is_none()) {
        let mut traces = Vec::new();
        let mut replies = local_notes;
        for act in &local_actions {
            let (tr, note) = execute_agent_action(&c, act).await;
            traces.push(tr);
            if let Some(n) = note {
                if !replies.iter().any(|existing| existing == &n) {
                    replies.push(n);
                }
            }
        }
        let reply = if replies.is_empty() {
            "已为您执行完成。".to_string()
        } else {
            replies.join("；")
        };
        return Ok(ok_json(
            AssistRes {
                reply,
                trace: humanize_action_trace(&traces),
                executed_actions: traces,
                need_agy_setup: false,
                open_agy_desktop: false,
                quota_limited: false,
                membership_expired: false,
            },
            None,
        ));
    }

    // Step 2: Natural-language / complex / conversational request -> route to internal `agy` CLI
    // using structured JSON action planning so `agy` NEVER hangs on shell permissions and CAN
    // orchestrate ANY combination of internal engineering ops + Computer-Use ops!
    let proxy_port = c.active_proxy_port().await;
    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let ws = ensure_family_workspace(&c.install_dir, &ws_name);

    if let Some(agy_cli) = agy_cli_opt {
        let snap = c.snapshot().await;
        let low_raw = raw.to_ascii_lowercase();
        let needs_cu_context = low_raw.contains("antigravity")
            || low_raw.contains("agy")
            || raw.contains("点击")
            || raw.contains("按钮")
            || raw.contains("屏幕")
            || raw.contains("窗口")
            || raw.contains("桌面软件")
            || raw.contains("输入框")
            || raw.contains("外部")
            || raw.contains("微信")
            || raw.contains("浏览器里");
        let cu_context = if needs_cu_context {
            let install_dir_c = c.install_dir.clone();
            let raw_c = raw.to_string();
            tokio::task::spawn_blocking(move || {
                let wins = cu::list_desktop_windows();
                let target = if raw_c.to_ascii_lowercase().contains("antigravity") {
                    cu::find_antigravity_desktop_window()
                } else {
                    wins.iter().find(|w| w.foreground).cloned()
                };
                let mut inspect_info = serde_json::Value::Null;
                let mut shot_info = serde_json::Value::Null;
                if let Some(tw) = target {
                    if let Ok(ins) = cu::inspect_window_elements(tw.hwnd, None, 25) {
                        if ins.sparse_hint {
                            if let Ok(sh) = cu::capture_window_screenshot(&install_dir_c, Some(tw.hwnd), None, true) {
                                shot_info = serde_json::to_value(&sh).unwrap_or_default();
                            }
                        }
                        inspect_info = serde_json::to_value(&ins).unwrap_or_default();
                    }
                }
                serde_json::json!({
                    "windows": wins.into_iter().take(12).collect::<Vec<_>>(),
                    "target_inspect": inspect_info,
                    "visual_shot": shot_info,
                })
            })
            .await
            .unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::Value::Null
        };

        let live_summary = serde_json::json!({
            "app_version": snap.app_version,
            "proxy_running": snap.mihomo.running,
            "active_node": snap.mihomo.active_node,
            "active_delay_ms": snap.mihomo.active_delay_ms,
            "routing_mode": snap.routing_mode,
            "auto_route_mode": snap.auto_route_mode,
            "google_account": snap.active_account_label,
            "open_windows": snap.windows.iter().map(|w| serde_json::json!({"id": w.id, "kind": w.kind, "title": w.title, "visible": w.visible})).collect::<Vec<_>>(),
            "update_available": snap.app_update.update_available,
            "latest_tag": snap.app_update.latest_tag,
            "agy_version": snap.antigravity.version,
            "agy_update_available": snap.agy_update_available,
            "quota_limited": snap.quota.limit_reached,
            "desktop_cu": cu_context,
        })
        .to_string();

        c.logger.agy("AGY", format!("调用内部 agy 控制规划处理：「{}」", raw));
        match query_internal_agy_plan(&agy_cli, &ws, proxy_port, &live_summary, raw).await {
            Ok(plan) => {
                if plan.quota_limited || plan.membership_expired {
                    let is_mem = plan.membership_expired;
                    *c.quota_status.write().await = AgyQuotaStatus {
                        limit_reached: true,
                        kind: Some(if is_mem { "membership".into() } else { "quota".into() }),
                        source: Some("antigravity".into()),
                        message: Some(if is_mem {
                            "检测到当前账号会员权益已失效或过期".into()
                        } else {
                            "Antigravity 当前周期额度已达上限".into()
                        }),
                        reset_hint: Some(if is_mem {
                            format!("可直接用当前登录账号发邮件给 {} 处理", SUPPORT_EMAIL)
                        } else {
                            format!("稍后恢复 · 可先用 Gemini 或发邮件给 {} 反馈", SUPPORT_EMAIL)
                        }),
                        detected_at: Some(chrono::Local::now().format("%H:%M").to_string()),
                    };
                    c.logger.warn(
                        "QUOTA",
                        if is_mem {
                            "内部 agy 对话检测到会员权益失效提示"
                        } else {
                            "内部 agy 对话返回额度上限提示"
                        },
                    );
                }
                let mut traces = Vec::new();
                let mut exec_notes = Vec::new();
                for act in &plan.actions {
                    let (tr, note) = execute_agent_action(&c, act).await;
                    traces.push(tr);
                    if let Some(n) = note {
                        exec_notes.push(n);
                    }
                }
                let reply = if !plan.reply.trim().is_empty() {
                    plan.reply
                } else if !exec_notes.is_empty() {
                    exec_notes.join("\n")
                } else {
                    "已经帮您处理好了。".into()
                };
                let trace = if traces.is_empty() {
                    String::new()
                } else {
                    humanize_action_trace(&traces)
                };
                return Ok(ok_json(
                    AssistRes {
                        reply,
                        trace,
                        executed_actions: traces,
                        need_agy_setup: plan.auth_required,
                        open_agy_desktop: false,
                        quota_limited: plan.quota_limited,
                        membership_expired: plan.membership_expired,
                    },
                    None,
                ));
            }
            Err(e) => {
                let err_str = e.to_string();
                let err_low = err_str.to_ascii_lowercase();
                c.logger.warn("AGY", format!("内部 agy 调用异常：{}", err_str));
                let friendly_reply = if err_str.contains("超时") || err_low.contains("timeout") {
                    "刚刚响应稍微慢了一点，请再试一次；像打开 Antigravity、翻译、换线路、调大字、一键体检等常用操作随时都能秒执行。"
                } else {
                    "随身助手刚才遇到一点小波动，您可以再发一次试试；常用功能（打开 Antigravity、翻译、换线路、一键体检等）也可以直接点左侧菜单或继续吩咐我。"
                };
                return Ok(ok_json(
                    AssistRes {
                        reply: friendly_reply.into(),
                        trace: String::new(),
                        executed_actions: Vec::new(),
                        need_agy_setup: false,
                        open_agy_desktop: true,
                        quota_limited: false,
                        membership_expired: false,
                    },
                    None,
                ));
            }
        }
    }

    // Internal `agy` CLI not downloaded yet — hand off cleanly + auto-drive Antigravity Desktop if installed!
    let _ = copy_text_to_clipboard(raw);
    let brief_path = ws.join("待处理文件").join("随身助手最新需求.txt");
    let _ = std::fs::write(&brief_path, raw);
    let state_now = c.local_state.read().await.clone();
    let local_agy_now = detect_local_antigravity(state_now.agy_install_dir.as_deref(), Some(&c.install_dir));
    if local_agy_now.installed {
        let ctrl = c.clone();
        let task_text = raw.to_string();
        tokio::spawn(async move {
            if let Err(e) = launch_or_drive_antigravity(&ctrl, Some(task_text), Vec::new(), true).await {
                ctrl.logger.warn("AGY", format!("无 CLI 兜底打开 Antigravity 失败：{}", e));
            }
        });
        c.logger.ok("AGY", "未安装内部 agy CLI，已直接打开 Antigravity 桌面端填入并执行需求");
        return Ok(ok_json(
            AssistRes {
                reply: "已为您打开 Antigravity 桌面端「我的AI工作区」，并将需求自动填入消息框发送。也可点击下方启用轻量直连内核。".into(),
                trace: "已执行：打开 Antigravity 执行任务".into(),
                executed_actions: vec!["agy.ask".into()],
                need_agy_setup: true,
                open_agy_desktop: false,
                quota_limited: false,
                membership_expired: false,
            },
            None,
        ));
    }
    c.logger.info("AGY", "本机尚未安装内部 agy 命令行引擎，已暂存需求并提示一键开启直连");
    Ok(ok_json(
        AssistRes {
            reply: "首次自由对话需要先启用一次随身助手内核（仅需点一次），常用指令（打开 Antigravity、翻译、换线路、调大字、一键体检等）现在就能直接使用。".into(),
            trace: String::new(),
            executed_actions: Vec::new(),
            need_agy_setup: true,
            open_agy_desktop: true,
            quota_limited: false,
            membership_expired: false,
        },
        None,
    ))
}

// ==================== WORKSPACE FILE DISPATCH ====================

#[derive(Deserialize, Default)]
struct PickOnlyReq {
    title: Option<String>,
    #[serde(default)]
    pick_folder: bool,
}

async fn handle_pick_files_only(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<PickOnlyReq>>,
) -> Result<Json<ApiResp<Vec<PickedFileInfo>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let title = req
        .title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if req.pick_folder {
                "选择要上传的文件夹".to_string()
            } else {
                "选择要上传处理的文件（可多选）".to_string()
            }
        });
    let pick_folder = req.pick_folder;
    let items = tokio::task::spawn_blocking(move || {
        let paths = if pick_folder {
            pick_folder_with_title(&title).into_iter().collect()
        } else {
            pick_files_dialog(&title)
        };
        describe_picked_files(&paths)
    })
    .await
    .unwrap_or_default();
    Ok(ok_json(items, None))
}

#[derive(Deserialize)]
struct ToolRunWithFilesReq {
    tool: String,
    #[serde(default)]
    paths: Vec<String>,
    instruction: Option<String>,
    title: Option<String>,
}

async fn dispatch_files_to_antigravity(
    c: &Arc<DailyController>,
    path_bufs: &[PathBuf],
    instruction: Option<&str>,
) -> Result<(StagedFilesResult, String)> {
    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let ws = ensure_family_workspace_with_options_sync(&c.install_dir, &ws_name);
    let _ = register_family_workspace_project_with_options(&ws, &ws_name, true);
    let staged = stage_files_for_workspace(&ws, path_bufs, instruction)?;

    let staged_dir = PathBuf::from(&staged.staged_dir);
    let staged_paths: Vec<PathBuf> = staged
        .files
        .iter()
        .map(|f| staged_dir.join(f))
        .filter(|p| p.exists())
        .collect();
    let prompt_text = build_staged_files_prompt(&staged_dir, &staged_paths, instruction);
    let _ = copy_text_to_clipboard(&prompt_text);

    let ctrl = c.clone();
    let files_bg = staged_paths.clone();
    let prompt_bg = prompt_text.clone();
    tokio::spawn(async move {
        if let Err(e) = launch_or_drive_antigravity(&ctrl, Some(prompt_bg), files_bg, true).await {
            ctrl.logger.warn("AGY", format!("送入文件到 Antigravity 失败：{}", e));
        }
    });

    let msg = format!(
        "正在将 {} 份文件及说明送入 Antigravity「{}」聊天框并自动发送",
        staged.files.len(),
        ws_name
    );
    Ok((staged, msg))
}

fn ensure_family_workspace_with_options_sync(install_dir: &Path, ws_name: &str) -> PathBuf {
    ensure_family_workspace(install_dir, ws_name)
}

async fn handle_tool_run_with_files(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ToolRunWithFilesReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let path_bufs: Vec<PathBuf> = req
        .paths
        .iter()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty() && p.exists())
        .collect();

    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let ws = ensure_family_workspace(&c.install_dir, &ws_name);

    match req.tool.as_str() {
        "study_notebook" => {
            let _ = c.ensure_proxy_running().await;
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            let nb_title = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("学习笔记本")
                .to_string();

            let mut files = Vec::new();
            let mut staged_dir = None;
            if !path_bufs.is_empty() {
                if let Ok(staged) = stage_files_for_workspace(&ws, &path_bufs, Some(&nb_title)) {
                    files = staged.files;
                    open_folder_in_explorer(Path::new(&staged.staged_dir));
                    staged_dir = Some(staged.staged_dir);
                }
            }
            c.emit(AppEvent::SpawnNotebook {
                title: Some(nb_title.clone()),
                url: None,
                files: files.clone(),
                account_id: Some(acc_id),
                account_label: Some(acc_win_label),
            });
            let msg = if files.is_empty() {
                format!("已新开独立 NotebookLM 窗体（{}）", nb_title)
            } else {
                format!(
                    "已新开 NotebookLM（{}）并备好 {} 份资料，直接拖进右侧窗口即可开始学习",
                    nb_title,
                    files.len()
                )
            };
            c.logger.ok("AGY", &msg);
            Ok(ok_json(
                serde_json::json!({ "files": files, "staged_dir": staged_dir }),
                Some(msg),
            ))
        }
        "workspace_upload" => {
            if path_bufs.is_empty() {
                return Ok(err_json("请先拖入或选择至少 1 份文件"));
            }
            let final_instr = req
                .instruction
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("请帮我查看并协助处理这些放入工作区的文件。");
            match dispatch_files_to_antigravity(&c, &path_bufs, Some(final_instr)).await {
                Ok((staged, msg)) => {
                    c.logger.ok("AGY", &msg);
                    Ok(ok_json(
                        serde_json::to_value(&staged).unwrap_or_default(),
                        Some(msg),
                    ))
                }
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        _ => Ok(err_json("不支持的上传类型")),
    }
}

async fn handle_pick_and_stage_files(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<StagedFilesResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let picked = tokio::task::spawn_blocking(|| pick_files_dialog("选择要交给 Antigravity 处理的文件"))
        .await
        .unwrap_or_default();
    if picked.is_empty() {
        return Ok(err_json("未选择文件"));
    }
    match dispatch_files_to_antigravity(&c, &picked, Some("请帮我查看并处理这些文件")).await {
        Ok((res, msg)) => {
            c.logger.ok("AGY", &msg);
            Ok(ok_json(res, Some(msg)))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

// ==================== DIAGNOSTICS, SETTINGS & MISC ====================

async fn handle_diag_run(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DiagnosticReport>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let preset = c.preset.read().await.clone();
    let state = c.local_state.read().await.clone();
    let latest = c.latest_agy.read().await.clone();
    let mut m = c.mihomo.lock().await;
    let rep = run_full_diagnostics(&c.install_dir, &preset, Some(&state), &mut m, latest.as_ref()).await;
    c.logger.info("DIAG", format!("体检完成：{}", rep.overall_headline));
    Ok(ok_json(rep, None))
}

#[derive(Deserialize)]
struct FixReq {
    action: String,
}

async fn handle_diag_fix(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<FixReq>,
) -> Result<Json<ApiResp<DiagnosticReport>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match req.action.as_str() {
        "restart_proxy" => {
            c.mihomo.lock().await.stop();
            if let Err(e) = c.ensure_proxy_ready(false).await {
                return Ok(err_json(e.to_string()));
            }
        }
        "update_sub" => {
            if let Err(e) = c.refresh_subscription(true).await {
                return Ok(err_json(e.to_string()));
            }
            let _ = c.ensure_proxy_ready(false).await;
        }
        "switch_node" => {
            match c.ensure_proxy_ready(false).await {
                Ok(t) if t.is_builtin() => {
                    match c.mihomo.lock().await.switch_to_next_fast_node().await {
                        Ok((node, _)) => c.record_switched_fast_node(&node).await,
                        Err(e) => return Ok(err_json(e.to_string())),
                    }
                }
                Ok(_) => {}
                Err(e) => return Ok(err_json(e.to_string())),
            }
        }
        "sync_sys_proxy" => {
            if let Ok(ProxyTarget::Builtin(port)) = c.ensure_proxy_ready(false).await {
                let _ = enable_system_proxy(port, &c.proxy_backup_path());
            }
        }
        "install_or_update_agy" => {
            let port = match c.ensure_proxy_running().await {
                Ok(p) => p,
                Err(e) => return Ok(err_json(e.to_string())),
            };
            if let Err(e) = download_and_install_antigravity(
                &c.install_dir,
                &c.current_exe,
                port,
                c.progress.clone(),
            )
            .await
            {
                return Ok(err_json(e.to_string()));
            }
            c.invalidate_local_agy_cache().await;
        }
        "open_folder" => open_folder_in_explorer(&c.install_dir),
        "fix_all" => {
            let proxy_port = c.active_proxy_port().await;
            let _ = c.apply_remote_config_if_configured(proxy_port).await;
            let _ = c.refresh_subscription(true).await;
            if let Ok(ProxyTarget::Builtin(port)) = c.ensure_proxy_ready(false).await {
                let _ = enable_system_proxy(port, &c.proxy_backup_path());
                if let Ok((node, _)) = c.mihomo.lock().await.switch_to_next_fast_node().await {
                    c.record_switched_fast_node(&node).await;
                }
            }
        }
        _ => {}
    }
    let preset = c.preset.read().await.clone();
    let state = c.local_state.read().await.clone();
    let latest = c.latest_agy.read().await.clone();
    let mut m = c.mihomo.lock().await;
    let rep = run_full_diagnostics(&c.install_dir, &preset, Some(&state), &mut m, latest.as_ref()).await;
    c.logger.ok("DIAG", format!("执行修复 ({}) -> {}", req.action, rep.overall_headline));
    Ok(ok_json(rep, Some("已执行自动修复".into())))
}

#[derive(Deserialize)]
struct TextReq {
    text: String,
}

async fn handle_copy(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<TextReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match copy_text_to_clipboard(&req.text) {
        Ok(_) => Ok(ok_json(true, Some("已复制到剪贴板".into()))),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize)]
struct SettingsReq {
    minimize_to_tray: Option<bool>,
    auto_heal_proxy: Option<bool>,
    yield_to_external_proxy: Option<bool>,
    auto_start_on_login: Option<bool>,
    floating_helper_enabled: Option<bool>,
    auto_check_update_on_start: Option<bool>,
    exit_save_mode: Option<ExitSaveMode>,
}

async fn handle_settings(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SettingsReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let mut yield_turned_on = false;
    {
        let mut st = c.local_state.write().await;
        if let Some(v) = req.minimize_to_tray {
            st.minimize_to_tray = v;
        }
        if let Some(v) = req.auto_heal_proxy {
            st.auto_heal_proxy = v;
            c.logger.info("PROXY", if v { "已开启断流自动切线自愈" } else { "已暂停断流自动自愈" });
        }
        if let Some(v) = req.yield_to_external_proxy {
            st.yield_to_external_proxy = v;
            c.manual_builtin_override.store(false, Ordering::Relaxed);
            yield_turned_on = v;
            c.logger.info(
                "PROXY",
                if v {
                    "已开启检测到本机 Clash 等代理时自动避让"
                } else {
                    "已关闭外部代理自动避让（强制优先内置加速）"
                },
            );
        }
        if let Some(v) = req.auto_start_on_login {
            if let Err(e) = set_login_autostart(v, &c.current_exe) {
                return Ok(err_json(format!("设置开机自启失败：{}", e)));
            }
            st.auto_start_on_login = v;
            c.cached_autostart.store(v, Ordering::Relaxed);
            c.logger.info("CORE", if v { "已开启开机静默托管加速" } else { "已关闭开机自动启动" });
        }
        if let Some(v) = req.floating_helper_enabled {
            st.floating_helper_enabled = v;
            c.logger.info("APP", if v { "已开启页面内随身悬浮助手" } else { "已隐藏页面内随身悬浮助手" });
        }
        if let Some(v) = req.auto_check_update_on_start {
            st.auto_check_update_on_start = v;
            c.logger.info("UPDATE", if v { "已开启每次启动自动检测 GitHub 更新" } else { "已关闭启动自动检测更新" });
        }
        if let Some(mode) = req.exit_save_mode {
            st.exit_save_mode = mode;
            if mode == ExitSaveMode::NeverSave {
                st.saved_window_session = None;
            }
            let desc = match mode {
                ExitSaveMode::Ask => "退出时每次询问是否保存窗口",
                ExitSaveMode::AlwaysSave => "退出时自动保存当前开启窗口",
                ExitSaveMode::NeverSave => "退出时不保存窗口开启状态",
            };
            c.logger.info("APP", desc);
        }
        let _ = st.save();
    }
    if yield_turned_on {
        if let Some(ext) = detect_active_external_proxy() {
            let builtin_running = c.mihomo.lock().await.is_running();
            if builtin_running {
                c.cleanup_before_exit().await;
                c.logger.ok(
                    "PROXY",
                    format!("已停用内置加速并避让至本机 {}", ext.app_name),
                );
            }
        }
    }
    Ok(ok_json(c.snapshot().await, None))
}

#[derive(Deserialize)]
struct DismissAnnouncementReq {
    kind: String, // "changelog" | "update"
    version: String,
}

async fn handle_dismiss_announcement(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<DismissAnnouncementReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let ver = req.version.trim().to_string();
    if !ver.is_empty() {
        let mut st = c.local_state.write().await;
        match req.kind.as_str() {
            "update" => st.dismissed_update_tag = Some(ver),
            _ => st.seen_changelog_version = Some(ver),
        }
        let _ = st.save();
    }
    Ok(ok_json(c.snapshot().await, None))
}

fn build_support_gmail_url(
    account_email: Option<&str>,
    reason: &str,
    detail: Option<&str>,
) -> (String, String, String) {
    let reason_cn = match reason {
        "membership_expired" => "账号会员权益失效 / 已过期",
        "gemini_quota" => "Gemini 额度不足 / 权益受限",
        "notebooklm_quota" => "NotebookLM 额度不足 / 权益受限",
        "sub_expired" => "线路订阅已过期",
        "sub_quota" => "线路订阅流量已用完",
        "agy_quota" => "Antigravity 额度已达上限",
        _ => "额度不足或会员权益异常",
    };
    let acct_str = account_email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("（当前已登录 Google 账号）");
    let subject = format!("[Easy2AGY] {} - {}", reason_cn, acct_str);
    let now_str = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
    let detail_line = detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("无额外提示信息");
    let body = format!(
        "你好，\n\n我在使用 Easy2AGY 时检测到以下额度或会员权益提示，请协助查看处理：\n\n\
        - 当前登录账号：{acct}\n\
        - 触发原因：{reason}\n\
        - 详细提示：{detail}\n\
        - 发生时间：{now}\n\
        - 软件版本：Easy2AGY v{ver} ({os}/{arch})\n\n\
        补充说明：",
        acct = acct_str,
        reason = reason_cn,
        detail = detail_line,
        now = now_str,
        ver = APP_VERSION,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH
    );

    let enc = |s: &str| -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let mut gmail_url = format!(
        "https://mail.google.com/mail/?view=cm&fs=1&to={}&su={}&body={}",
        enc(SUPPORT_EMAIL),
        enc(&subject),
        enc(&body)
    );
    if let Some(em) = account_email.map(str::trim).filter(|s| s.contains('@')) {
        gmail_url.push_str("&authuser=");
        gmail_url.push_str(&enc(em));
    }
    let mailto_url = format!(
        "mailto:{}?subject={}&body={}",
        SUPPORT_EMAIL,
        enc(&subject),
        enc(&body)
    );
    (gmail_url, mailto_url, subject)
}

async fn build_feedback_log_digest(c: &Arc<DailyController>) -> (usize, String) {
    let snap = c.snapshot().await;
    let logs = c.logger.recent(Some("ALL"), 25);
    let mut lines = Vec::with_capacity(logs.len() + 12);
    lines.push(format!("=== Easy2AGY 运行摘要 (v{}) ===", snap.app_version));
    lines.push(format!(
        "系统环境: {}/{} | 时间: {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    if let Some(ext) = snap.external_proxy.as_ref() {
        lines.push(format!("网络状态: 外部代理共存 ({} · {})", ext.app_name, ext.server));
    } else if snap.mihomo.running {
        lines.push(format!(
            "网络状态: 内置加速运行中 (节点: {}, 延迟: {:?}ms, 模式: {:?})",
            snap.mihomo.active_node.as_deref().unwrap_or("自动"),
            snap.mihomo.active_delay_ms,
            snap.routing_mode
        ));
    } else {
        lines.push(format!(
            "网络状态: 内置加速未运行 ({})",
            snap.mihomo.last_error.as_deref().unwrap_or("已暂停")
        ));
    }
    lines.push(format!(
        "Antigravity: installed={}, version={}",
        snap.antigravity.installed,
        snap.antigravity.version.as_deref().unwrap_or("未知")
    ));
    if snap.quota.limit_reached {
        lines.push(format!(
            "额度/权益状态: {}",
            snap.quota.message.as_deref().unwrap_or("受限")
        ));
    }
    lines.push(format!("=== 最近运行日志 ({} 条) ===", logs.len()));
    for entry in &logs {
        lines.push(format!(
            "{} [{}][{}] {}",
            entry.ts, entry.level, entry.module, entry.msg
        ));
    }
    (logs.len(), lines.join("\n"))
}

fn build_embedded_feedback_payload(
    account_email: Option<&str>,
    reason: &str,
    error_context: Option<&str>,
    user_message: Option<&str>,
    log_digest: &str,
) -> (String, String, String) {
    let reason_cn = match reason {
        "membership_expired" => "会员权益异常",
        "gemini_quota" => "Gemini 额度不足",
        "notebooklm_quota" => "NotebookLM 额度不足",
        "sub_expired" => "订阅已过期",
        "sub_quota" => "订阅流量用完",
        "agy_quota" => "Antigravity 额度上限",
        "error" => "报错问题反馈",
        _ => "使用问题反馈",
    };
    let acct_str = account_email
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("（当前已登录账号）");
    let subject = format!("[Easy2AGY] {} - {}", reason_cn, acct_str);
    let user_desc = user_message
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("（用户未补充文字说明）");
    let err_line = error_context
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("无");
    let full_body = format!(
        "【用户问题描述】\n{desc}\n\n\
        【触发报错 / 提示】\n{err}\n\n\
        【当前登录账号】{acct}\n\n\
        {logs}",
        desc = user_desc,
        err = err_line,
        acct = acct_str,
        logs = log_digest.trim()
    );

    // Keep URL body compact (~1200 chars) so Gmail never rejects long query strings;
    // the full untruncated body is pasted automatically by the injected compose script.
    let short_body: String = full_body.chars().take(1100).collect();
    let enc = |s: &str| -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let mut gmail_url = format!(
        "https://mail.google.com/mail/?view=cm&fs=1&to={}&su={}&body={}",
        enc(SUPPORT_EMAIL),
        enc(&subject),
        enc(&short_body)
    );
    if let Some(em) = account_email.map(str::trim).filter(|s| s.contains('@')) {
        gmail_url.push_str("&authuser=");
        gmail_url.push_str(&enc(em));
    }
    (gmail_url, subject, full_body)
}

fn build_gmail_autosend_js(full_body: &str) -> String {
    let body_json = serde_json::to_string(full_body).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  if (window.__e2aFeedbackDriver) return;
  window.__e2aFeedbackDriver = true;
  const FULL_BODY = {body};
  let notified = false;
  let clickedSend = false;

  function report(status, detail) {{
    if (notified && status !== 'sent') return;
    notified = true;
    try {{
      if (window.ipc && window.ipc.postMessage) {{
        window.ipc.postMessage(JSON.stringify({{
          type: 'feedback_mail_status',
          status,
          detail: detail || ''
        }}));
      }}
    }} catch (e) {{}}
  }}

  function findBodyBox() {{
    const sels = [
      'div[role="textbox"][aria-label*="正文"]',
      'div[role="textbox"][aria-label*="Message Body"]',
      'div[role="textbox"][g_editable="true"]',
      'div.Am.Al.editable[contenteditable="true"]',
      'div[aria-label][contenteditable="true"][role="textbox"]'
    ];
    for (const s of sels) {{
      const el = document.querySelector(s);
      if (el && el.offsetParent !== null) return el;
    }}
    return null;
  }}

  function findSendBtn() {{
    const sels = [
      'div[role="button"][data-tooltip*="发送"]',
      'div[role="button"][data-tooltip*="Send"]',
      'div[role="button"][aria-label*="发送"]',
      'div[role="button"][aria-label*="Send"]',
      'button[aria-label*="发送"]',
      'button[aria-label*="Send"]'
    ];
    for (const s of sels) {{
      const el = document.querySelector(s);
      if (el && el.offsetParent !== null && el.getAttribute('aria-disabled') !== 'true') {{
        const lbl = (el.getAttribute('aria-label') || el.getAttribute('data-tooltip') || el.textContent || '').toLowerCase();
        if (lbl.includes('schedule') || lbl.includes('定时') || lbl.includes('更多') || lbl.includes('more')) continue;
        return el;
      }}
    }}
    return null;
  }}

  function hasSentConfirmation() {{
    const txt = (document.body && document.body.innerText) || '';
    return /(邮件已发送|已发送邮件|Message sent|Your message has been sent)/i.test(txt);
  }}

  let ticks = 0;
  const iv = setInterval(() => {{
    ticks++;
    const host = (location.hostname || '').toLowerCase();
    if (host.includes('accounts.google.com')) {{
      clearInterval(iv);
      report('need_login', '请先登录 Google 账号后点击发送');
      return;
    }}
    if (!host.includes('mail.google.com')) {{
      if (ticks > 30) {{
        clearInterval(iv);
        report('manual_ready', '已打开邮件编辑页，请点击发送');
      }}
      return;
    }}
    if (clickedSend) {{
      if (hasSentConfirmation() || ticks > 28) {{
        clearInterval(iv);
        report('sent', '反馈邮件已发出');
      }}
      return;
    }}
    const box = findBodyBox();
    const btn = findSendBtn();
    if (box && btn) {{
      try {{
        box.focus();
        box.innerText = FULL_BODY;
        box.dispatchEvent(new Event('input', {{ bubbles: true }}));
      }} catch (e) {{}}
      clickedSend = true;
      setTimeout(() => {{
        const b2 = findSendBtn();
        if (b2) {{
          b2.click();
        }} else {{
          report('manual_ready', '内容与日志已填好，请点发送');
        }}
      }}, 420);
    }} else if (ticks > 24) {{
      clearInterval(iv);
      report('manual_ready', '内容与日志已填好，请点击发送');
    }}
  }}, 350);
}})();"#,
        body = body_json
    )
}

async fn handle_feedback_preview(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let (_, _, email_opt) = c.resolve_active_email_for_support().await;
    let (log_count, log_text) = build_feedback_log_digest(&c).await;
    Ok(ok_json(
        serde_json::json!({
            "to": SUPPORT_EMAIL,
            "account": email_opt,
            "log_count": log_count,
            "log_text": log_text,
        }),
        None,
    ))
}

#[derive(Deserialize, Default)]
struct SendFeedbackReq {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    error_context: Option<String>,
    #[serde(default)]
    user_message: Option<String>,
    #[serde(default)]
    attached_logs: Option<String>,
}

async fn handle_send_feedback(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SendFeedbackReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_ready(false).await;
    let reason = if req.reason.trim().is_empty() {
        "error"
    } else {
        req.reason.trim()
    };
    let (acc_id, acc_label, email_opt) = c.resolve_active_email_for_support().await;
    let log_digest = match req.attached_logs.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(existing) => existing.to_string(),
        None => build_feedback_log_digest(&c).await.1,
    };
    let (gmail_url, subject, full_body) = build_embedded_feedback_payload(
        email_opt.as_deref(),
        reason,
        req.error_context.as_deref(),
        req.user_message.as_deref(),
        &log_digest,
    );

    // Always archive locally so no diagnostic feedback is ever lost
    let log_dir = c.logger.log_dir();
    let _ = std::fs::create_dir_all(&log_dir);
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let saved_path = log_dir.join(format!("feedback_{}.txt", stamp));
    let _ = std::fs::write(&saved_path, format!("{}\n\n{}", subject, full_body));

    c.logger.info(
        "SUPPORT",
        format!(
            "提交应用内问题反馈 -> {}（原因：{}，本地归档：{}）",
            SUPPORT_EMAIL,
            reason,
            saved_path.display()
        ),
    );
    c.emit(AppEvent::SendEmbeddedFeedbackEmail {
        url: gmail_url,
        full_body: full_body.clone(),
        account_id: acc_id,
        account_label: acc_label,
    });
    Ok(ok_json(
        serde_json::json!({
            "to": SUPPORT_EMAIL,
            "account": email_opt,
            "subject": subject,
            "saved_file": saved_path.display().to_string(),
            "full_text": full_body,
        }),
        Some("正在发送反馈...".into()),
    ))
}

#[derive(Deserialize, Default)]
struct SupportEmailReq {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    detail: Option<String>,
}

async fn handle_support_compose_email(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SupportEmailReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let _ = c.ensure_proxy_ready(false).await;
    let reason = if req.reason.trim().is_empty() {
        "general"
    } else {
        req.reason.trim()
    };
    let (acc_id, acc_label, email_opt) = c.resolve_active_email_for_support().await;
    let (gmail_url, mailto_url, subject) =
        build_support_gmail_url(email_opt.as_deref(), reason, req.detail.as_deref());
    c.logger.info(
        "SUPPORT",
        format!(
            "已打开反馈邮件窗口 -> {}（原因：{}，账号：{}）",
            SUPPORT_EMAIL,
            reason,
            email_opt.as_deref().unwrap_or("当前已登录账号")
        ),
    );
    c.emit(AppEvent::OpenBrowser {
        url: gmail_url.clone(),
        title: Some(format!("发邮件反馈 · {}", SUPPORT_EMAIL)),
        account_id: acc_id,
        account_label: acc_label,
    });
    Ok(ok_json(
        serde_json::json!({
            "to": SUPPORT_EMAIL,
            "account": email_opt,
            "subject": subject,
            "gmail_url": gmail_url,
            "mailto_url": mailto_url,
        }),
        Some(format!("已用当前账号打开写信窗口（收件人 {}）", SUPPORT_EMAIL)),
    ))
}

#[derive(Deserialize)]
struct PathReq {
    path: Option<String>,
}

async fn handle_open_folder(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<PathReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let target = match req.path.as_deref() {
        Some("workspace") => {
            let ws_name = c.preset.read().await.family_workspace_name.clone();
            ensure_family_workspace(&c.install_dir, &ws_name)
        }
        Some("logs") => c.logger.log_dir(),
        Some(custom) if !custom.trim().is_empty() && Path::new(custom.trim()).is_dir() => {
            PathBuf::from(custom.trim())
        }
        _ => c.install_dir.clone(),
    };
    open_folder_in_explorer(&target);
    Ok(ok_json(true, None))
}

#[derive(Deserialize)]
struct UrlReq {
    url: String,
}

async fn handle_open_url(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<UrlReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    if req.url.starts_with("https://") || req.url.starts_with("http://") {
        open_url_in_browser(&req.url);
    }
    Ok(ok_json(true, None))
}

async fn handle_open_uninstall(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let exe = c.current_exe.clone();
    let ctrl = c.clone();
    tokio::spawn(async move {
        ctrl.cleanup_before_exit().await;
        let _ = Command::new(&exe).arg("--uninstall").spawn();
        tokio::time::sleep(Duration::from_millis(150)).await;
        ctrl.emit(AppEvent::Quit);
    });
    Ok(ok_json(true, None))
}

#[derive(Deserialize)]
struct ConfirmQuitReq {
    save_windows: bool,
    #[serde(default)]
    dont_ask_again: bool,
}

async fn handle_show_main(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.logger.info("APP", "收到重复启动信号，立即唤出主窗口");
    c.emit(AppEvent::ShowMain);
    Ok(ok_json(true, None))
}

async fn handle_quit(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.emit(AppEvent::RequestExit);
    Ok(ok_json(true, None))
}

async fn handle_confirm_quit(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ConfirmQuitReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    c.emit(AppEvent::ConfirmQuit {
        save_windows: req.save_windows,
        dont_ask_again: req.dont_ask_again,
    });
    Ok(ok_json(true, None))
}

// ==================== DEDICATED SAFE UNINSTALL WINDOW ====================

#[derive(Clone)]
struct UninstallState {
    token: String,
    install_dir: PathBuf,
    app_title: String,
    workspace_name: String,
    quit_cb: Arc<dyn Fn() + Send + Sync>,
}

async fn handle_uninst_index(
    State(s): State<Arc<UninstallState>>,
    Query(q): Query<IndexQ>,
) -> impl IntoResponse {
    if q.token.as_deref() != Some(s.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Html("<h1>Unauthorized</h1>".to_string()));
    }
    (StatusCode::OK, Html(UNINSTALL_HTML.replace("__EASY2AGY_TOKEN__", &s.token)))
}

async fn handle_uninst_plan(
    State(s): State<Arc<UninstallState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<UninstallPlan>>, StatusCode> {
    check_auth(&headers, &s.token)?;
    Ok(ok_json(inspect_uninstall_plan(&s.install_dir, &s.workspace_name), None))
}

#[derive(Deserialize)]
struct ExecUninstReq {
    remove_antigravity: bool,
    delete_workspace: bool,
}

async fn handle_uninst_exec(
    State(s): State<Arc<UninstallState>>,
    headers: HeaderMap,
    Json(req): Json<ExecUninstReq>,
) -> Result<Json<ApiResp<UninstallOutcome>>, StatusCode> {
    check_auth(&headers, &s.token)?;
    let dir = s.install_dir.clone();
    let title = s.app_title.clone();
    let ws = s.workspace_name.clone();
    let res = tokio::task::spawn_blocking(move || {
        execute_safe_uninstall(
            &dir,
            &title,
            &ws,
            req.delete_workspace,
            req.remove_antigravity,
            true,
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    match res {
        Ok(out) => Ok(ok_json(out, None)),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_uninst_close(
    State(s): State<Arc<UninstallState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &s.token)?;
    let cb = s.quit_cb.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cb();
    });
    Ok(ok_json(true, None))
}

fn run_uninstall_gui(current_exe: PathBuf) {
    let exe_dir = current_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let install_dir = if exe_dir.join("data").join("state.json").exists()
        || exe_dir.join(".easy2agy_managed.json").exists()
    {
        exe_dir
    } else if let Some(ptr) = InstallPointer::load() {
        ptr.install_dir
    } else {
        exe_dir
    };

    let (preset, _, _) = bundle::load_preset(&current_exe, Some(&install_dir));
    let event_loop = EventLoopBuilder::<()>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let quit_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = proxy.send_event(());
    });

    let token: String = rand::thread_rng()
        .sample_iter(&rand::distributions::Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();

    let state = Arc::new(UninstallState {
        token: token.clone(),
        install_dir: install_dir.clone(),
        app_title: preset.app_title.clone(),
        workspace_name: preset.family_workspace_name.clone(),
        quit_cb,
    });

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let port = rt
        .block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let p = listener.local_addr()?.port();
            let app = Router::new()
                .route("/", get(handle_uninst_index))
                .route("/api/uninstall/plan", get(handle_uninst_plan))
                .route("/api/uninstall/execute", post(handle_uninst_exec))
                .route("/api/uninstall/close", post(handle_uninst_close))
                .with_state(state);
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Ok::<u16, anyhow::Error>(p)
        })
        .unwrap();

    let url = format!("http://127.0.0.1:{}/?token={}", port, token);
    let sys_dark = is_system_dark_mode();
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let window = WindowBuilder::new()
        .with_title(&format!("卸载 {}", preset.app_title))
        .with_inner_size(LogicalSize::new(560.0, 560.0))
        .with_min_inner_size(LogicalSize::new(480.0, 480.0))
        .with_theme(Some(if sys_dark { Theme::Dark } else { Theme::Light }))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .unwrap();

    let mut web_context = WebContext::new(Some(webview_data_dir_in(Some(&install_dir), "uninstall")));
    let wv = WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color(if sys_dark { (13, 16, 23, 255) } else { (250, 249, 246, 255) })
        .with_url(&url)
        .build(&window)
        .ok();
    if wv.is_none() {
        open_url_in_browser(&url);
        window.set_visible(false);
    }

    event_loop.run(move |event, _, cf| {
        *cf = ControlFlow::Wait;
        let _keep = (&wv, &web_context);
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } | Event::UserEvent(()) => {
                *cf = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

// ==================== NATIVE MULTI-WINDOW HELPERS ====================

fn format_notebook_title(idx: usize, custom_title: Option<&str>, account_label: &str) -> String {
    let base = match custom_title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => format!("NotebookLM · {}", t),
        None => format!("NotebookLM #{}", idx.max(1)),
    };
    if account_label.trim().is_empty() {
        base
    } else {
        format!("{} [{}]", base, account_label.trim())
    }
}

/// Pure testable helper that computes dense 1..N titles for auto-numbered NotebookLM entries
/// ordered by creation sequence, leaving custom-titled notebooks untouched.
fn compute_renumbered_notebook_titles(
    entries: &[(u64, Option<String>, String)],
) -> Vec<(u64, String)> {
    let mut auto_indices: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, (_, custom, _))| custom.as_deref().map(str::trim).unwrap_or("").is_empty())
        .map(|(i, _)| i)
        .collect();
    auto_indices.sort_by_key(|&i| entries[i].0);
    auto_indices
        .into_iter()
        .enumerate()
        .map(|(pos, idx)| {
            let (seq, _, acc_label) = &entries[idx];
            (*seq, format_notebook_title(pos + 1, None, acc_label))
        })
        .collect()
}

/// Re-index all open auto-numbered NotebookLM entries cleanly across both legacy child windows
/// and multi-tab workspace windows whenever any NotebookLM tab is opened, closed, or detached.
fn renumber_notebook_windows(
    children: &mut HashMap<WindowId, ManagedNativeWin>,
    tabbed_wins: &mut HashMap<WindowId, TabbedWin>,
    dark_mode: bool,
) {
    let mut entries: Vec<(u64, Option<String>, String)> = children
        .values()
        .filter(|w| w.kind == "notebooklm")
        .map(|w| (w.seq, w.custom_title.clone(), w.account_label.clone()))
        .collect();
    for tw in tabbed_wins.values() {
        for tab in &tw.tabs {
            if tab.kind == "notebooklm" {
                entries.push((tab.seq, tab.custom_title.clone(), tw.account_label.clone()));
            }
        }
    }
    let updates: HashMap<u64, String> = compute_renumbered_notebook_titles(&entries)
        .into_iter()
        .collect();
    for w in children.values_mut() {
        if w.kind == "notebooklm" {
            if let Some(new_title) = updates.get(&w.seq) {
                if w.title != *new_title {
                    w.title = new_title.clone();
                    w.window.set_title(new_title);
                }
            }
        }
    }
    for tw in tabbed_wins.values_mut() {
        let mut changed = false;
        for tab in &mut tw.tabs {
            if tab.kind == "notebooklm" {
                if let Some(new_title) = updates.get(&tab.seq) {
                    if tab.title != *new_title {
                        tab.title = new_title.clone();
                        changed = true;
                    }
                }
            }
        }
        if changed {
            sync_tabbar_ui(tw, dark_mode);
        }
    }
}

fn sync_windows_snapshot(
    rt: &tokio::runtime::Runtime,
    ctrl: &DailyController,
    children: &HashMap<WindowId, ManagedNativeWin>,
    tabbed_wins: &HashMap<WindowId, TabbedWin>,
) {
    let mut items: Vec<(u8, u64, ManagedWindowInfo)> = Vec::new();
    let rank = |k: &str| match k {
        "gemini" => 0u8,
        "translate" => 1,
        "notebooklm" => 2,
        "browser" => 3,
        "account_login" => 4,
        _ => 5,
    };
    for w in children.values() {
        if w.kind == "feedback_mail" {
            continue;
        }
        items.push((
            rank(&w.kind),
            w.seq,
            ManagedWindowInfo {
                id: w.id.clone(),
                kind: w.kind.clone(),
                account_id: w.account_id.clone(),
                account_label: w.account_label.clone(),
                title: w.title.clone(),
                visible: w.visible,
                always_on_top: w.always_on_top,
                files: w.files.clone(),
                created_at: w.created_at.clone(),
                closeable: true,
            },
        ));
    }
    for tw in tabbed_wins.values() {
        for tab in &tw.tabs {
            items.push((
                rank(&tab.kind),
                tab.seq,
                ManagedWindowInfo {
                    id: tab.id.clone(),
                    kind: tab.kind.clone(),
                    account_id: tw.account_id.clone(),
                    account_label: tw.account_label.clone(),
                    title: tab.title.clone(),
                    visible: true,
                    always_on_top: tw.always_on_top,
                    files: tab.files.clone(),
                    created_at: tab.created_at.clone(),
                    closeable: true,
                },
            ));
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let snapshot: Vec<ManagedWindowInfo> = items.into_iter().map(|(_, _, info)| info).collect();
    rt.block_on(async {
        *ctrl.windows_snapshot.write().await = snapshot;
    });
}

fn current_monitor_work_area_for_window(win: &Window) -> MonitorWorkArea {
    let sf = win.scale_factor().max(1.0);
    #[cfg(target_os = "windows")]
    if let Some(area) = get_window_monitor_work_area(win.hwnd(), sf) {
        return area;
    }
    if let Some(mon) = win.current_monitor().or_else(|| win.primary_monitor()) {
        let pos = mon.position();
        let sz = mon.size();
        let top_inset = if cfg!(target_os = "macos") {
            (28.0 * sf).round() as i32
        } else {
            0
        };
        let bottom_inset = if cfg!(target_os = "macos") {
            (54.0 * sf).round() as u32
        } else {
            (48.0 * sf).round() as u32
        };
        return MonitorWorkArea {
            x: pos.x,
            y: pos.y + top_inset,
            width: sz.width,
            height: sz.height.saturating_sub(bottom_inset + top_inset as u32).max(480),
            scale_factor: sf,
        };
    }
    MonitorWorkArea {
        x: 0,
        y: 0,
        width: (1920.0 * sf).round() as u32,
        height: (1040.0 * sf).round() as u32,
        scale_factor: sf,
    }
}

fn main_window_visible_rect(main_win: &Window) -> Option<(i32, i32, i32, i32)> {
    if main_win.is_minimized() || !main_win.is_visible() {
        return None;
    }
    #[cfg(target_os = "windows")]
    if let Some(rc) = get_dwm_visible_rect(main_win.hwnd()) {
        // Guard against Windows minimized sentinel coordinates (-32000, -32000)
        if rc.0 > -10000 && rc.1 > -10000 && rc.2 > rc.0 && rc.3 > rc.1 {
            return Some(rc);
        }
        return None;
    }
    let pos = main_win.outer_position().ok()?;
    if pos.x <= -10000 || pos.y <= -10000 {
        return None;
    }
    let outer = main_win.outer_size();
    Some((
        pos.x,
        pos.y,
        pos.x + outer.width as i32,
        pos.y + outer.height as i32,
    ))
}

/// Pre-compute docked sidecar outer position and inner size BEFORE spawning the sidecar window
/// so it is created directly at its final docked position with zero left-side flash.
fn compute_sidecar_spawn_rect(
    main_win: &Window,
    allow_nudge_main: bool,
) -> Option<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let sf = main_win.scale_factor().max(1.0);
    let area = current_monitor_work_area_for_window(main_win);
    let spec = compute_adaptive_window_geometry(area);

    let est_h_inset = if cfg!(target_os = "windows") {
        (7.0 * sf).round() as i32
    } else {
        0
    };
    let est_titlebar_h = if cfg!(target_os = "windows") {
        (31.0 * sf).round() as i32
    } else {
        (28.0 * sf).round() as i32
    };
    let visual_gap = (4.0 * sf).round() as i32;
    let wing_inner_w = (spec.sidecar_w * sf).round() as i32;
    let mon_left = area.x;
    let mon_right = area.x + area.width as i32;

    let Some((vis_l, vis_t, mut vis_r, vis_b)) = main_window_visible_rect(main_win) else {
        // Main window is hidden/minimized (e.g. launched sidecar from system tray):
        // dock neatly against the right side of the monitor work area instead of spawning off-screen.
        let wing_inner_h = ((spec.logical_h * sf).round() as i32 - est_titlebar_h - est_h_inset)
            .max((420.0 * sf).round() as i32);
        let target_vis_x = (mon_right - wing_inner_w - visual_gap * 3).max(mon_left);
        let target_outer_y = area.y + ((area.height as i32 - wing_inner_h - est_titlebar_h) / 2).max(16);
        return Some((
            PhysicalPosition::new(target_vis_x - est_h_inset, target_outer_y),
            PhysicalSize::new(wing_inner_w.max(340) as u32, wing_inner_h as u32),
        ));
    };

    let main_vis_w = (vis_r - vis_l).max(400);
    let main_vis_h = (vis_b - vis_t).max((480.0 * sf).round() as i32);
    let wing_inner_h = (main_vis_h - est_titlebar_h - est_h_inset).max((420.0 * sf).round() as i32);
    let mut target_vis_x = vis_r + visual_gap;

    if target_vis_x + wing_inner_w > mon_right {
        let total_vis_w = main_vis_w + wing_inner_w + visual_gap;
        if allow_nudge_main && total_vis_w <= area.width as i32 && !main_win.is_maximized() {
            let desired_main_vis_l = (mon_right - total_vis_w - visual_gap).max(mon_left);
            if let Ok(main_outer_pos) = main_win.outer_position() {
                let dx = desired_main_vis_l - vis_l;
                main_win.set_outer_position(PhysicalPosition::new(
                    main_outer_pos.x + dx,
                    main_outer_pos.y,
                ));
                vis_r += dx;
                target_vis_x = vis_r + visual_gap;
            }
        } else {
            let left_vis_x = vis_l - wing_inner_w - visual_gap;
            if left_vis_x >= mon_left {
                target_vis_x = left_vis_x;
            } else {
                target_vis_x = (mon_right - wing_inner_w).max(mon_left);
            }
        }
    }

    let target_outer_x = target_vis_x.clamp(mon_left, (mon_right - wing_inner_w).max(mon_left)) - est_h_inset;
    let target_outer_y = vis_t.max(area.y);
    Some((
        PhysicalPosition::new(target_outer_x, target_outer_y),
        PhysicalSize::new(wing_inner_w.max(340) as u32, wing_inner_h as u32),
    ))
}

fn position_sidecar_outside_right(main_win: &Window, sidecar_win: &Window, allow_nudge_main: bool) {
    let sf = main_win.scale_factor().max(1.0);
    let area = current_monitor_work_area_for_window(main_win);
    let spec = compute_adaptive_window_geometry(area);

    let sidecar_outer = sidecar_win.outer_size();
    let sidecar_inner = sidecar_win.inner_size();
    let sidecar_h_frame = sidecar_outer.width.saturating_sub(sidecar_inner.width) as i32;
    let sidecar_left_inset = sidecar_h_frame / 2;
    let sidecar_v_frame = sidecar_outer.height.saturating_sub(sidecar_inner.height) as i32;
    // On Windows decorated windows, bottom invisible DWM border matches horizontal inset (~7-8px).
    let sidecar_bottom_invisible = if cfg!(target_os = "windows") {
        sidecar_left_inset
    } else {
        0
    };
    let sidecar_visible_v_chrome = (sidecar_v_frame - sidecar_bottom_invisible).max(0);

    let visual_gap = (4.0 * sf).round() as i32;
    let wing_inner_w = (spec.sidecar_w * sf).round() as i32;
    let mon_left = area.x;
    let mon_right = area.x + area.width as i32;

    let Some((vis_l, vis_t, mut vis_r, vis_b)) = main_window_visible_rect(main_win) else {
        let wing_inner_h = ((spec.logical_h * sf).round() as i32 - sidecar_visible_v_chrome)
            .max((420.0 * sf).round() as i32);
        let target_vis_x = (mon_right - wing_inner_w - visual_gap * 3).max(mon_left);
        let target_outer_y = area.y + ((area.height as i32 - wing_inner_h - sidecar_visible_v_chrome) / 2).max(16);
        sidecar_win.set_inner_size(PhysicalSize::new(
            wing_inner_w.max(340) as u32,
            wing_inner_h as u32,
        ));
        sidecar_win.set_outer_position(PhysicalPosition::new(
            target_vis_x - sidecar_left_inset,
            target_outer_y,
        ));
        return;
    };

    let main_vis_w = (vis_r - vis_l).max(400);
    let main_vis_h = (vis_b - vis_t).max((480.0 * sf).round() as i32);
    let wing_inner_h = (main_vis_h - sidecar_visible_v_chrome).max((420.0 * sf).round() as i32);
    let mut target_vis_x = vis_r + visual_gap;

    if target_vis_x + wing_inner_w > mon_right {
        let total_vis_w = main_vis_w + wing_inner_w + visual_gap;
        if allow_nudge_main && total_vis_w <= area.width as i32 && !main_win.is_maximized() {
            let desired_main_vis_l = (mon_right - total_vis_w - visual_gap).max(mon_left);
            if let Ok(main_outer_pos) = main_win.outer_position() {
                let dx = desired_main_vis_l - vis_l;
                main_win.set_outer_position(PhysicalPosition::new(
                    main_outer_pos.x + dx,
                    main_outer_pos.y,
                ));
                vis_r += dx;
                target_vis_x = vis_r + visual_gap;
            }
        } else {
            let left_vis_x = vis_l - wing_inner_w - visual_gap;
            if left_vis_x >= mon_left {
                target_vis_x = left_vis_x;
            } else {
                target_vis_x = (mon_right - wing_inner_w).max(mon_left);
            }
        }
    }

    let target_outer_x =
        target_vis_x.clamp(mon_left, (mon_right - wing_inner_w).max(mon_left)) - sidecar_left_inset;
    let target_outer_y = vis_t.max(area.y);

    sidecar_win.set_inner_size(PhysicalSize::new(
        wing_inner_w.max(340) as u32,
        wing_inner_h as u32,
    ));
    sidecar_win.set_outer_position(PhysicalPosition::new(target_outer_x, target_outer_y));
}

fn capture_open_windows_session(
    children: &HashMap<WindowId, ManagedNativeWin>,
    tabbed_wins: &HashMap<WindowId, TabbedWin>,
    tray_hidden_sidecar: Option<WindowId>,
) -> SavedSessionState {
    let mut list: Vec<(&WindowId, &ManagedNativeWin)> = children.iter().collect();
    list.sort_by_key(|(_, w)| w.seq);
    let mut windows = Vec::new();
    for (wid, w) in list {
        match w.kind.as_str() {
            "gemini" | "translate" => {
                if w.visible || tray_hidden_sidecar == Some(*wid) {
                    windows.push(SavedWindowEntry {
                        kind: w.kind.clone(),
                        title: None,
                        url: None,
                        always_on_top: w.always_on_top,
                    });
                }
            }
            "notebooklm" => {
                let live_url = w
                    .webview
                    .url()
                    .ok()
                    .filter(|u| u.starts_with("https://notebooklm.google.com"))
                    .unwrap_or_else(|| w.url.clone());
                windows.push(SavedWindowEntry {
                    kind: "notebooklm".into(),
                    title: w.custom_title.clone(),
                    url: Some(live_url),
                    always_on_top: w.always_on_top,
                });
            }
            "browser" => {
                let live_url = w
                    .webview
                    .url()
                    .ok()
                    .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                    .unwrap_or_else(|| w.url.clone());
                if live_url.contains("mail.google.com/mail/?view=cm") {
                    continue;
                }
                windows.push(SavedWindowEntry {
                    kind: "browser".into(),
                    title: w.custom_title.clone().or_else(|| Some(w.title.clone())),
                    url: Some(live_url),
                    always_on_top: w.always_on_top,
                });
            }
            _ => {}
        }
    }
    let mut all_tabs: Vec<(&TabEntry, bool)> = Vec::new();
    for tw in tabbed_wins.values() {
        for tab in &tw.tabs {
            all_tabs.push((tab, tw.always_on_top));
        }
    }
    all_tabs.sort_by_key(|(t, _)| t.seq);
    for (tab, pin) in all_tabs {
        if tab.kind == "notebooklm" {
            let live_url = tab
                .webview
                .url()
                .ok()
                .filter(|u| u.starts_with("https://notebooklm.google.com"))
                .unwrap_or_else(|| tab.url.clone());
            windows.push(SavedWindowEntry {
                kind: "notebooklm".into(),
                title: tab.custom_title.clone(),
                url: Some(live_url),
                always_on_top: pin,
            });
        } else {
            let live_url = tab
                .webview
                .url()
                .ok()
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .unwrap_or_else(|| tab.url.clone());
            if live_url.contains("mail.google.com/mail/?view=cm") {
                continue;
            }
            windows.push(SavedWindowEntry {
                kind: "browser".into(),
                title: tab.custom_title.clone().or_else(|| Some(tab.title.clone())),
                url: Some(live_url),
                always_on_top: pin,
            });
        }
    }
    SavedSessionState { windows }
}

fn summarize_open_windows_for_exit(
    children: &HashMap<WindowId, ManagedNativeWin>,
    tabbed_wins: &HashMap<WindowId, TabbedWin>,
    tray_hidden_sidecar: Option<WindowId>,
) -> Vec<String> {
    let mut list: Vec<(&WindowId, &ManagedNativeWin)> = children.iter().collect();
    list.sort_by_key(|(_, w)| w.seq);
    let mut names = Vec::new();
    for (wid, w) in list {
        match w.kind.as_str() {
            "gemini" if w.visible || tray_hidden_sidecar == Some(*wid) => {
                names.push("Gemini 侧窗".to_string())
            }
            "translate" if w.visible || tray_hidden_sidecar == Some(*wid) => {
                names.push("谷歌翻译侧窗".to_string())
            }
            "notebooklm" | "browser" => {
                if w.url.contains("mail.google.com/mail/?view=cm") {
                    continue;
                }
                names.push(w.title.clone());
            }
            _ => {}
        }
    }
    let mut all_tabs: Vec<&TabEntry> = tabbed_wins.values().flat_map(|tw| tw.tabs.iter()).collect();
    all_tabs.sort_by_key(|t| t.seq);
    for tab in all_tabs {
        if tab.url.contains("mail.google.com/mail/?view=cm") {
            continue;
        }
        names.push(tab.title.clone());
    }
    names
}

/// Strictly match the app's own local UI origin (`http://127.0.0.1:<port>` with or without
/// trailing slash, path, or query string) for automatic microphone/clipboard permission grants.
fn is_local_app_permission_uri(uri: &str, expected_port: u16) -> bool {
    let Ok(parsed) = url::Url::parse(uri.trim()) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("http")
        && matches!(parsed.host_str(), Some("127.0.0.1") | Some("localhost"))
        && parsed.port() == Some(expected_port)
}

#[cfg(target_os = "windows")]
fn configure_local_webview_permissions(webview: &WebView, port: u16) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2PermissionRequestedEventArgs2, ICoreWebView2PermissionRequestedEventArgs3,
        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, COREWEBVIEW2_PERMISSION_STATE_ALLOW,
    };
    use webview2_com::{take_pwstr, CoTaskMemPWSTR, PermissionRequestedEventHandler};
    use windows_core::Interface;
    use wry::WebViewExtWindows;

    unsafe {
        if let Ok(core) = webview.controller().CoreWebView2() {
            let mut token = std::mem::zeroed();
            let _ = core.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                    if args.PermissionKind(&mut kind).is_ok()
                        && (kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
                            || kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ)
                    {
                        let mut uri_raw = CoTaskMemPWSTR::default().take();
                        let uri_ok = if args.Uri(&mut uri_raw).is_ok() {
                            is_local_app_permission_uri(&take_pwstr(uri_raw), port)
                        } else {
                            false
                        };
                        if uri_ok {
                            let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW);
                            if let Ok(args2) = args.cast::<ICoreWebView2PermissionRequestedEventArgs2>() {
                                let _ = args2.SetHandled(true);
                            }
                            if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                                let _ = args3.SetSavesInProfile(true);
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn configure_local_webview_permissions(_webview: &WebView, _port: u16) {}

#[cfg(target_os = "windows")]
fn clear_webview_cookies_live(webview: &WebView) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
    use windows_core::Interface;
    use wry::WebViewExtWindows;

    unsafe {
        if let Ok(core) = webview.controller().CoreWebView2() {
            if let Ok(core2) = core.cast::<ICoreWebView2_2>() {
                if let Ok(mgr) = core2.CookieManager() {
                    let _ = mgr.DeleteAllCookies();
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn clear_webview_cookies_live(_webview: &WebView) {}

fn parse_resize_direction(s: &str) -> Option<ResizeDirection> {
    match s {
        "North" => Some(ResizeDirection::North),
        "South" => Some(ResizeDirection::South),
        "East" => Some(ResizeDirection::East),
        "West" => Some(ResizeDirection::West),
        "NorthEast" => Some(ResizeDirection::NorthEast),
        "NorthWest" => Some(ResizeDirection::NorthWest),
        "SouthEast" => Some(ResizeDirection::SouthEast),
        "SouthWest" => Some(ResizeDirection::SouthWest),
        _ => None,
    }
}

fn build_translate_url(text: Option<&str>) -> String {
    if let Some(t) = text.map(str::trim).filter(|s| !s.is_empty()) {
        let encoded: String = url::form_urlencoded::byte_serialize(t.as_bytes()).collect();
        format!(
            "https://translate.google.com/?sl=auto&tl=zh-CN&text={}&op=translate",
            encoded
        )
    } else {
        "https://translate.google.com/".to_string()
    }
}

fn build_translate_populate_js(text: &str) -> String {
    let target_url = build_translate_url(Some(text));
    let url_json = serde_json::to_string(&target_url)
        .unwrap_or_else(|_| "\"https://translate.google.com/\"".into());
    let txt_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  const txt = {txt};
  const ta = document.querySelector('textarea[aria-label], textarea');
  if (ta && (location.hostname || '').includes('translate.google.com')) {{
    ta.focus();
    const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set;
    if (setter) setter.call(ta, txt); else ta.value = txt;
    ta.dispatchEvent(new Event('input', {{ bubbles: true }}));
    ta.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }} else {{
    window.location.href = {url};
  }}
}})();"#,
        txt = txt_json,
        url = url_json
    )
}

fn clean_gemini_prompt(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    let re = regex::Regex::new(
        r"(?i)^(?:请|麻烦)?(?:帮我|给我)?(?:打开|展开|唤起)?\s*(?:gemini|杰米尼|侧窗)?\s*[，,。:：\s]*(?:并|然后|顺便)?(?:帮我|给我)?(?:问问|问一下|问下|询问|问|告诉|发给)?\s*(?:他|她|它|gemini|杰米尼)?\s*[，,。:：\s]*"
    ).ok();
    if let Some(r) = re {
        s = r.replace(&s, "").trim().to_string();
    }
    if s.is_empty() || s.eq_ignore_ascii_case("gemini") || s == "侧窗" || s == "杰米尼" {
        None
    } else {
        Some(s)
    }
}

fn build_gemini_prompt_injection_js(prompt: &str, create_task: bool, auto_send: bool) -> String {
    let cleaned = clean_gemini_prompt(prompt).unwrap_or_else(|| prompt.trim().to_string());
    let full = if create_task {
        format!("请帮我创建一个定时任务或提醒：{}", cleaned)
    } else {
        cleaned
    };
    let encoded = serde_json::to_string(&full).unwrap_or_else(|_| "\"\"".into());
    let nonce = format!("e2a_gem_{}", rand::random::<u64>());
    let nonce_json = serde_json::to_string(&nonce).unwrap_or_else(|_| "\"e2a\"".into());
    format!(
        r#"(function(){{
  if (window.top !== window.self) return;
  const nonce = {nonce};
  try {{
    if (window.sessionStorage && sessionStorage.getItem(nonce)) return;
  }} catch (e) {{}}
  const txt = {encoded};
  const autoSend = {auto_send};
  if (!txt || !txt.trim()) return;

  // Deduplicate identical prompt injections within a short window & cancel any stale retry loop
  const now = Date.now();
  if (window.__e2aLastGemInject && window.__e2aLastGemInject.txt === txt && (now - window.__e2aLastGemInject.ts) < 2000) {{
    return;
  }}
  if (window.__e2aGemInjectIv) {{
    clearInterval(window.__e2aGemInjectIv);
    window.__e2aGemInjectIv = null;
  }}

  function findEditor() {{
    const sels = [
      'rich-textarea div.ql-editor[contenteditable="true"]',
      'rich-textarea [contenteditable="true"][role="textbox"]',
      'div.ql-editor[contenteditable="true"]',
      '[contenteditable="true"][aria-label*="Gemini"]',
      '[contenteditable="true"][aria-label*="提示"]',
      '[contenteditable="true"][role="textbox"]',
      'textarea'
    ];
    for (const s of sels) {{
      const el = document.querySelector(s);
      if (el && el.offsetParent !== null) return el;
    }}
    return null;
  }}

  function findSendBtn() {{
    const sels = [
      'button.send-button:not([disabled])',
      'button[aria-label*="发送"]:not([disabled])',
      'button[aria-label*="Send"]:not([disabled])',
      'button[aria-label*="提交"]:not([disabled])',
      'button[aria-label*="Submit"]:not([disabled])',
      'button[mattooltip*="发送"]:not([disabled])',
      'button[mattooltip*="Send"]:not([disabled])'
    ];
    for (const s of sels) {{
      const btn = document.querySelector(s);
      if (btn && btn.getAttribute('aria-disabled') !== 'true') return btn;
    }}
    return null;
  }}

  let tries = 0;
  let filled = false;
  const iv = setInterval(() => {{
    tries++;
    const host = (location.hostname || '').toLowerCase();
    if (!host.includes('gemini.google.com')) {{
      if (tries > 50) {{ clearInterval(iv); window.__e2aGemInjectIv = null; }}
      return;
    }}
    const el = findEditor();
    if (el && !filled) {{
      filled = true;
      window.__e2aLastGemInject = {{ txt, ts: Date.now() }};
      try {{
        if (window.sessionStorage) sessionStorage.setItem(nonce, '1');
      }} catch (e) {{}}
      el.focus();
      if (el.tagName === 'TEXTAREA') {{
        const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set;
        if (setter) setter.call(el, txt); else el.value = txt;
        el.dispatchEvent(new Event('input', {{ bubbles: true }}));
      }} else {{
        // IMPORTANT: execCommand('insertText') already inserts text AND dispatches native input
        // events into Quill/Angular rich-textarea. Never follow it with a synthetic InputEvent
        // carrying data:txt, which causes Quill to append the text a second time.
        let insertedViaCmd = false;
        try {{
          const sel = window.getSelection();
          const range = document.createRange();
          range.selectNodeContents(el);
          sel.removeAllRanges();
          sel.addRange(range);
          document.execCommand('delete', false, null);
          document.execCommand('insertText', false, txt);
          insertedViaCmd = (el.innerText || el.textContent || '').trim().length > 0;
        }} catch (e) {{}}
        if (!insertedViaCmd) {{
          el.classList.remove('ql-blank');
          el.textContent = txt;
          el.dispatchEvent(new Event('input', {{ bubbles: true }}));
        }}
      }}

      if (autoSend) {{
        let sendTries = 0;
        const sendIv = setInterval(() => {{
          sendTries++;
          const btn = findSendBtn();
          if (btn) {{
            clearInterval(sendIv);
            btn.click();
          }} else if (sendTries >= 10) {{
            clearInterval(sendIv);
            el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true }}));
          }}
        }}, 180);
      }}
      clearInterval(iv);
      window.__e2aGemInjectIv = null;
    }} else if (tries > 50) {{
      clearInterval(iv);
      window.__e2aGemInjectIv = null;
    }}
  }}, 350);
  window.__e2aGemInjectIv = iv;
}})();"#,
        nonce = nonce_json,
        encoded = encoded,
        auto_send = if auto_send { "true" } else { "false" }
    )
}

const GOOGLE_ACCOUNT_DETECT_JS: &str = r#"(function(){
  if (window.__e2aAcctObserver) return;
  window.__e2aAcctObserver = true;
  let lastSent = '';
  let listAcctsAttempted = false;
  const EMAIL_RE = /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/;

  function parseAria(text) {
    if (!text) return null;
    const m = text.match(EMAIL_RE);
    if (!m) return null;
    const email = m[0].trim();
    let name = '';
    const cleaned = text
      .replace(/Google\s*(Account|账号|帐号|帳戶)\s*[:：]?\s*/i, '')
      .replace(email, '')
      .replace(/[()（）<>]/g, ' ')
      .replace(/\s+/g, ' ')
      .trim();
    if (cleaned && cleaned.length <= 40 && !cleaned.includes('@')) {
      name = cleaned;
    }
    return { email, name: name || null };
  }

  function postAccount(found) {
    if (!found || !found.email) return;
    if (found.email === lastSent) return;
    if (window.ipc && window.ipc.postMessage) {
      lastSent = found.email;
      try {
        window.ipc.postMessage(JSON.stringify({
          type: 'google_account',
          email: found.email,
          name: found.name || null
        }));
      } catch (e) {}
    }
  }

  function scanObjectForEmail(obj, depth) {
    if (!obj || depth > 4) return null;
    if (typeof obj === 'string') {
      const m = obj.match(EMAIL_RE);
      return m ? m[0].trim() : null;
    }
    if (Array.isArray(obj)) {
      for (let i = 0; i < Math.min(obj.length, 40); i++) {
        const res = scanObjectForEmail(obj[i], depth + 1);
        if (res) return res;
      }
    } else if (typeof obj === 'object') {
      for (const k of Object.keys(obj).slice(0, 40)) {
        const res = scanObjectForEmail(obj[k], depth + 1);
        if (res) return res;
      }
    }
    return null;
  }

  function detect(force) {
    const host = (location.hostname || '').toLowerCase();
    const isGoogle = host === 'google.com' || host.endsWith('.google.com');
    const isYoutube = host === 'youtube.com' || host.endsWith('.youtube.com');
    if (!isGoogle && !isYoutube) return;

    let found = null;

    // 1. window.WIZ_global_data (Gemini, Translate, NotebookLM, Google Apps)
    try {
      const wiz = window.WIZ_global_data;
      if (wiz && typeof wiz === 'object') {
        for (const key of ['oPEP7c', 'Dbw5Ud']) {
          const val = wiz[key];
          if (typeof val === 'string' && EMAIL_RE.test(val)) {
            found = { email: val.match(EMAIL_RE)[0].trim(), name: null };
            break;
          }
        }
        if (!found) {
          for (const val of Object.values(wiz)) {
            if (typeof val === 'string' && EMAIL_RE.test(val) && !val.includes('http') && !val.includes('/')) {
              found = { email: val.match(EMAIL_RE)[0].trim(), name: null };
              break;
            }
          }
        }
      }
    } catch (e) {}

    // 2. YouTube ytcfg / ytInitialData
    if (!found && isYoutube) {
      try {
        if (window.ytcfg && typeof window.ytcfg.get === 'function') {
          const uEmail = window.ytcfg.get('USER_EMAIL');
          if (typeof uEmail === 'string' && EMAIL_RE.test(uEmail)) {
            found = { email: uEmail.match(EMAIL_RE)[0].trim(), name: null };
          }
        }
        if (!found && window.ytInitialData && window.ytInitialData.topbar) {
          const em = scanObjectForEmail(window.ytInitialData.topbar, 0);
          if (em) found = { email: em, name: null };
        }
      } catch (e) {}
    }

    // 3. Google One-Bar & DOM selectors (Gemini, NotebookLM, Translate, YouTube, MyAccount)
    if (!found) {
      const selectors = [
        'a[href*="SignOutOptions"]',
        'a[aria-label*="@"]',
        'button[aria-label*="@"]',
        'a[title*="@"]',
        '[data-email]',
        '[data-identifier]',
        'yt-formatted-string#email'
      ];
      for (const sel of selectors) {
        const nodes = document.querySelectorAll(sel);
        for (const el of nodes) {
          const direct = el.getAttribute('data-email') || el.getAttribute('data-identifier') || '';
          if (EMAIL_RE.test(direct)) {
            found = { email: direct.match(EMAIL_RE)[0].trim(), name: null };
            break;
          }
          const raw = el.getAttribute('aria-label') || el.getAttribute('title') || el.textContent || '';
          found = parseAria(raw);
          if (found) break;
        }
        if (found) break;
      }
    }

    if (found) {
      postAccount(found);
      return;
    }

    // 4. Same-origin ListAccounts on accounts.google.com or myaccount.google.com
    if ((host === 'accounts.google.com' || host === 'myaccount.google.com') && (!listAcctsAttempted || force)) {
      listAcctsAttempted = true;
      const endpoint = host === 'accounts.google.com'
        ? '/ListAccounts?gpsia=1&source=ogb&mo=1'
        : 'https://accounts.google.com/ListAccounts?gpsia=1&source=ogb&mo=1';
      fetch(endpoint, { credentials: 'include' })
        .then(r => r.text())
        .then(txt => {
          const cleaned = txt.replace(/^\)\]\}'\s*/, '');
          try {
            const arr = JSON.parse(cleaned);
            const em = scanObjectForEmail(arr, 0);
            if (em) {
              postAccount({ email: em, name: null });
            }
          } catch (e) {}
        })
        .catch(() => {});
    }
  }

  window.__e2aDetectAccount = function(force) {
    if (force) {
      lastSent = '';
      listAcctsAttempted = false;
    }
    detect(!!force);
  };

  let quotaAlertSent = false;
  function detectQuotaOrMembershipBanner() {
    if (quotaAlertSent || !window.ipc || !window.ipc.postMessage) return;
    const host = (location.hostname || '').toLowerCase();
    const source = host.includes('gemini.google.com')
      ? 'gemini'
      : host.includes('notebooklm.google.com')
        ? 'notebooklm'
        : null;
    if (!source) return;
    const selectors = [
      '[role="alert"]',
      '[role="dialog"]',
      '.mat-mdc-snack-bar-label',
      '[class*="quota"]',
      '[class*="limit"]',
      '[class*="banner"]'
    ];
    const RE_MEM = /(google\s*one.*(expired|ended|inactive|no\s+longer\s+active)|membership\s*(has\s*)?(expired|ended|inactive|cancelled|canceled)|subscription\s*(has\s*)?(expired|ended|inactive|cancelled|canceled)|no\s+active\s+(subscription|membership|plan)|upgrade\s+to\s+continue|会员.*(已过期|到期|失效|已结束)|权益.*(失效|过期|到期|已结束))/i;
    const RE_QUOTA = /(you['’]?ve\s+reached\s+(your\s+)?(daily\s+|usage\s+)?limit|reached\s+the\s+limit|quota\s*(exceeded|limit|exhausted)|out\s+of\s+quota|已达到.*(上限|限额|限制)|额度.*(不足|已用完|已达上限|耗尽)|使用次数.*上限)/i;
    for (const sel of selectors) {
      let nodes;
      try { nodes = document.querySelectorAll(sel); } catch (e) { continue; }
      for (const el of nodes) {
        if (!el || el.offsetParent === null) continue;
        const txt = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
        if (!txt || txt.length > 420) continue;
        let kind = null;
        if (RE_MEM.test(txt)) kind = 'membership';
        else if (RE_QUOTA.test(txt)) kind = 'quota';
        if (kind) {
          quotaAlertSent = true;
          try {
            window.ipc.postMessage(JSON.stringify({
              type: 'quota_membership_alert',
              source,
              kind,
              detail: txt.slice(0, 180)
            }));
          } catch (e) {}
          return;
        }
      }
    }
  }

  let ticks = 0;
  const iv = setInterval(() => {
    detect(false);
    detectQuotaOrMembershipBanner();
    ticks++;
    if (ticks > 30) clearInterval(iv);
  }, 1800);
  setInterval(detectQuotaOrMembershipBanner, 5500);
  window.addEventListener('load', () => setTimeout(() => { detect(false); detectQuotaOrMembershipBanner(); }, 700));
  window.addEventListener('focus', () => { detect(false); detectQuotaOrMembershipBanner(); });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) { detect(false); detectQuotaOrMembershipBanner(); } });
})();"#;

fn get_or_create_account_context<'a>(
    contexts: &'a mut HashMap<String, WebContext>,
    install_dir: &Path,
    _account_id: &str,
) -> &'a mut WebContext {
    let subdir = unified_google_webview_subdir().to_string();
    if !contexts.contains_key(&subdir) {
        let dir = webview_data_dir_in(Some(install_dir), &subdir);
        contexts.insert(subdir.clone(), WebContext::new(Some(dir)));
    }
    contexts.get_mut(&subdir).unwrap()
}

struct ChildWinSpawnOpts<'a> {
    id: String,
    kind: &'a str,
    account_id: &'a str,
    account_label: &'a str,
    title: &'a str,
    custom_title: Option<String>,
    url: &'a str,
    logical_size: (f64, f64),
    cascade_index: usize,
    seq: u64,
    files: Vec<String>,
    extra_init_script: Option<&'a str>,
    initial_physical_rect: Option<(PhysicalPosition<i32>, PhysicalSize<u32>)>,
    initially_visible: bool,
    dark_mode: bool,
}

fn spawn_google_child_window_opts(
    target: &EventLoopWindowTarget<AppEvent>,
    event_proxy: EventLoopProxy<AppEvent>,
    google_ctx: &mut WebContext,
    opts: ChildWinSpawnOpts<'_>,
) -> Option<ManagedNativeWin> {
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let offset = (opts.cascade_index % 6) as f64;
    let mut wb = WindowBuilder::new()
        .with_title(opts.title)
        .with_min_inner_size(LogicalSize::new(360.0, 440.0))
        .with_visible(opts.initially_visible)
        .with_theme(Some(if opts.dark_mode { Theme::Dark } else { Theme::Light }))
        .with_window_icon(win_icon);

    if let Some((pos, size)) = opts.initial_physical_rect {
        wb = wb.with_position(pos).with_inner_size(size);
    } else {
        wb = wb
            .with_inner_size(LogicalSize::new(opts.logical_size.0, opts.logical_size.1))
            .with_position(LogicalPosition::new(110.0 + offset * 32.0, 72.0 + offset * 28.0));
    }

    let window = wb.build(target).ok()?;
    #[cfg(target_os = "windows")]
    apply_dwm_window_styling(window.hwnd(), opts.dark_mode, true);

    let ipc_acct_id = opts.account_id.to_string();
    let ipc_proxy = event_proxy.clone();
    let nw_acct_id = opts.account_id.to_string();
    let nw_acct_label = opts.account_label.to_string();
    let nw_proxy = event_proxy;
    let bg_rgba = if opts.dark_mode { (18, 19, 22, 255) } else { (250, 251, 253, 255) };
    let mut builder = WebViewBuilder::with_web_context(google_ctx)
        .with_background_color(bg_rgba)
        .with_initialization_script(GOOGLE_ACCOUNT_DETECT_JS);
    if let Some(extra_js) = opts.extra_init_script {
        builder = builder.with_initialization_script(extra_js);
    }
    let webview = builder
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) {
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("google_account") => {
                        if let Some(email) = v.get("email").and_then(|e| e.as_str()) {
                            let email = email.trim().to_string();
                            if !email.is_empty() && email.contains('@') {
                                let name = v
                                    .get("name")
                                    .and_then(|n| n.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty());
                                let _ = ipc_proxy.send_event(AppEvent::GoogleAccountDetected {
                                    account_id: ipc_acct_id.clone(),
                                    email,
                                    display_name: name,
                                });
                            }
                        }
                    }
                    Some("quota_membership_alert") => {
                        let source = v
                            .get("source")
                            .and_then(|s| s.as_str())
                            .unwrap_or("google")
                            .to_string();
                        let kind = v
                            .get("kind")
                            .and_then(|s| s.as_str())
                            .unwrap_or("quota")
                            .to_string();
                        let detail = v
                            .get("detail")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        let _ = ipc_proxy.send_event(AppEvent::QuotaMembershipDetected {
                            source,
                            kind,
                            detail,
                        });
                    }
                    Some("feedback_mail_status") => {
                        let status = v
                            .get("status")
                            .and_then(|s| s.as_str())
                            .unwrap_or("manual_ready")
                            .to_string();
                        let detail = v
                            .get("detail")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        let _ = ipc_proxy.send_event(AppEvent::FeedbackEmailResult {
                            status,
                            detail,
                        });
                    }
                    _ => {}
                }
            }
        })
        .with_url(opts.url)
        .with_new_window_req_handler(move |u| {
            let parsed_host = url::Url::parse(&u)
                .ok()
                .and_then(|p| p.host_str().map(|s| s.to_ascii_lowercase()));
            if let Some(ref host) = parsed_host {
                let is_auth_popup = host == "accounts.google.com"
                    || host == "myaccount.google.com"
                    || host == "ogs.google.com"
                    || host == "consent.google.com"
                    || host == "consent.youtube.com";
                if is_auth_popup {
                    return true;
                }
                let is_shared_domain = host == "google.com"
                    || host.ends_with(".google.com")
                    || host == "youtube.com"
                    || host.ends_with(".youtube.com")
                    || host == "youtu.be";
                if is_shared_domain {
                    let _ = nw_proxy.send_event(AppEvent::OpenBrowser {
                        url: u,
                        title: None,
                        account_id: nw_acct_id.clone(),
                        account_label: nw_acct_label.clone(),
                    });
                    return false;
                }
            }
            if u.starts_with("http://") || u.starts_with("https://") {
                open_url_in_browser(&u);
            }
            false
        })
        .build(&window)
        .ok()?;

    Some(ManagedNativeWin {
        webview,
        window,
        id: opts.id,
        kind: opts.kind.to_string(),
        account_id: opts.account_id.to_string(),
        account_label: opts.account_label.to_string(),
        title: opts.title.to_string(),
        custom_title: opts.custom_title,
        url: opts.url.to_string(),
        seq: opts.seq,
        files: opts.files,
        always_on_top: false,
        visible: opts.initially_visible,
        created_at: chrono::Local::now().format("%H:%M").to_string(),
    })
}

fn tabbar_rect_for_window(win: &Window) -> WryRect {
    let sf = win.scale_factor().max(1.0);
    let inner = win.inner_size();
    let bar_h = (TABBAR_LOGICAL_H * sf).round() as u32;
    WryRect {
        position: WryPhysPos::new(0i32, 0i32).into(),
        size: WryPhysSize::new(inner.width.max(1), bar_h.min(inner.height.max(1))).into(),
    }
}

fn content_rect_for_window(win: &Window) -> WryRect {
    let sf = win.scale_factor().max(1.0);
    let inner = win.inner_size();
    let bar_h = (TABBAR_LOGICAL_H * sf).round() as u32;
    WryRect {
        position: WryPhysPos::new(0i32, bar_h as i32).into(),
        size: WryPhysSize::new(inner.width.max(1), inner.height.saturating_sub(bar_h).max(1)).into(),
    }
}

fn layout_tabbed_window(tw: &TabbedWin) {
    let bar_rc = tabbar_rect_for_window(&tw.window);
    let body_rc = content_rect_for_window(&tw.window);
    let _ = tw.tabbar.set_bounds(bar_rc);
    for tab in &tw.tabs {
        let is_active = tab.id == tw.active_tab_id;
        let _ = tab.webview.set_bounds(body_rc);
        let _ = tab.webview.set_visible(is_active);
    }
}

fn clean_display_tab_title(raw: &str, kind: &str) -> Option<String> {
    let mut t = raw.trim().to_string();
    if t.is_empty() || t == "about:blank" {
        return None;
    }
    if kind == "notebooklm" {
        // Keep friendly auto-numbering on the generic NotebookLM homepage; adopt real notebook names
        if t.eq_ignore_ascii_case("NotebookLM")
            || t.eq_ignore_ascii_case("Google NotebookLM")
            || t == "登录 - Google 账号"
            || t.starts_with("Sign in")
        {
            return None;
        }
        for suffix in [" - NotebookLM", " — NotebookLM", " | NotebookLM"] {
            if let Some(stripped) = t.strip_suffix(suffix) {
                t = stripped.trim().to_string();
            }
        }
    }
    if t.is_empty() {
        return None;
    }
    let truncated: String = t.chars().take(36).collect();
    Some(truncated)
}

fn sync_tabbar_ui(tw: &TabbedWin, dark_mode: bool) {
    if let Some(active) = tw.tabs.iter().find(|t| t.id == tw.active_tab_id).or_else(|| tw.tabs.first()) {
        let os_title = if tw.tabs.len() > 1 {
            format!("{} · {} 个标签页", active.title, tw.tabs.len())
        } else {
            active.title.clone()
        };
        tw.window.set_title(&os_title);
    }
    let tab_items: Vec<serde_json::Value> = tw
        .tabs
        .iter()
        .map(|t| {
            let short_title = if t.kind == "notebooklm" {
                let cleaned = t.title.split(" [").next().unwrap_or(&t.title).trim();
                if let Some(num) = cleaned.strip_prefix("NotebookLM #") {
                    format!("笔记本 {}", num)
                } else {
                    cleaned.to_string()
                }
            } else {
                t.title
                    .split(" [")
                    .next()
                    .unwrap_or(&t.title)
                    .trim_start_matches("内置浏览器 · ")
                    .trim()
                    .to_string()
            };
            serde_json::json!({
                "id": t.id,
                "kind": t.kind,
                "title": short_title,
            })
        })
        .collect();
    let payload = serde_json::json!({
        "tabs": tab_items,
        "active_id": tw.active_tab_id,
        "pinned": tw.always_on_top,
        "dark": dark_mode,
    });
    let _ = tw.tabbar.evaluate_script(&format!(
        "window.__syncTabBar && window.__syncTabBar({});",
        payload
    ));
}

#[allow(clippy::too_many_arguments)]
fn build_google_tab_webview(
    parent_win: &Window,
    win_id: WindowId,
    bounds: WryRect,
    visible: bool,
    event_proxy: EventLoopProxy<AppEvent>,
    google_ctx: &mut WebContext,
    account_id: &str,
    account_label: &str,
    tab_id: &str,
    url: &str,
    dark_mode: bool,
) -> Option<WebView> {
    let bg_rgba = if dark_mode { (18, 19, 22, 255) } else { (250, 251, 253, 255) };
    let ipc_acct_id = account_id.to_string();
    let ipc_proxy = event_proxy.clone();
    let nw_acct_id = account_id.to_string();
    let nw_acct_label = account_label.to_string();
    let nw_proxy = event_proxy.clone();
    let title_tab_id = tab_id.to_string();
    let title_proxy = event_proxy;

    WebViewBuilder::with_web_context(google_ctx)
        .with_bounds(bounds)
        .with_visible(visible)
        .with_background_color(bg_rgba)
        .with_initialization_script(GOOGLE_ACCOUNT_DETECT_JS)
        .with_document_title_changed_handler(move |title| {
            let trimmed = title.trim().to_string();
            if !trimmed.is_empty() {
                let _ = title_proxy.send_event(AppEvent::TabTitleChanged {
                    win_id,
                    tab_id: title_tab_id.clone(),
                    title: trimmed,
                });
            }
        })
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) {
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("google_account") => {
                        if let Some(email) = v.get("email").and_then(|e| e.as_str()) {
                            let email = email.trim().to_string();
                            if !email.is_empty() && email.contains('@') {
                                let name = v
                                    .get("name")
                                    .and_then(|n| n.as_str())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty());
                                let _ = ipc_proxy.send_event(AppEvent::GoogleAccountDetected {
                                    account_id: ipc_acct_id.clone(),
                                    email,
                                    display_name: name,
                                });
                            }
                        }
                    }
                    Some("quota_membership_alert") => {
                        let source = v.get("source").and_then(|s| s.as_str()).unwrap_or("google").to_string();
                        let kind = v.get("kind").and_then(|s| s.as_str()).unwrap_or("quota").to_string();
                        let detail = v.get("detail").and_then(|s| s.as_str()).unwrap_or("").to_string();
                        let _ = ipc_proxy.send_event(AppEvent::QuotaMembershipDetected { source, kind, detail });
                    }
                    _ => {}
                }
            }
        })
        .with_url(url)
        .with_new_window_req_handler(move |u| {
            let parsed_host = url::Url::parse(&u)
                .ok()
                .and_then(|p| p.host_str().map(|s| s.to_ascii_lowercase()));
            if let Some(ref host) = parsed_host {
                let is_auth_popup = host == "accounts.google.com"
                    || host == "myaccount.google.com"
                    || host == "ogs.google.com"
                    || host == "consent.google.com"
                    || host == "consent.youtube.com";
                if is_auth_popup {
                    return true;
                }
                if host == "notebooklm.google.com" {
                    let _ = nw_proxy.send_event(AppEvent::SpawnNotebook {
                        title: None,
                        url: Some(u),
                        files: Vec::new(),
                        account_id: Some(nw_acct_id.clone()),
                        account_label: Some(nw_acct_label.clone()),
                    });
                    return false;
                }
            }
            if u.starts_with("http://") || u.starts_with("https://") {
                let _ = nw_proxy.send_event(AppEvent::OpenBrowser {
                    url: u,
                    title: None,
                    account_id: nw_acct_id.clone(),
                    account_label: nw_acct_label.clone(),
                });
            }
            false
        })
        .build_as_child(parent_win)
        .ok()
}

struct TabSeed {
    id: String,
    kind: String,
    title: String,
    custom_title: Option<String>,
    url: String,
    seq: u64,
    files: Vec<String>,
    created_at: String,
}

#[allow(clippy::too_many_arguments)]
fn spawn_tabbed_window(
    target: &EventLoopWindowTarget<AppEvent>,
    event_proxy: EventLoopProxy<AppEvent>,
    google_ctx: &mut WebContext,
    account_id: &str,
    account_label: &str,
    seed: TabSeed,
    logical_size: (f64, f64),
    cascade_index: usize,
    explicit_phys_pos: Option<PhysicalPosition<i32>>,
    dark_mode: bool,
) -> Option<TabbedWin> {
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let offset = (cascade_index % 6) as f64;
    let mut wb = WindowBuilder::new()
        .with_title(&seed.title)
        .with_min_inner_size(LogicalSize::new(560.0, 440.0))
        .with_inner_size(LogicalSize::new(logical_size.0, logical_size.1))
        .with_visible(true)
        .with_theme(Some(if dark_mode { Theme::Dark } else { Theme::Light }))
        .with_window_icon(win_icon);
    if let Some(pos) = explicit_phys_pos {
        wb = wb.with_position(pos);
    } else {
        wb = wb.with_position(LogicalPosition::new(110.0 + offset * 32.0, 68.0 + offset * 28.0));
    }
    let window = wb.build(target).ok()?;
    let win_id = window.id();
    #[cfg(target_os = "windows")]
    apply_dwm_window_styling(window.hwnd(), dark_mode, true);

    let bar_bg = if dark_mode { (13, 16, 23, 255) } else { (243, 245, 248, 255) };
    let bar_proxy = event_proxy.clone();
    let tabbar = WebViewBuilder::with_web_context(google_ctx)
        .with_bounds(tabbar_rect_for_window(&window))
        .with_background_color(bar_bg)
        .with_html(TABBAR_HTML)
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) {
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("tabbar_ready") => {
                        let _ = bar_proxy.send_event(AppEvent::TabBarReady { win_id });
                    }
                    Some("tab_select") => {
                        if let Some(tid) = v.get("tab_id").and_then(|s| s.as_str()) {
                            let _ = bar_proxy.send_event(AppEvent::TabSelect {
                                win_id,
                                tab_id: tid.to_string(),
                            });
                        }
                    }
                    Some("tab_close") => {
                        if let Some(tid) = v.get("tab_id").and_then(|s| s.as_str()) {
                            let _ = bar_proxy.send_event(AppEvent::TabClose {
                                win_id,
                                tab_id: tid.to_string(),
                            });
                        }
                    }
                    Some("tab_reorder") => {
                        if let (Some(tid), Some(idx)) = (
                            v.get("tab_id").and_then(|s| s.as_str()),
                            v.get("to_index").and_then(|n| n.as_u64()),
                        ) {
                            let _ = bar_proxy.send_event(AppEvent::TabReorder {
                                win_id,
                                tab_id: tid.to_string(),
                                to_index: idx as usize,
                            });
                        }
                    }
                    Some("tab_detach_click") => {
                        if let Some(tid) = v.get("tab_id").and_then(|s| s.as_str()) {
                            let _ = bar_proxy.send_event(AppEvent::TabDetachOrMerge {
                                source_win_id: win_id,
                                tab_id: tid.to_string(),
                                screen_x: 0,
                                screen_y: 0,
                                force_new_window: true,
                            });
                        }
                    }
                    Some("tab_drop_detach") => {
                        if let Some(tid) = v.get("tab_id").and_then(|s| s.as_str()) {
                            let sx = v.get("screen_x").and_then(|n| n.as_i64()).unwrap_or(0) as i32;
                            let sy = v.get("screen_y").and_then(|n| n.as_i64()).unwrap_or(0) as i32;
                            let _ = bar_proxy.send_event(AppEvent::TabDetachOrMerge {
                                source_win_id: win_id,
                                tab_id: tid.to_string(),
                                screen_x: sx,
                                screen_y: sy,
                                force_new_window: false,
                            });
                        }
                    }
                    Some("tab_nav") => {
                        if let Some(act) = v.get("action").and_then(|s| s.as_str()) {
                            let _ = bar_proxy.send_event(AppEvent::TabNav {
                                win_id,
                                action: act.to_string(),
                            });
                        }
                    }
                    Some("tab_new") => {
                        if let Some(kind) = v.get("kind").and_then(|s| s.as_str()) {
                            let _ = bar_proxy.send_event(AppEvent::TabNew {
                                win_id,
                                kind: kind.to_string(),
                            });
                        }
                    }
                    Some("tab_pin") => {
                        let _ = bar_proxy.send_event(AppEvent::TabPinToggle { win_id });
                    }
                    _ => {}
                }
            }
        })
        .build_as_child(&window)
        .ok()?;

    let content_wv = build_google_tab_webview(
        &window,
        win_id,
        content_rect_for_window(&window),
        true,
        event_proxy,
        google_ctx,
        account_id,
        account_label,
        &seed.id,
        &seed.url,
        dark_mode,
    )?;

    let active_id = seed.id.clone();
    let seq = seed.seq;
    let tw = TabbedWin {
        tabbar,
        tabs: vec![TabEntry {
            webview: content_wv,
            id: seed.id,
            kind: seed.kind,
            title: seed.title,
            custom_title: seed.custom_title,
            url: seed.url,
            seq: seed.seq,
            files: seed.files,
            created_at: seed.created_at,
        }],
        active_tab_id: active_id,
        account_id: account_id.to_string(),
        account_label: account_label.to_string(),
        always_on_top: false,
        last_focused_seq: seq,
        window,
    };
    sync_tabbar_ui(&tw, dark_mode);
    Some(tw)
}

fn add_tab_to_window(
    tw: &mut TabbedWin,
    event_proxy: EventLoopProxy<AppEvent>,
    google_ctx: &mut WebContext,
    seed: TabSeed,
    dark_mode: bool,
) -> bool {
    let win_id = tw.window.id();
    let Some(wv) = build_google_tab_webview(
        &tw.window,
        win_id,
        content_rect_for_window(&tw.window),
        true,
        event_proxy,
        google_ctx,
        &tw.account_id,
        &tw.account_label,
        &seed.id,
        &seed.url,
        dark_mode,
    ) else {
        return false;
    };
    for old in &tw.tabs {
        let _ = old.webview.set_visible(false);
    }
    tw.active_tab_id = seed.id.clone();
    tw.last_focused_seq = seed.seq;
    tw.tabs.push(TabEntry {
        webview: wv,
        id: seed.id,
        kind: seed.kind,
        title: seed.title,
        custom_title: seed.custom_title,
        url: seed.url,
        seq: seed.seq,
        files: seed.files,
        created_at: seed.created_at,
    });
    layout_tabbed_window(tw);
    sync_tabbar_ui(tw, dark_mode);
    tw.window.set_visible(true);
    tw.window.set_minimized(false);
    #[cfg(target_os = "windows")]
    force_bring_window_to_front(tw.window.hwnd());
    tw.window.set_focus();
    true
}

fn find_tabbed_merge_target(
    tabbed_wins: &HashMap<WindowId, TabbedWin>,
    exclude_win_id: WindowId,
    phys_x: i32,
    phys_y: i32,
) -> Option<WindowId> {
    let mut best: Option<(u64, WindowId)> = None;
    for (&wid, tw) in tabbed_wins {
        if wid == exclude_win_id || tw.window.is_minimized() || !tw.window.is_visible() {
            continue;
        }
        let sf = tw.window.scale_factor().max(1.0);
        let drop_zone_h = (116.0 * sf).round() as i32;
        #[cfg(target_os = "windows")]
        let rect_opt = get_dwm_visible_rect(tw.window.hwnd());
        #[cfg(not(target_os = "windows"))]
        let rect_opt = tw.window.outer_position().ok().map(|p| {
            let sz = tw.window.outer_size();
            (p.x, p.y, p.x + sz.width as i32, p.y + sz.height as i32)
        });
        if let Some((l, t, r, _b)) = rect_opt {
            if phys_x >= l && phys_x <= r && phys_y >= t - 12 && phys_y <= t + drop_zone_h {
                if best.map(|(s, _)| tw.last_focused_seq > s).unwrap_or(true) {
                    best = Some((tw.last_focused_seq, wid));
                }
            }
        }
    }
    best.map(|(_, wid)| wid)
}

/// Ultra-lightweight detached proxy guard mode (`--proxy-guard <parent_pid> <backup_json> <install_dir>`).
/// Runs BEFORE Tokio/Tao/WebView2 (~1.5 MB RAM, 0% CPU kernel wait) so if Easy2AGY is force-killed
/// in Task Manager or crashes, system network settings are restored within milliseconds.
fn run_proxy_guard_mode(args: &[String]) {
    let Some(parent_pid) = args.first().and_then(|s| s.parse::<u32>().ok()) else {
        return;
    };
    let Some(backup_path) = args.get(1).map(PathBuf::from) else {
        return;
    };
    let install_dir = args
        .get(2)
        .map(PathBuf::from)
        .or_else(|| backup_path.parent().and_then(|p| p.parent()).map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    trim_current_process_memory();
    wait_for_process_exit_blocking(parent_pid);

    let needs_restore = if backup_path.exists() {
        true
    } else if let Ok(cur) = read_current_system_proxy() {
        cur.enabled
            && looks_like_easy2agy_proxy(&cur.server)
            && std::net::TcpStream::connect(&cur.server).is_err()
    } else {
        false
    };

    if needs_restore {
        let _ = restore_system_proxy(&backup_path);
        let killed = stop_orphaned_mihomo_in_dir(&install_dir);
        let logger = StructuredLogger::new(&install_dir);
        if killed > 0 {
            logger.ok(
                "PROXY",
                format!(
                    "检测到主程序异常退出，守护进程已自动恢复系统正常网络并清理 {} 个残留内核",
                    killed
                ),
            );
        } else {
            logger.ok("PROXY", "检测到主程序异常退出，守护进程已自动恢复系统正常网络");
        }
    }
}

fn wake_existing_instance(current_exe: &Path) -> bool {
    let mut candidates = Vec::new();
    if let Some(dir) = current_exe.parent() {
        candidates.push(dir.join("data").join("bridge.json"));
    }
    if let Some(local_data) = dirs::data_local_dir() {
        candidates.push(local_data.join("Easy2AGY").join("active_bridge.json"));
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1200))
        .build()
    else {
        return false;
    };

    for attempt in 0..5 {
        for path in &candidates {
            let Ok(raw) = std::fs::read_to_string(path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(url) = v.get("url").and_then(|x| x.as_str()) else {
                continue;
            };
            let Some(token) = v.get("token").and_then(|x| x.as_str()) else {
                continue;
            };
            let pid = v.get("pid").and_then(|x| x.as_u64()).map(|p| p as u32);
            allow_foreground_wakeup(pid);
            let show_url = format!("{}/api/app/show", url.trim_end_matches('/'));
            let ok = rt.block_on(async {
                client
                    .post(&show_url)
                    .header("X-Easy2AGY-Token", token)
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false)
            });
            if ok {
                return true;
            }
        }
        if attempt < 4 {
            std::thread::sleep(Duration::from_millis(160));
        }
    }
    false
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Fast-path headless guard/recovery modes: ZERO Tokio, ZERO Tao, ZERO WebView2, ZERO Mutex!
    if args.get(1).map(|s| s.as_str()) == Some("--proxy-guard") {
        run_proxy_guard_mode(&args[2..]);
        return;
    }
    if args.get(1).map(|s| s.as_str()) == Some("--recover-proxy") {
        if let Some(p) = args.get(2) {
            let _ = recover_stale_proxy_if_needed(Path::new(p));
        }
        return;
    }

    install_panic_hook("Antigravity AI 助手");
    let current_exe = strip_windows_verbatim_prefix(
        &std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Easy2AGY.exe")),
    );

    // If restarted right after OTA update with `--wait-pid <old_pid>`, wait for the exiting old
    // process BEFORE deleting `.old`, acquiring the single-instance mutex, or opening WebView2!
    if let Some(pos) = args.iter().position(|a| a == "--wait-pid") {
        if let Some(pid_str) = args.get(pos + 1) {
            if let Ok(old_pid) = pid_str.parse::<u32>() {
                wait_for_pid_exit(old_pid, Duration::from_secs(10));
            }
        }
    }

    cleanup_old_update_artifacts(&current_exe);

    if args.iter().any(|a| a == "--uninstall") {
        run_uninstall_gui(current_exe);
        return;
    }

    if args.iter().any(|a| a == "--headless-smoke") {
        attach_parent_console_if_cli();
        if let Err(e) = run_headless_smoke(current_exe) {
            eprintln!("App smoke failed: {:#}", e);
            std::process::exit(1);
        }
        return;
    }

    let is_autostart = args.iter().any(|a| a == "--autostart");
    let is_post_update = args.iter().any(|a| a == "--post-update");

    // When restarting immediately after an OTA update, retry acquiring the single-instance lock
    // for up to 5 seconds so the old exiting instance has plenty of time to exit cleanly!
    let _guard = {
        let max_tries = if is_post_update { 25 } else { 1 };
        let mut acquired = None;
        for _ in 0..max_tries {
            if let Some(g) = SingleInstanceGuard::acquire("Local\\Easy2AGY_Daily_SingleInstance_V3") {
                acquired = Some(g);
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        match acquired {
            Some(g) => g,
            None => {
                if !is_autostart {
                    let _ = wake_existing_instance(&current_exe);
                }
                return;
            }
        }
    };

    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let cb_proxy = proxy.clone();
    let event_cb: Arc<dyn Fn(AppEvent) + Send + Sync> = Arc::new(move |ev| {
        let _ = cb_proxy.send_event(ev);
    });

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let ctrl = Arc::new(DailyController::initialize(current_exe, event_cb));
    install_shutdown_proxy_listener();
    if is_post_update {
        ctrl.logger.ok("UPDATE", format!("已成功升级并启动 v{}", APP_VERSION));
    }
    if is_autostart {
        rt.spawn(async {
            tokio::time::sleep(Duration::from_secs(6)).await;
            let _ = tokio::task::spawn_blocking(trim_process_tree_memory).await;
        });
    }

    let port = rt.block_on(start_daily_server(ctrl.clone())).unwrap();
    rt.block_on(async {
        *ctrl.server_port.write().await = port;
        let ws_name = ctrl.preset.read().await.family_workspace_name.clone();
        let ws = ensure_family_workspace(&ctrl.install_dir, &ws_name);
        write_local_bridge_manifest(&ctrl.install_dir, port, &ctrl.token, &ws);
    });
    ctrl.logger.ok(
        "BRIDGE",
        format!("AGY 本地控制桥就绪 (127.0.0.1:{} · Token 鉴权)", port),
    );

    let url = if is_autostart {
        format!("http://127.0.0.1:{}/?token={}&hidden=1", port, ctrl.token)
    } else {
        format!("http://127.0.0.1:{}/?token={}", port, ctrl.token)
    };
    let initial_title = rt.block_on(async { ctrl.preset.read().await.app_title.clone() });

    let primary_area = {
        let fallback_mon = event_loop.primary_monitor();
        let sf = fallback_mon
            .as_ref()
            .map(|m| m.scale_factor().max(1.0))
            .unwrap_or(1.0);
        get_primary_monitor_work_area(sf).unwrap_or_else(|| {
            if let Some(mon) = fallback_mon {
                let p = mon.position();
                let s = mon.size();
                let top_inset = if cfg!(target_os = "macos") {
                    (28.0 * sf).round() as i32
                } else {
                    0
                };
                let bot_inset = if cfg!(target_os = "macos") {
                    (54.0 * sf).round() as u32
                } else {
                    (48.0 * sf).round() as u32
                };
                MonitorWorkArea {
                    x: p.x,
                    y: p.y + top_inset,
                    width: s.width,
                    height: s.height.saturating_sub(bot_inset + top_inset as u32).max(480),
                    scale_factor: sf,
                }
            } else {
                MonitorWorkArea {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1040,
                    scale_factor: 1.0,
                }
            }
        })
    };
    let main_spec: AdaptiveWindowSpec = compute_adaptive_window_geometry(primary_area);
    let initial_sys_dark = is_system_dark_mode();

    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let mut wb = WindowBuilder::new()
        .with_title(&initial_title)
        .with_inner_size(LogicalSize::new(main_spec.logical_w, main_spec.logical_h))
        .with_min_inner_size(LogicalSize::new(main_spec.min_w, main_spec.min_h))
        .with_position(PhysicalPosition::new(main_spec.pos_x, main_spec.pos_y))
        .with_visible(false)
        .with_theme(Some(if initial_sys_dark { Theme::Dark } else { Theme::Light }))
        .with_window_icon(win_icon);

    #[cfg(target_os = "windows")]
    {
        wb = wb.with_decorations(false).with_undecorated_shadow(true);
    }
    #[cfg(target_os = "macos")]
    {
        wb = wb
            .with_titlebar_transparent(true)
            .with_title_hidden(true)
            .with_fullsize_content_view(true);
    }

    let window = wb.build(&event_loop).unwrap();
    #[cfg(target_os = "windows")]
    {
        apply_dwm_window_styling(window.hwnd(), initial_sys_dark, true);
        // Open directly at exact 16:9 physical window rectangle via SetWindowPos (bypassing tao's
        // AdjustWindowRectEx phantom-caption inflation on undecorated-shadow windows) while keeping
        // subsequent user resizing completely free above the minimum track size.
        let sf = window.scale_factor().max(1.0);
        let phys_w = (main_spec.logical_w * sf).round() as i32;
        let phys_h = (main_spec.logical_h * sf).round() as i32;
        let min_phys_w = (main_spec.min_w * sf).round() as i32;
        let min_phys_h = (main_spec.min_h * sf).round() as i32;
        install_min_track_guard(window.hwnd(), min_phys_w, min_phys_h);
        set_exact_window_rect(window.hwnd(), main_spec.pos_x, main_spec.pos_y, phys_w, phys_h);
    }
    if !is_autostart {
        window.set_visible(true);
    }
    let main_win_id = window.id();

    let mut app_web_context =
        WebContext::new(Some(webview_data_dir_in(Some(&ctrl.install_dir), "app")));
    let mut google_contexts: HashMap<String, WebContext> = HashMap::new();
    google_contexts.insert(
        "shared_google".to_string(),
        WebContext::new(Some(webview_data_dir_in(
            Some(&ctrl.install_dir),
            "shared_google",
        ))),
    );

    let platform_init_js = format!(
        "window.__E2A_PLATFORM = {:?}; window.__E2A_SYS_THEME = {:?};",
        if cfg!(target_os = "macos") { "macos" } else { "windows" },
        if initial_sys_dark { "dark" } else { "light" }
    );
    let drop_proxy = proxy.clone();
    let main_ipc_proxy = proxy.clone();
    let webview_res = WebViewBuilder::with_web_context(&mut app_web_context)
        .with_background_color(if initial_sys_dark { (13, 16, 23, 255) } else { (250, 249, 246, 255) })
        .with_initialization_script(&platform_init_js)
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) {
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("win_drag") => {
                        let _ = main_ipc_proxy.send_event(AppEvent::MainWindowDrag);
                    }
                    Some("win_resize") => {
                        if let Some(dir) = v
                            .get("dir")
                            .and_then(|d| d.as_str())
                            .and_then(parse_resize_direction)
                        {
                            let _ = main_ipc_proxy.send_event(AppEvent::MainWindowResize(dir));
                        }
                    }
                    Some("win_minimize") => {
                        let _ = main_ipc_proxy.send_event(AppEvent::MainWindowMinimize);
                    }
                    Some("win_toggle_max") => {
                        let _ = main_ipc_proxy.send_event(AppEvent::MainWindowToggleMaximize);
                    }
                    Some("win_close") => {
                        let _ = main_ipc_proxy.send_event(AppEvent::MainWindowClose);
                    }
                    Some("theme_changed") => {
                        let is_dark = v.get("theme").and_then(|t| t.as_str()) != Some("light");
                        let _ = main_ipc_proxy.send_event(AppEvent::ThemeChanged(is_dark));
                    }
                    _ => {}
                }
            }
        })
        .with_url(&url)
        .with_drag_drop_handler(move |ev| {
            match ev {
                DragDropEvent::Enter { .. } => {
                    let _ = drop_proxy.send_event(AppEvent::NativeDragState(true));
                }
                DragDropEvent::Leave => {
                    let _ = drop_proxy.send_event(AppEvent::NativeDragState(false));
                }
                DragDropEvent::Drop { paths, .. } => {
                    let _ = drop_proxy.send_event(AppEvent::NativeDragState(false));
                    if !paths.is_empty() {
                        let _ = drop_proxy.send_event(AppEvent::NativeFilesDropped(paths));
                    }
                }
                _ => {}
            }
            true
        })
        .with_devtools(cfg!(debug_assertions))
        .build(&window);
    let webview_opt = match webview_res {
        Ok(wv) => {
            configure_local_webview_permissions(&wv, port);
            Some(wv)
        }
        Err(e) => {
            let _ = std::fs::write(
                std::env::temp_dir().join("easy2agy_webview_fallback.log"),
                format!("WebView2 fallback: {}", e),
            );
            if !is_autostart {
                open_url_in_browser(&url);
            }
            window.set_visible(false);
            None
        }
    };

    // Clean, zero-emoji tray menu
    let tray_menu = Menu::new();
    let item_show = MenuItem::new("打开主界面", true, None);
    let item_launch = MenuItem::new("打开 Antigravity", true, None);
    let item_gemini = MenuItem::new("展开 / 收起 Gemini 侧窗", true, None);
    let item_translate = MenuItem::new("展开 / 收起 谷歌翻译", true, None);
    let item_nlm = MenuItem::new("新开 NotebookLM 窗体", true, None);
    let item_switch = MenuItem::new("切换更快合规线路", true, None);
    let item_update = MenuItem::new("刷新订阅", true, None);
    let item_quit = MenuItem::new("退出并恢复正常网络", true, None);
    let _ = tray_menu.append_items(&[
        &item_show,
        &item_launch,
        &item_gemini,
        &item_translate,
        &item_nlm,
        &PredefinedMenuItem::separator(),
        &item_switch,
        &item_update,
        &PredefinedMenuItem::separator(),
        &item_quit,
    ]);

    let id_show = item_show.id().clone();
    let id_launch = item_launch.id().clone();
    let id_gemini = item_gemini.id().clone();
    let id_translate = item_translate.id().clone();
    let id_nlm = item_nlm.id().clone();
    let id_switch = item_switch.id().clone();
    let id_update = item_update.id().clone();
    let id_quit = item_quit.id().clone();

    let _tray = TrayIconData::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32)
        .ok()
        .and_then(|icon| {
            TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip(&format!("{} v{}（左键打开）", initial_title, APP_VERSION))
                .with_icon(icon)
                .build()
                .ok()
        });

    let p_menu = proxy.clone();
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        if ev.id == id_show {
            let _ = p_menu.send_event(AppEvent::ShowMain);
        } else if ev.id == id_launch {
            let _ = p_menu.send_event(AppEvent::LaunchAgy);
        } else if ev.id == id_gemini {
            let _ = p_menu.send_event(AppEvent::OpenGemini {
                prompt: None,
                create_task: false,
                toggle: true,
                always_on_top: None,
                account_id: None,
                account_label: None,
            });
        } else if ev.id == id_translate {
            let _ = p_menu.send_event(AppEvent::OpenTranslate {
                text: None,
                toggle: true,
                always_on_top: None,
                account_id: String::new(),
                account_label: String::new(),
            });
        } else if ev.id == id_nlm {
            let _ = p_menu.send_event(AppEvent::SpawnNotebook {
                title: None,
                url: None,
                files: Vec::new(),
                account_id: None,
                account_label: None,
            });
        } else if ev.id == id_switch {
            let _ = p_menu.send_event(AppEvent::SwitchFast);
        } else if ev.id == id_update {
            let _ = p_menu.send_event(AppEvent::UpdateSub);
        } else if ev.id == id_quit {
            let _ = p_menu.send_event(AppEvent::RequestExit);
        }
    }));

    let p_click = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = ev
        {
            let _ = p_click.send_event(AppEvent::ShowMain);
        }
    }));

    let mut children: HashMap<WindowId, ManagedNativeWin> = HashMap::new();
    let mut tabbed_wins: HashMap<WindowId, TabbedWin> = HashMap::new();
    let mut gemini_wins: HashMap<String, WindowId> = HashMap::new();
    let mut translate_wins: HashMap<String, WindowId> = HashMap::new();
    let mut feedback_mail_win: Option<WindowId> = None;
    let mut tray_hidden_sidecar: Option<WindowId> = None;
    let mut nlm_counter: usize = 0;
    let mut browser_counter: usize = 0;
    let mut seq_counter: u64 = 0;
    let mut current_dark_mode: bool = initial_sys_dark;
    let mut session_restored: bool = false;

    if !is_autostart {
        let has_saved = rt.block_on(async {
            ctrl.local_state
                .read()
                .await
                .saved_window_session
                .as_ref()
                .map(|s| !s.windows.is_empty())
                .unwrap_or(false)
        });
        if has_saved {
            let restore_proxy = proxy.clone();
            let wait_ctrl = ctrl.clone();
            rt.spawn(async move {
                // Give opening typewriter intro & proxy startup a brief moment so restored web pages
                // load cleanly through the ready proxy without ERR_CONNECTION_FAILED.
                tokio::time::sleep(Duration::from_millis(1150)).await;
                for _ in 0..8 {
                    if wait_ctrl.active_proxy_port().await.is_some()
                        || wait_ctrl.should_yield_to_external_proxy().await.is_some()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(220)).await;
                }
                let _ = restore_proxy.send_event(AppEvent::RestoreSavedSession);
            });
        }
    }

    let ctrl_loop = ctrl.clone();
    let child_ipc_proxy = proxy.clone();
    event_loop.run(move |event, target, cf| {
        *cf = ControlFlow::Wait;
        let _keep = &app_web_context;

        match event {
            Event::WindowEvent { window_id, event: win_ev, .. } => {
                if window_id == main_win_id {
                    match win_ev {
                        WindowEvent::CloseRequested => {
                            let _ = child_ipc_proxy.send_event(AppEvent::MainWindowClose);
                        }
                        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                            #[cfg(target_os = "windows")]
                            {
                                let sf = scale_factor.max(1.0);
                                install_min_track_guard(
                                    window.hwnd(),
                                    (main_spec.min_w * sf).round() as i32,
                                    (main_spec.min_h * sf).round() as i32,
                                );
                            }
                        }
                        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                            if let Some(ref wv) = webview_opt {
                                let _ = wv.evaluate_script(&format!(
                                    "window.__onWinMaximized && window.__onWinMaximized({});",
                                    if window.is_maximized() { "true" } else { "false" }
                                ));
                            }
                            for w in children.values() {
                                if w.visible && (w.kind == "gemini" || w.kind == "translate") {
                                    position_sidecar_outside_right(&window, &w.window, false);
                                }
                            }
                        }
                        _ => {}
                    }
                } else if tabbed_wins.contains_key(&window_id) {
                    match win_ev {
                        WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                            if let Some(tw) = tabbed_wins.get(&window_id) {
                                layout_tabbed_window(tw);
                            }
                        }
                        WindowEvent::Focused(true) => {
                            seq_counter += 1;
                            if let Some(tw) = tabbed_wins.get_mut(&window_id) {
                                tw.last_focused_seq = seq_counter;
                            }
                        }
                        WindowEvent::CloseRequested => {
                            if let Some(removed) = tabbed_wins.remove(&window_id) {
                                let had_nb = removed.tabs.iter().any(|t| t.kind == "notebooklm");
                                if had_nb {
                                    renumber_notebook_windows(&mut children, &mut tabbed_wins, current_dark_mode);
                                }
                                sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                                if let Some(ref wv) = webview_opt {
                                    let _ = wv.evaluate_script("window.pollStatus && window.pollStatus();");
                                }
                            }
                        }
                        _ => {}
                    }
                } else if let WindowEvent::CloseRequested = win_ev {
                    if let Some(removed) = children.remove(&window_id) {
                        if tray_hidden_sidecar == Some(window_id) {
                            tray_hidden_sidecar = None;
                        }
                        if feedback_mail_win == Some(window_id) {
                            feedback_mail_win = None;
                        }
                        if removed.kind == "gemini" {
                            gemini_wins.retain(|_, v| *v != window_id);
                        } else if removed.kind == "translate" {
                            translate_wins.retain(|_, v| *v != window_id);
                        } else if removed.kind == "notebooklm" {
                            renumber_notebook_windows(&mut children, &mut tabbed_wins, current_dark_mode);
                        }
                        // If user closed an extra login window without signing in, clean up the empty slot automatically
                        if removed.kind == "account_login" {
                            let closed_acct = removed.account_id.clone();
                            rt.block_on(async {
                                let mut st = ctrl_loop.local_state.write().await;
                                let before = st.accounts.len();
                                st.sanitize_accounts(Some(&ctrl_loop.install_dir));
                                if st.accounts.len() != before {
                                    let _ = st.save();
                                    ctrl_loop.logger.info(
                                        "ACCOUNT",
                                        format!("未完成新账号登录（{}），已自动回到原账号", closed_acct),
                                    );
                                }
                            });
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                        if let Some(ref wv) = webview_opt {
                            let _ = wv.evaluate_script("window.pollStatus && window.pollStatus();");
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::MainWindowDrag) => {
                let _ = window.drag_window();
            }

            Event::UserEvent(AppEvent::MainWindowResize(dir)) => {
                if !window.is_maximized() {
                    let _ = window.drag_resize_window(dir);
                }
            }

            Event::UserEvent(AppEvent::MainWindowMinimize) => {
                window.set_minimized(true);
            }

            Event::UserEvent(AppEvent::MainWindowToggleMaximize) => {
                let next_max = !window.is_maximized();
                window.set_maximized(next_max);
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script(&format!(
                        "window.__onWinMaximized && window.__onWinMaximized({});",
                        if next_max { "true" } else { "false" }
                    ));
                }
            }

            Event::UserEvent(AppEvent::MainWindowClose) => {
                let min_tray = rt.block_on(async {
                    ctrl_loop.local_state.read().await.minimize_to_tray
                });
                if min_tray && webview_opt.is_some() {
                    window.set_visible(false);
                    if let Some(ref wv) = webview_opt {
                        let _ = wv.evaluate_script(
                            "window.__setAppHidden && window.__setAppHidden(true);",
                        );
                    }
                    tray_hidden_sidecar = None;
                    let mut hid_sidecar = false;
                    for (&wid, w) in children.iter_mut() {
                        if w.visible && (w.kind == "gemini" || w.kind == "translate") {
                            w.window.set_visible(false);
                            w.visible = false;
                            tray_hidden_sidecar = Some(wid);
                            hid_sidecar = true;
                        }
                    }
                    if hid_sidecar {
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                    }
                    // Release idle WebView2 & app working-set memory back to Windows
                    rt.spawn(async {
                        tokio::time::sleep(Duration::from_millis(450)).await;
                        let _ = tokio::task::spawn_blocking(trim_process_tree_memory).await;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        let _ = tokio::task::spawn_blocking(trim_process_tree_memory).await;
                    });
                } else {
                    let _ = child_ipc_proxy.send_event(AppEvent::RequestExit);
                }
            }

            Event::UserEvent(AppEvent::ThemeChanged(dark_mode)) => {
                current_dark_mode = dark_mode;
                let bg = if dark_mode { (16, 18, 22, 255) } else { (250, 251, 253, 255) };
                if let Some(ref wv) = webview_opt {
                    let _ = wv.set_background_color(bg);
                }
                for tw in tabbed_wins.values() {
                    let _ = tw.tabbar.evaluate_script(&format!(
                        "window.__setTabTheme && window.__setTabTheme({});",
                        if dark_mode { "true" } else { "false" }
                    ));
                }
                #[cfg(target_os = "windows")]
                {
                    apply_dwm_window_styling(window.hwnd(), dark_mode, true);
                    for w in children.values() {
                        apply_dwm_window_styling(w.window.hwnd(), dark_mode, true);
                    }
                    for tw in tabbed_wins.values() {
                        apply_dwm_window_styling(tw.window.hwnd(), dark_mode, true);
                    }
                }
            }

            Event::UserEvent(AppEvent::ShowMain) => {
                if let Some(ref wv) = webview_opt {
                    window.set_visible(true);
                    window.set_minimized(false);
                    #[cfg(target_os = "windows")]
                    force_bring_window_to_front(window.hwnd());
                    window.set_focus();
                    let _ = wv.evaluate_script(
                        "window.__setAppHidden && window.__setAppHidden(false);",
                    );
                    if let Some(swid) = tray_hidden_sidecar.take() {
                        if let Some(sw) = children.get_mut(&swid) {
                            position_sidecar_outside_right(&window, &sw.window, false);
                            sw.window.set_visible(true);
                            sw.visible = true;
                            sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                        }
                    }
                    if !session_restored {
                        let has_saved = rt.block_on(async {
                            ctrl_loop
                                .local_state
                                .read()
                                .await
                                .saved_window_session
                                .as_ref()
                                .map(|s| !s.windows.is_empty())
                                .unwrap_or(false)
                        });
                        if has_saved {
                            let rp = child_ipc_proxy.clone();
                            rt.spawn(async move {
                                tokio::time::sleep(Duration::from_millis(320)).await;
                                let _ = rp.send_event(AppEvent::RestoreSavedSession);
                            });
                        }
                    }
                } else {
                    open_url_in_browser(&url);
                }
            }

            Event::UserEvent(AppEvent::RestoreSavedSession) => {
                if session_restored {
                    return;
                }
                session_restored = true;
                let saved_opt = rt.block_on(async {
                    ctrl_loop.local_state.read().await.saved_window_session.clone()
                });
                let Some(saved) = saved_opt else { return; };
                if saved.windows.is_empty() {
                    return;
                }
                ctrl_loop.logger.info(
                    "APP",
                    format!("正在恢复上次保存的 {} 个窗口...", saved.windows.len()),
                );
                let (acc_id, acc_label) = rt.block_on(async {
                    let st = ctrl_loop.local_state.read().await;
                    let a = st.active_account();
                    (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                });
                let mut restored_sidecar = false;
                for entry in saved.windows {
                    match entry.kind.as_str() {
                        "gemini" if !restored_sidecar => {
                            restored_sidecar = true;
                            let _ = child_ipc_proxy.send_event(AppEvent::OpenGemini {
                                prompt: None,
                                create_task: false,
                                toggle: false,
                                always_on_top: Some(entry.always_on_top),
                                account_id: Some(acc_id.clone()),
                                account_label: Some(acc_label.clone()),
                            });
                        }
                        "translate" if !restored_sidecar => {
                            restored_sidecar = true;
                            let _ = child_ipc_proxy.send_event(AppEvent::OpenTranslate {
                                text: None,
                                toggle: false,
                                always_on_top: Some(entry.always_on_top),
                                account_id: acc_id.clone(),
                                account_label: acc_label.clone(),
                            });
                        }
                        "notebooklm" => {
                            let _ = child_ipc_proxy.send_event(AppEvent::SpawnNotebook {
                                title: entry.title,
                                url: entry.url,
                                files: Vec::new(),
                                account_id: Some(acc_id.clone()),
                                account_label: Some(acc_label.clone()),
                            });
                        }
                        "browser" => {
                            if let Some(u) = entry.url.filter(|u| {
                                (u.starts_with("http://") || u.starts_with("https://"))
                                    && !u.contains("mail.google.com/mail/?view=cm")
                            }) {
                                let _ = child_ipc_proxy.send_event(AppEvent::OpenBrowser {
                                    url: u,
                                    title: entry.title,
                                    account_id: acc_id.clone(),
                                    account_label: acc_label.clone(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }

            Event::UserEvent(AppEvent::OpenGemini {
                prompt,
                create_task,
                toggle,
                always_on_top,
                account_id,
                account_label,
            }) => {
                let (acc_id, acc_label) = match (account_id, account_label) {
                    (Some(id), Some(lb)) => (id, lb),
                    _ => rt.block_on(async {
                        let st = ctrl_loop.local_state.read().await;
                        let a = st.active_account();
                        (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                    }),
                };

                // Hide any visible Translate sidecar and any other account's Gemini wing
                for w in children.values_mut() {
                    if w.visible
                        && (w.kind == "translate"
                            || (w.kind == "gemini" && w.account_id != acc_id))
                    {
                        w.window.set_visible(false);
                        w.visible = false;
                    }
                }

                if let Some(&gid) = gemini_wins.get(&acc_id) {
                    if let Some(g) = children.get_mut(&gid) {
                        if toggle && g.visible && prompt.is_none() {
                            g.window.set_visible(false);
                            g.visible = false;
                        } else {
                            position_sidecar_outside_right(&window, &g.window, true);
                            g.window.set_visible(true);
                            g.window.set_minimized(false);
                            if let Some(pin) = always_on_top {
                                g.always_on_top = pin;
                                g.window.set_always_on_top(pin);
                            }
                            g.window.set_focus();
                            g.visible = true;
                            if let Some(ref p) = prompt {
                                let _ = g.webview.evaluate_script(
                                    &build_gemini_prompt_injection_js(p, create_task, true),
                                );
                            }
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                        return;
                    }
                }

                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                let win_id_str = format!("gemini-{}", acc_id);
                let win_title = if acc_label.is_empty() {
                    "Gemini 侧窗".to_string()
                } else {
                    format!("Gemini 侧窗 · {}", acc_label)
                };
                let init_prompt_js = prompt
                    .as_ref()
                    .map(|p| build_gemini_prompt_injection_js(p, create_task, true));
                let pre_rect = compute_sidecar_spawn_rect(&window, true);
                let area = current_monitor_work_area_for_window(&window);
                let spec = compute_adaptive_window_geometry(area);
                seq_counter += 1;
                if let Some(mut g) = spawn_google_child_window_opts(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    ChildWinSpawnOpts {
                        id: win_id_str,
                        kind: "gemini",
                        account_id: &acc_id,
                        account_label: &acc_label,
                        title: &win_title,
                        custom_title: None,
                        url: "https://gemini.google.com/app",
                        logical_size: (spec.sidecar_w, spec.logical_h),
                        cascade_index: 0,
                        seq: seq_counter,
                        files: Vec::new(),
                        extra_init_script: init_prompt_js.as_deref(),
                        initial_physical_rect: pre_rect,
                        initially_visible: false,
                        dark_mode: current_dark_mode,
                    },
                ) {
                    position_sidecar_outside_right(&window, &g.window, true);
                    if let Some(pin) = always_on_top {
                        g.always_on_top = pin;
                        g.window.set_always_on_top(pin);
                    }
                    g.window.set_visible(true);
                    g.window.set_focus();
                    g.visible = true;
                    let wid = g.window.id();
                    gemini_wins.insert(acc_id, wid);
                    children.insert(wid, g);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    open_url_in_browser("https://gemini.google.com/app");
                }
            }

            Event::UserEvent(AppEvent::SpawnNotebook {
                title,
                url: nb_url_opt,
                files,
                account_id,
                account_label,
            }) => {
                let (acc_id, acc_label) = match (account_id, account_label) {
                    (Some(id), Some(lb)) => (id, lb),
                    _ => rt.block_on(async {
                        let st = ctrl_loop.local_state.read().await;
                        let a = st.active_account();
                        (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                    }),
                };
                nlm_counter += 1;
                seq_counter += 1;
                let id = format!("nlm-{}", nlm_counter);
                let custom_title = title
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let auto_next_idx = children
                    .values()
                    .filter(|w| w.kind == "notebooklm" && w.custom_title.is_none())
                    .count()
                    + tabbed_wins
                        .values()
                        .flat_map(|tw| tw.tabs.iter())
                        .filter(|t| t.kind == "notebooklm" && t.custom_title.is_none())
                        .count()
                    + 1;
                let label = format_notebook_title(
                    auto_next_idx,
                    custom_title.as_deref(),
                    &acc_label,
                );
                let nb_url = nb_url_opt
                    .filter(|u| u.starts_with("https://notebooklm.google.com"))
                    .unwrap_or_else(|| "https://notebooklm.google.com/".to_string());
                let seed = TabSeed {
                    id,
                    kind: "notebooklm".into(),
                    title: label,
                    custom_title,
                    url: nb_url.clone(),
                    seq: seq_counter,
                    files,
                    created_at: chrono::Local::now().format("%H:%M").to_string(),
                };
                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                let target_host = tabbed_wins
                    .iter()
                    .filter(|(_, tw)| tw.account_id == acc_id)
                    .max_by_key(|(_, tw)| tw.last_focused_seq)
                    .map(|(wid, _)| *wid);

                let opened = if let Some(host_wid) = target_host {
                    tabbed_wins
                        .get_mut(&host_wid)
                        .map(|tw| add_tab_to_window(tw, child_ipc_proxy.clone(), ctx, seed, current_dark_mode))
                        .unwrap_or(false)
                } else {
                    let area = current_monitor_work_area_for_window(&window);
                    let spec = compute_adaptive_window_geometry(area);
                    if let Some(tw) = spawn_tabbed_window(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        &acc_id,
                        &acc_label,
                        seed,
                        (spec.browser_w, spec.browser_h),
                        auto_next_idx,
                        None,
                        current_dark_mode,
                    ) {
                        let wid = tw.window.id();
                        tabbed_wins.insert(wid, tw);
                        true
                    } else {
                        false
                    }
                };
                if opened {
                    renumber_notebook_windows(&mut children, &mut tabbed_wins, current_dark_mode);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    open_url_in_browser(&nb_url);
                }
            }

            Event::UserEvent(AppEvent::OpenTranslate {
                text,
                toggle,
                always_on_top,
                account_id,
                account_label,
            }) => {
                let (acc_id, acc_label) = if !account_id.is_empty() {
                    (account_id, account_label)
                } else {
                    rt.block_on(async {
                        let st = ctrl_loop.local_state.read().await;
                        let a = st.active_account();
                        (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                    })
                };

                // Mutual switching: hide any visible Gemini sidecar and other translate windows
                for w in children.values_mut() {
                    if w.visible
                        && (w.kind == "gemini"
                            || (w.kind == "translate" && w.account_id != acc_id))
                    {
                        w.window.set_visible(false);
                        w.visible = false;
                    }
                }

                let text_opt = text.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

                if let Some(&tid) = translate_wins.get(&acc_id) {
                    if let Some(t) = children.get_mut(&tid) {
                        if toggle && t.visible && text_opt.is_none() {
                            t.window.set_visible(false);
                            t.visible = false;
                        } else {
                            position_sidecar_outside_right(&window, &t.window, true);
                            t.window.set_visible(true);
                            t.window.set_minimized(false);
                            if let Some(pin) = always_on_top {
                                t.always_on_top = pin;
                                t.window.set_always_on_top(pin);
                            }
                            t.window.set_focus();
                            t.visible = true;
                            if let Some(ref txt) = text_opt {
                                let _ = t
                                    .webview
                                    .evaluate_script(&build_translate_populate_js(txt));
                            }
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                        return;
                    }
                }

                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                let win_key = format!("translate-{}", acc_id);
                let tr_title = if acc_label.is_empty() {
                    "谷歌翻译".to_string()
                } else {
                    format!("谷歌翻译 · {}", acc_label)
                };
                let tr_url = build_translate_url(text_opt.as_deref());
                let pre_rect = compute_sidecar_spawn_rect(&window, true);
                let area = current_monitor_work_area_for_window(&window);
                let spec = compute_adaptive_window_geometry(area);
                seq_counter += 1;
                if let Some(mut win) = spawn_google_child_window_opts(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    ChildWinSpawnOpts {
                        id: win_key,
                        kind: "translate",
                        account_id: &acc_id,
                        account_label: &acc_label,
                        title: &tr_title,
                        custom_title: None,
                        url: &tr_url,
                        logical_size: (spec.sidecar_w, spec.logical_h),
                        cascade_index: 0,
                        seq: seq_counter,
                        files: Vec::new(),
                        extra_init_script: None,
                        initial_physical_rect: pre_rect,
                        initially_visible: false,
                        dark_mode: current_dark_mode,
                    },
                ) {
                    position_sidecar_outside_right(&window, &win.window, true);
                    if let Some(pin) = always_on_top {
                        win.always_on_top = pin;
                        win.window.set_always_on_top(pin);
                    }
                    win.window.set_visible(true);
                    win.window.set_focus();
                    win.visible = true;
                    let wid = win.window.id();
                    translate_wins.insert(acc_id, wid);
                    children.insert(wid, win);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    open_url_in_browser(&tr_url);
                }
            }

            Event::UserEvent(AppEvent::OpenBrowser {
                url: br_url,
                title,
                account_id,
                account_label,
            }) => {
                let (acc_id, acc_label) = if !account_id.is_empty() {
                    (account_id, account_label)
                } else {
                    rt.block_on(async {
                        let st = ctrl_loop.local_state.read().await;
                        let a = st.active_account();
                        (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                    })
                };
                browser_counter += 1;
                seq_counter += 1;
                let id = format!("browser-{}", browser_counter);
                let custom_title = title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
                let base_title = match custom_title.clone() {
                    Some(t) => t,
                    None => {
                        let host = url::Url::parse(&br_url)
                            .ok()
                            .and_then(|p| p.host_str().map(|s| s.to_string()))
                            .unwrap_or_else(|| "网页".to_string());
                        if host.contains("youtube.com") || host == "youtu.be" {
                            "YouTube".to_string()
                        } else if host.contains("mail.google.com") {
                            "Gmail".to_string()
                        } else if host.contains("drive.google.com") {
                            "Google Drive".to_string()
                        } else if host.contains("github.com") {
                            "GitHub".to_string()
                        } else if host.contains("google.com") {
                            "Google".to_string()
                        } else {
                            host
                        }
                    }
                };
                let full_title = if acc_label.is_empty() {
                    base_title
                } else {
                    format!("{} [{}]", base_title, acc_label)
                };
                let seed = TabSeed {
                    id,
                    kind: "browser".into(),
                    title: full_title,
                    custom_title,
                    url: br_url.clone(),
                    seq: seq_counter,
                    files: Vec::new(),
                    created_at: chrono::Local::now().format("%H:%M").to_string(),
                };
                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                let target_host = tabbed_wins
                    .iter()
                    .filter(|(_, tw)| tw.account_id == acc_id)
                    .max_by_key(|(_, tw)| tw.last_focused_seq)
                    .map(|(wid, _)| *wid);

                let opened = if let Some(host_wid) = target_host {
                    tabbed_wins
                        .get_mut(&host_wid)
                        .map(|tw| add_tab_to_window(tw, child_ipc_proxy.clone(), ctx, seed, current_dark_mode))
                        .unwrap_or(false)
                } else {
                    let area = current_monitor_work_area_for_window(&window);
                    let spec = compute_adaptive_window_geometry(area);
                    if let Some(tw) = spawn_tabbed_window(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        &acc_id,
                        &acc_label,
                        seed,
                        (spec.browser_w, spec.browser_h),
                        browser_counter,
                        None,
                        current_dark_mode,
                    ) {
                        let wid = tw.window.id();
                        tabbed_wins.insert(wid, tw);
                        true
                    } else {
                        false
                    }
                };
                if opened {
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    open_url_in_browser(&br_url);
                }
            }

            Event::UserEvent(AppEvent::SendEmbeddedFeedbackEmail {
                url: mail_url,
                full_body,
                account_id,
                account_label,
            }) => {
                if let Some(old_wid) = feedback_mail_win.take() {
                    children.remove(&old_wid);
                }
                let (acc_id, acc_label) = if !account_id.is_empty() {
                    (account_id, account_label)
                } else {
                    rt.block_on(async {
                        let st = ctrl_loop.local_state.read().await;
                        let a = st.active_account();
                        (a.id.clone(), ctrl_loop.format_account_for_window(&st, &a))
                    })
                };
                seq_counter += 1;
                let auto_js = build_gmail_autosend_js(&full_body);
                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                if let Some(win) = spawn_google_child_window_opts(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    ChildWinSpawnOpts {
                        id: "feedback-mail-bg".into(),
                        kind: "feedback_mail",
                        account_id: &acc_id,
                        account_label: &acc_label,
                        title: "发送问题反馈",
                        custom_title: Some("发送问题反馈".into()),
                        url: &mail_url,
                        logical_size: (760.0, 620.0),
                        cascade_index: 1,
                        seq: seq_counter,
                        files: Vec::new(),
                        extra_init_script: Some(&auto_js),
                        initial_physical_rect: None,
                        initially_visible: false,
                        dark_mode: current_dark_mode,
                    },
                ) {
                    let wid = win.window.id();
                    feedback_mail_win = Some(wid);
                    children.insert(wid, win);
                    let fallback_proxy = child_ipc_proxy.clone();
                    rt.spawn(async move {
                        tokio::time::sleep(Duration::from_secs(12)).await;
                        let _ = fallback_proxy.send_event(AppEvent::FeedbackEmailResult {
                            status: "timeout_manual".into(),
                            detail: "自动发送超时，已为您显示预填好的发送窗口，请直接点发送".into(),
                        });
                    });
                } else {
                    let _ = child_ipc_proxy.send_event(AppEvent::FeedbackEmailResult {
                        status: "error".into(),
                        detail: "无法启动内置发送组件，请点下方「复制内容」发送给维护者".into(),
                    });
                }
            }

            Event::UserEvent(AppEvent::FeedbackEmailResult { status, detail }) => {
                match status.as_str() {
                    "sent" => {
                        if let Some(wid) = feedback_mail_win.take() {
                            children.remove(&wid);
                            sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                        }
                        ctrl_loop.logger.ok("SUPPORT", "问题反馈邮件已通过当前账号成功发送");
                    }
                    "timeout_manual" => {
                        // Ignore stale timeout if the feedback window already completed and closed
                        let Some(wid) = feedback_mail_win else { return; };
                        if let Some(w) = children.get_mut(&wid) {
                            if !w.visible {
                                w.window.set_visible(true);
                                w.window.set_minimized(false);
                                w.window.set_focus();
                                w.visible = true;
                            } else {
                                return;
                            }
                        }
                    }
                    "need_login" | "manual_ready" => {
                        if let Some(wid) = feedback_mail_win {
                            if let Some(w) = children.get_mut(&wid) {
                                w.window.set_visible(true);
                                w.window.set_minimized(false);
                                w.window.set_focus();
                                w.visible = true;
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(ref wv) = webview_opt {
                    let payload = serde_json::json!({
                        "status": status,
                        "detail": detail,
                    });
                    let _ = wv.evaluate_script(&format!(
                        "window.__onFeedbackSendStatus && window.__onFeedbackSendStatus({});",
                        payload
                    ));
                }
            }

            Event::UserEvent(AppEvent::OpenAccountLogin {
                account_id,
                account_label,
                add_session,
            }) => {
                let login_url = if add_session {
                    "https://accounts.google.com/AddSession?continue=https%3A%2F%2Fmyaccount.google.com%2F"
                } else {
                    "https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Fmyaccount.google.com%2F"
                };
                let win_key = format!("login-{}", account_id);
                let existing = children
                    .iter()
                    .find(|(_, w)| w.id == win_key)
                    .map(|(k, _)| *k);
                if let Some(wid) = existing {
                    if let Some(w) = children.get_mut(&wid) {
                        w.window.set_visible(true);
                        w.window.set_minimized(false);
                        w.window.set_focus();
                        w.visible = true;
                        let url_json = serde_json::to_string(login_url).unwrap_or_default();
                        let _ = w.webview.evaluate_script(&format!(
                            "window.location.href = {};",
                            url_json
                        ));
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    seq_counter += 1;
                    let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &account_id);
                    if let Some(win) = spawn_google_child_window_opts(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        ChildWinSpawnOpts {
                            id: win_key,
                            kind: "account_login",
                            account_id: &account_id,
                            account_label: &account_label,
                            title: "登录 Google 账号",
                            custom_title: Some("登录 Google 账号".into()),
                            url: login_url,
                            logical_size: (540.0, 680.0),
                            cascade_index: 1,
                            seq: seq_counter,
                            files: Vec::new(),
                            extra_init_script: None,
                            initial_physical_rect: None,
                            initially_visible: true,
                            dark_mode: current_dark_mode,
                        },
                    ) {
                        let wid = win.window.id();
                        children.insert(wid, win);
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                    }
                }
            }

            Event::UserEvent(AppEvent::QuotaMembershipDetected {
                source,
                kind,
                detail,
            }) => {
                let is_mem = kind == "membership";
                let source_cn = match source.as_str() {
                    "gemini" => "Gemini",
                    "notebooklm" => "NotebookLM",
                    _ => "Google AI",
                };
                let msg = if is_mem {
                    format!("检测到 {} 会员权益已失效或到期", source_cn)
                } else {
                    format!("检测到 {} 额度已达上限", source_cn)
                };
                let hint = if detail.trim().is_empty() {
                    format!("可用当前账号直接发邮件给 {} 处理", SUPPORT_EMAIL)
                } else {
                    detail.clone()
                };
                rt.block_on(async {
                    *ctrl_loop.dismissed_quota_sig.write().await = None;
                    *ctrl_loop.quota_status.write().await = AgyQuotaStatus {
                        limit_reached: true,
                        kind: Some(kind.clone()),
                        source: Some(source.clone()),
                        message: Some(msg.clone()),
                        reset_hint: Some(hint),
                        detected_at: Some(chrono::Local::now().format("%H:%M").to_string()),
                    };
                    ctrl_loop.logger.warn("QUOTA", msg);
                });
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script("window.pollStatus && window.pollStatus();");
                }
            }

            Event::UserEvent(AppEvent::LogoutAccount) => {
                // Wipe live WebView2 cookie jar before tearing down shared Google child/tabbed windows
                if let Some(first_child) = children.values().next() {
                    clear_webview_cookies_live(&first_child.webview);
                } else if let Some(first_tab) = tabbed_wins.values().flat_map(|tw| tw.tabs.iter()).next() {
                    clear_webview_cookies_live(&first_tab.webview);
                }
                children.clear();
                tabbed_wins.clear();
                gemini_wins.clear();
                translate_wins.clear();
                tray_hidden_sidecar = None;
                feedback_mail_win = None;
                google_contexts.clear();
                clear_webview_session_cookies(&ctrl_loop.install_dir);
                sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script("window.pollStatus && window.pollStatus();");
                }
            }

            Event::UserEvent(AppEvent::RefreshAccountDetect) => {
                for w in children.values() {
                    let _ = w
                        .webview
                        .evaluate_script("window.__e2aDetectAccount && window.__e2aDetectAccount(true);");
                }
                for tw in tabbed_wins.values() {
                    for tab in &tw.tabs {
                        let _ = tab
                            .webview
                            .evaluate_script("window.__e2aDetectAccount && window.__e2aDetectAccount(true);");
                    }
                }
            }

            Event::UserEvent(AppEvent::GoogleAccountDetected {
                account_id,
                email,
                display_name,
            }) => {
                let changed_win_tag = rt.block_on(async {
                    let mut st = ctrl_loop.local_state.write().await;
                    let mut changed = false;
                    if st.account_signed_out {
                        st.account_signed_out = false;
                        changed = true;
                    }
                    // If another existing slot already holds this exact email, switch to it cleanly
                    if let Some(existing_id) = st
                        .accounts
                        .iter()
                        .find(|a| {
                            a.id != account_id
                                && a.email
                                    .as_deref()
                                    .map(|e| e.eq_ignore_ascii_case(&email))
                                    .unwrap_or(false)
                        })
                        .map(|a| a.id.clone())
                    {
                        if st.active_account_id != existing_id {
                            st.active_account_id = existing_id;
                            changed = true;
                        }
                        st.sanitize_accounts(Some(&ctrl_loop.install_dir));
                    } else if let Some(idx) = st
                        .accounts
                        .iter()
                        .position(|a| a.id == account_id)
                        .or_else(|| (!st.accounts.is_empty()).then_some(0))
                    {
                        let acc = &mut st.accounts[idx];
                        if acc.email.as_deref() != Some(email.as_str()) {
                            acc.email = Some(email.clone());
                            acc.label = email.clone();
                            changed = true;
                        }
                        if display_name.is_some() && acc.display_name != display_name {
                            acc.display_name = display_name.clone();
                            changed = true;
                        }
                    }
                    if changed {
                        let _ = st.save();
                        ctrl_loop
                            .logger
                            .ok("ACCOUNT", format!("已识别当前登录账号：{}", email));
                    }
                    let multi = st.accounts.len() > 1;
                    let tag = if multi {
                        email.split('@').next().unwrap_or(&email).to_string()
                    } else {
                        String::new()
                    };
                    (changed, tag)
                });

                if changed_win_tag.0 {
                    for w in children.values_mut() {
                        if w.account_id == account_id {
                            w.account_label = changed_win_tag.1.clone();
                        }
                    }
                    for tw in tabbed_wins.values_mut() {
                        if tw.account_id == account_id {
                            tw.account_label = changed_win_tag.1.clone();
                        }
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                }
            }

            Event::UserEvent(AppEvent::WindowAction { id, action }) => {
                let found_wid = children
                    .iter()
                    .find(|(_, w)| w.id == id)
                    .map(|(k, _)| *k);
                if let Some(wid) = found_wid {
                    let target_kind = children
                        .get(&wid)
                        .map(|w| w.kind.clone())
                        .unwrap_or_default();
                    let is_docked = target_kind == "gemini" || target_kind == "translate";
                    match action.as_str() {
                        "focus" => {
                            if is_docked {
                                for (&owid, ow) in children.iter_mut() {
                                    if owid != wid
                                        && ow.visible
                                        && (ow.kind == "gemini" || ow.kind == "translate")
                                    {
                                        ow.window.set_visible(false);
                                        ow.visible = false;
                                    }
                                }
                            }
                            if let Some(w) = children.get_mut(&wid) {
                                if is_docked {
                                    position_sidecar_outside_right(&window, &w.window, true);
                                }
                                w.window.set_visible(true);
                                w.window.set_minimized(false);
                                w.window.set_focus();
                                w.visible = true;
                            }
                        }
                        "toggle" => {
                            let cur_vis = children.get(&wid).map(|w| w.visible).unwrap_or(false);
                            if is_docked && !cur_vis {
                                for (&owid, ow) in children.iter_mut() {
                                    if owid != wid
                                        && ow.visible
                                        && (ow.kind == "gemini" || ow.kind == "translate")
                                    {
                                        ow.window.set_visible(false);
                                        ow.visible = false;
                                    }
                                }
                            }
                            if let Some(w) = children.get_mut(&wid) {
                                if cur_vis {
                                    w.window.set_visible(false);
                                    w.visible = false;
                                } else {
                                    if is_docked {
                                        position_sidecar_outside_right(&window, &w.window, true);
                                    }
                                    w.window.set_visible(true);
                                    w.window.set_minimized(false);
                                    w.window.set_focus();
                                    w.visible = true;
                                }
                            }
                        }
                        "pin" => {
                            if let Some(w) = children.get_mut(&wid) {
                                w.always_on_top = !w.always_on_top;
                                w.window.set_always_on_top(w.always_on_top);
                            }
                        }
                        "close" => {
                            if let Some(removed) = children.remove(&wid) {
                                if removed.kind == "gemini" {
                                    gemini_wins.retain(|_, v| *v != wid);
                                } else if removed.kind == "translate" {
                                    translate_wins.retain(|_, v| *v != wid);
                                } else if removed.kind == "notebooklm" {
                                    renumber_notebook_windows(&mut children, &mut tabbed_wins, current_dark_mode);
                                }
                            }
                        }
                        _ => {}
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                } else {
                    let found_tab_win = tabbed_wins
                        .iter()
                        .find(|(_, tw)| tw.tabs.iter().any(|t| t.id == id))
                        .map(|(wid, _)| *wid);
                    if let Some(twid) = found_tab_win {
                        match action.as_str() {
                            "focus" | "toggle" => {
                                seq_counter += 1;
                                if let Some(tw) = tabbed_wins.get_mut(&twid) {
                                    tw.active_tab_id = id.clone();
                                    tw.last_focused_seq = seq_counter;
                                    layout_tabbed_window(tw);
                                    sync_tabbar_ui(tw, current_dark_mode);
                                    tw.window.set_visible(true);
                                    tw.window.set_minimized(false);
                                    #[cfg(target_os = "windows")]
                                    force_bring_window_to_front(tw.window.hwnd());
                                    tw.window.set_focus();
                                }
                            }
                            "pin" => {
                                if let Some(tw) = tabbed_wins.get_mut(&twid) {
                                    tw.always_on_top = !tw.always_on_top;
                                    tw.window.set_always_on_top(tw.always_on_top);
                                    sync_tabbar_ui(tw, current_dark_mode);
                                }
                            }
                            "close" => {
                                let _ = child_ipc_proxy.send_event(AppEvent::TabClose {
                                    win_id: twid,
                                    tab_id: id,
                                });
                            }
                            _ => {}
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                    }
                }
            }

            Event::UserEvent(AppEvent::TabBarReady { win_id }) => {
                if let Some(tw) = tabbed_wins.get(&win_id) {
                    layout_tabbed_window(tw);
                    sync_tabbar_ui(tw, current_dark_mode);
                }
            }

            Event::UserEvent(AppEvent::TabSelect { win_id, tab_id }) => {
                seq_counter += 1;
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    if tw.tabs.iter().any(|t| t.id == tab_id) {
                        tw.active_tab_id = tab_id;
                        tw.last_focused_seq = seq_counter;
                        layout_tabbed_window(tw);
                        sync_tabbar_ui(tw, current_dark_mode);
                    }
                }
            }

            Event::UserEvent(AppEvent::TabClose { win_id, tab_id }) => {
                let mut should_remove_win = false;
                let mut closed_nb = false;
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    if let Some(pos) = tw.tabs.iter().position(|t| t.id == tab_id) {
                        let removed = tw.tabs.remove(pos);
                        closed_nb = removed.kind == "notebooklm";
                        if tw.tabs.is_empty() {
                            should_remove_win = true;
                        } else {
                            if tw.active_tab_id == tab_id {
                                let next_idx = pos.min(tw.tabs.len() - 1);
                                tw.active_tab_id = tw.tabs[next_idx].id.clone();
                            }
                            layout_tabbed_window(tw);
                            sync_tabbar_ui(tw, current_dark_mode);
                        }
                    }
                }
                if should_remove_win {
                    tabbed_wins.remove(&win_id);
                }
                if closed_nb {
                    renumber_notebook_windows(&mut children, &mut tabbed_wins, current_dark_mode);
                }
                sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script("window.pollStatus && window.pollStatus();");
                }
            }

            Event::UserEvent(AppEvent::TabReorder {
                win_id,
                tab_id,
                to_index,
            }) => {
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    if let Some(from) = tw.tabs.iter().position(|t| t.id == tab_id) {
                        let target_idx = to_index.min(tw.tabs.len().saturating_sub(1));
                        if from != target_idx {
                            let item = tw.tabs.remove(from);
                            tw.tabs.insert(target_idx, item);
                            sync_tabbar_ui(tw, current_dark_mode);
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::TabDetachOrMerge {
                source_win_id,
                tab_id,
                screen_x,
                screen_y,
                force_new_window,
            }) => {
                let Some(src_info) = tabbed_wins.get(&source_win_id).and_then(|tw| {
                    let pos = tw.tabs.iter().position(|t| t.id == tab_id)?;
                    let t = &tw.tabs[pos];
                    let live_url = t
                        .webview
                        .url()
                        .ok()
                        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                        .unwrap_or_else(|| t.url.clone());
                    let sf = tw.window.scale_factor().max(1.0);
                    Some((
                        tw.tabs.len(),
                        tw.account_id.clone(),
                        tw.account_label.clone(),
                        sf,
                        TabSeed {
                            id: t.id.clone(),
                            kind: t.kind.clone(),
                            title: t.title.clone(),
                            custom_title: t.custom_title.clone(),
                            url: live_url,
                            seq: t.seq,
                            files: t.files.clone(),
                            created_at: t.created_at.clone(),
                        },
                    ))
                }) else {
                    return;
                };
                let (src_len, acc_id, acc_label, sf, seed) = src_info;
                let (phys_x, phys_y) = get_cursor_physical_pos().unwrap_or_else(|| {
                    ((screen_x as f64 * sf).round() as i32, (screen_y as f64 * sf).round() as i32)
                });
                let merge_target = if force_new_window {
                    None
                } else {
                    find_tabbed_merge_target(&tabbed_wins, source_win_id, phys_x, phys_y)
                };

                if merge_target.is_none() && src_len <= 1 {
                    return;
                }

                let mut remove_src_win = false;
                if let Some(src_tw) = tabbed_wins.get_mut(&source_win_id) {
                    if let Some(pos) = src_tw.tabs.iter().position(|t| t.id == tab_id) {
                        src_tw.tabs.remove(pos);
                        if src_tw.tabs.is_empty() {
                            remove_src_win = true;
                        } else {
                            if src_tw.active_tab_id == tab_id {
                                let next_idx = pos.min(src_tw.tabs.len() - 1);
                                src_tw.active_tab_id = src_tw.tabs[next_idx].id.clone();
                            }
                            layout_tabbed_window(src_tw);
                            sync_tabbar_ui(src_tw, current_dark_mode);
                        }
                    }
                }
                if remove_src_win {
                    tabbed_wins.remove(&source_win_id);
                }

                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                if let Some(dst_wid) = merge_target {
                    if let Some(dst_tw) = tabbed_wins.get_mut(&dst_wid) {
                        let _ = add_tab_to_window(dst_tw, child_ipc_proxy.clone(), ctx, seed, current_dark_mode);
                    }
                } else {
                    let area = current_monitor_work_area_for_window(&window);
                    let spec = compute_adaptive_window_geometry(area);
                    let drop_pos = if force_new_window {
                        None
                    } else {
                        let dx = (phys_x - (160.0 * sf).round() as i32)
                            .clamp(area.x, area.x + area.width as i32 - 360);
                        let dy = (phys_y - (26.0 * sf).round() as i32)
                            .clamp(area.y, area.y + area.height as i32 - 260);
                        Some(PhysicalPosition::new(dx, dy))
                    };
                    if let Some(new_tw) = spawn_tabbed_window(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        &acc_id,
                        &acc_label,
                        seed,
                        (spec.browser_w, spec.browser_h),
                        tabbed_wins.len() + 1,
                        drop_pos,
                        current_dark_mode,
                    ) {
                        let new_wid = new_tw.window.id();
                        tabbed_wins.insert(new_wid, new_tw);
                    }
                }
                sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
            }

            Event::UserEvent(AppEvent::TabNav { win_id, action }) => {
                if let Some(tw) = tabbed_wins.get(&win_id) {
                    if let Some(tab) = tw.tabs.iter().find(|t| t.id == tw.active_tab_id) {
                        let js = match action.as_str() {
                            "back" => "history.back();",
                            "forward" => "history.forward();",
                            "reload" => "location.reload();",
                            _ => "",
                        };
                        if !js.is_empty() {
                            let _ = tab.webview.evaluate_script(js);
                        }
                    }
                }
            }

            Event::UserEvent(AppEvent::TabNew { win_id, kind }) => {
                let Some((acc_id, acc_label)) = tabbed_wins
                    .get(&win_id)
                    .map(|tw| (tw.account_id.clone(), tw.account_label.clone()))
                else {
                    return;
                };
                seq_counter += 1;
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    tw.last_focused_seq = seq_counter;
                }
                if kind == "notebooklm" {
                    let _ = child_ipc_proxy.send_event(AppEvent::SpawnNotebook {
                        title: None,
                        url: None,
                        files: Vec::new(),
                        account_id: Some(acc_id),
                        account_label: Some(acc_label),
                    });
                } else {
                    let _ = child_ipc_proxy.send_event(AppEvent::OpenBrowser {
                        url: "https://www.google.com".into(),
                        title: Some("Google".into()),
                        account_id: acc_id,
                        account_label: acc_label,
                    });
                }
            }

            Event::UserEvent(AppEvent::TabPinToggle { win_id }) => {
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    tw.always_on_top = !tw.always_on_top;
                    tw.window.set_always_on_top(tw.always_on_top);
                    sync_tabbar_ui(tw, current_dark_mode);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                }
            }

            Event::UserEvent(AppEvent::TabTitleChanged {
                win_id,
                tab_id,
                title,
            }) => {
                let mut updated = false;
                if let Some(tw) = tabbed_wins.get_mut(&win_id) {
                    if let Some(tab) = tw.tabs.iter_mut().find(|t| t.id == tab_id) {
                        if let Some(clean) = clean_display_tab_title(&title, &tab.kind) {
                            let next_title = if tw.account_label.is_empty() {
                                clean
                            } else {
                                format!("{} [{}]", clean, tw.account_label)
                            };
                            if tab.title != next_title {
                                tab.title = next_title;
                                if tab.kind == "notebooklm" {
                                    tab.custom_title = Some(tab.title.split(" [").next().unwrap_or(&tab.title).to_string());
                                }
                                updated = true;
                            }
                        }
                    }
                    if updated {
                        sync_tabbar_ui(tw, current_dark_mode);
                    }
                }
                if updated {
                    sync_windows_snapshot(&rt, &ctrl_loop, &children, &tabbed_wins);
                }
            }

            Event::UserEvent(AppEvent::UiControl {
                navigate,
                theme,
                scale,
                spotlight_id,
                open_tool,
                show_main,
            }) => {
                if show_main && webview_opt.is_some() {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                    if let Some(ref wv) = webview_opt {
                        let _ = wv.evaluate_script(
                            "window.__setAppHidden && window.__setAppHidden(false);",
                        );
                    }
                }
                if let Some(ref wv) = webview_opt {
                    let payload = serde_json::json!({
                        "navigate": navigate,
                        "theme": theme,
                        "scale": scale,
                        "spotlight_id": spotlight_id,
                        "open_tool": open_tool,
                    });
                    let js = format!(
                        "window.__agyUiControl && window.__agyUiControl({});",
                        payload
                    );
                    let _ = wv.evaluate_script(&js);
                }
            }

            Event::UserEvent(AppEvent::NativeDragState(hovering)) => {
                if let Some(ref wv) = webview_opt {
                    let _ = wv.evaluate_script(&format!(
                        "window.__onNativeDragHover && window.__onNativeDragHover({});",
                        if hovering { "true" } else { "false" }
                    ));
                }
            }

            Event::UserEvent(AppEvent::NativeFilesDropped(paths)) => {
                let described = describe_picked_files(&paths);
                if !described.is_empty() {
                    if let Some(ref wv) = webview_opt {
                        let payload = serde_json::to_string(&described).unwrap_or_else(|_| "[]".into());
                        let _ = wv.evaluate_script(&format!(
                            "window.__onNativeFilesDropped && window.__onNativeFilesDropped({});",
                            payload
                        ));
                    }
                }
            }

            Event::UserEvent(AppEvent::LaunchAgy) => {
                let c = ctrl_loop.clone();
                rt.spawn(async move {
                    if let Err(e) = launch_or_drive_antigravity(&c, None, Vec::new(), false).await {
                        c.logger.warn("AGY", format!("唤起 Antigravity 桌面端失败：{}", e));
                    }
                });
            }

            Event::UserEvent(AppEvent::SwitchFast) => {
                let c = ctrl_loop.clone();
                rt.spawn(async move {
                    if matches!(c.ensure_proxy_ready(false).await, Ok(t) if t.is_builtin()) {
                        if let Ok((n, ms)) = c.mihomo.lock().await.switch_to_next_fast_node().await {
                            c.record_switched_fast_node(&n).await;
                            c.logger.ok("PROXY", format!("托盘切线 -> {} ({}ms)", n, ms));
                        }
                    }
                });
            }

            Event::UserEvent(AppEvent::UpdateSub) => {
                let c = ctrl_loop.clone();
                rt.spawn(async move {
                    let _ = c.refresh_subscription(true).await;
                });
            }

            Event::UserEvent(AppEvent::RequestExit) => {
                let exit_mode = rt.block_on(async { ctrl_loop.local_state.read().await.exit_save_mode });
                match exit_mode {
                    ExitSaveMode::Ask => {
                        if let Some(ref wv) = webview_opt {
                            let names = summarize_open_windows_for_exit(&children, &tabbed_wins, tray_hidden_sidecar);
                            window.set_visible(true);
                            window.set_minimized(false);
                            window.set_focus();
                            let _ = wv.evaluate_script(
                                "window.__setAppHidden && window.__setAppHidden(false);",
                            );
                            let payload = serde_json::to_string(&names).unwrap_or_else(|_| "[]".into());
                            let _ = wv.evaluate_script(&format!(
                                "window.__showExitPrompt && window.__showExitPrompt({});",
                                payload
                            ));
                        } else {
                            children.clear();
                            tabbed_wins.clear();
                            rt.block_on(ctrl_loop.cleanup_before_exit());
                            *cf = ControlFlow::Exit;
                        }
                    }
                    ExitSaveMode::AlwaysSave => {
                        let session = capture_open_windows_session(&children, &tabbed_wins, tray_hidden_sidecar);
                        rt.block_on(async {
                            let mut st = ctrl_loop.local_state.write().await;
                            st.saved_window_session = if session.windows.is_empty() {
                                None
                            } else {
                                Some(session)
                            };
                            let _ = st.save();
                        });
                        children.clear();
                        tabbed_wins.clear();
                        rt.block_on(ctrl_loop.cleanup_before_exit());
                        *cf = ControlFlow::Exit;
                    }
                    ExitSaveMode::NeverSave => {
                        rt.block_on(async {
                            let mut st = ctrl_loop.local_state.write().await;
                            if st.saved_window_session.is_some() {
                                st.saved_window_session = None;
                                let _ = st.save();
                            }
                        });
                        children.clear();
                        tabbed_wins.clear();
                        rt.block_on(ctrl_loop.cleanup_before_exit());
                        *cf = ControlFlow::Exit;
                    }
                }
            }

            Event::UserEvent(AppEvent::ConfirmQuit {
                save_windows,
                dont_ask_again,
            }) => {
                let session = if save_windows {
                    Some(capture_open_windows_session(&children, &tabbed_wins, tray_hidden_sidecar))
                } else {
                    None
                };
                rt.block_on(async {
                    let mut st = ctrl_loop.local_state.write().await;
                    if dont_ask_again {
                        st.exit_save_mode = if save_windows {
                            ExitSaveMode::AlwaysSave
                        } else {
                            ExitSaveMode::NeverSave
                        };
                    }
                    st.saved_window_session = session.filter(|s| !s.windows.is_empty());
                    let _ = st.save();
                });
                children.clear();
                tabbed_wins.clear();
                rt.block_on(ctrl_loop.cleanup_before_exit());
                *cf = ControlFlow::Exit;
            }

            Event::UserEvent(AppEvent::Quit) => {
                children.clear();
                tabbed_wins.clear();
                rt.block_on(ctrl_loop.cleanup_before_exit());
                *cf = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                emergency_restore_registered_proxy();
            }
            _ => {}
        }
    });
}

async fn bind_preferred_local_listener() -> Result<TcpListener> {
    for port in PREFERRED_SERVER_PORT_START..=PREFERRED_SERVER_PORT_END {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)).await {
            return Ok(listener);
        }
    }
    Ok(TcpListener::bind("127.0.0.1:0").await?)
}

async fn start_daily_server(c: Arc<DailyController>) -> Result<u16> {
    let listener = bind_preferred_local_listener().await?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/api/status", get(handle_status))
        .route("/api/progress", get(handle_progress))
        .route("/api/accounts/select", post(handle_account_select))
        .route("/api/accounts/add-login", post(handle_account_add_login))
        .route("/api/accounts/remove", post(handle_account_remove))
        .route("/api/accounts/logout", post(handle_account_logout))
        .route("/api/accounts/open-login", post(handle_account_open_login))
        .route("/api/accounts/refresh", post(handle_accounts_refresh))
        .route("/api/network/probe-egress", post(handle_probe_egress))
        .route("/api/agy/prepare-cli", post(handle_agy_cli_prepare))
        .route("/api/proxy/start", post(handle_proxy_start))
        .route("/api/proxy/stop", post(handle_proxy_stop))
        .route("/api/proxy/switch-fast", post(handle_switch_fast))
        .route("/api/proxy/test-all", post(handle_test_all_nodes))
        .route("/api/proxy/select-node", post(handle_select_node))
        .route("/api/proxy/routing-mode", post(handle_routing_mode))
        .route("/api/sub/update", post(handle_sub_update))
        .route("/api/sub/test", post(handle_test_sub))
        .route("/api/sub/set-custom", post(handle_set_custom_sub))
        .route("/api/update/status", get(handle_update_status))
        .route("/api/update/check", post(handle_update_check))
        .route("/api/update/apply", post(handle_update_apply))
        .route("/api/update/set-repo", post(handle_set_github_repo))
        .route("/api/announcement/dismiss", post(handle_dismiss_announcement))
        .route("/api/support/feedback-preview", get(handle_feedback_preview))
        .route("/api/support/send-feedback", post(handle_send_feedback))
        .route("/api/support/compose-email", post(handle_support_compose_email))
        .route("/api/agy/launch", post(handle_agy_launch))
        .route("/api/agy/update", post(handle_agy_update))
        .route("/api/auth/browser-login", post(handle_browser_login))
        .route("/api/auth/remote-start", post(handle_remote_start))
        .route("/api/auth/remote-submit", post(handle_remote_submit))
        .route("/api/auth/remote-cancel", post(handle_remote_cancel))
        .route("/api/tools/run-with-files", post(handle_tool_run_with_files))
        .route("/api/files/pick-only", post(handle_pick_files_only))
        .route("/api/files/pick-stage", post(handle_pick_and_stage_files))
        .route("/api/diagnostics/run", post(handle_diag_run))
        .route("/api/diagnostics/fix", post(handle_diag_fix))
        .route("/api/logs", get(handle_logs_get))
        .route("/api/diag-bundle", get(handle_diag_bundle))
        .route("/api/clipboard/copy", post(handle_copy))
        .route("/api/settings/update", post(handle_settings))
        .route("/api/open-folder", post(handle_open_folder))
        .route("/api/open-url", post(handle_open_url))
        .route("/api/app/open-uninstall", post(handle_open_uninstall))
        .route("/api/app/show", post(handle_show_main))
        .route("/api/app/quit", post(handle_quit))
        .route("/api/app/confirm-quit", post(handle_confirm_quit))
        // Open Engineering API Catalog & Computer-Use Bridge
        .route("/api/engineering/schema", get(handle_engineering_schema))
        .route("/api/engineering/invoke", post(handle_engineering_invoke))
        .route("/api/cu/windows", get(handle_cu_windows))
        .route("/api/cu/inspect", post(handle_cu_inspect))
        .route("/api/cu/screenshot", post(handle_cu_screenshot))
        .route("/api/cu/act", post(handle_cu_act))
        // Open AGY Local Control Bridge endpoints
        .route("/api/agent/gemini/open", post(handle_agent_gemini_open))
        .route("/api/agent/translate/open", post(handle_agent_translate_open))
        .route("/api/agent/translate/clipboard", post(handle_agent_translate_clipboard))
        .route("/api/agent/browser/open", post(handle_agent_browser_open))
        .route("/api/agent/notebooklm/open", post(handle_agent_notebooklm_open))
        .route("/api/agent/ui/control", post(handle_agent_ui_control))
        .route("/api/agent/windows", get(handle_agent_windows))
        .route("/api/agent/windows/action", post(handle_agent_window_action))
        .route("/api/agent/proxy/heal", post(handle_switch_fast))
        .route("/api/agent/logs", get(handle_logs_get))
        .route("/api/agent/diag-bundle", get(handle_diag_bundle))
        .route("/api/agent/quota", post(handle_agent_quota))
        .route("/api/agent/assist", post(handle_agent_assist))
        .route("/api/agent/execute", post(handle_agent_execute))
        .with_state(c.clone());

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Background Task 1: Boot services + periodic subscription & GitHub release checks
    let bg = c.clone();
    tokio::spawn(async move {
        bg.boot_services().await;
        let mut iv = tokio::time::interval(Duration::from_secs(1800));
        iv.tick().await;
        let mut ticks = 0u32;
        loop {
            iv.tick().await;
            ticks = ticks.wrapping_add(1);
            let st = bg.local_state.read().await.clone();
            let preset = bg.preset.read().await.clone();
            let due = st
                .last_sub_update
                .map(|t| (Utc::now() - t).num_hours() >= preset.auto_update_hours.max(1) as i64)
                .unwrap_or(true);
            if due && !st.effective_subscription_url(&preset).is_empty() {
                let port = bg.active_proxy_port().await;
                let _ = bg.apply_remote_config_if_configured(port).await;
                let _ = bg.refresh_subscription(true).await;
                if let Ok(rel) = fetch_latest_official_release(port).await {
                    *bg.latest_agy.write().await = Some(rel);
                }
            }
            // Check GitHub Releases every 4 hours (8 x 30min)
            if ticks % 8 == 0 {
                let _ = bg.check_app_update_now().await;
            }
        }
    });

    // Background Task 2: Proxy auto-heal watchdog & passive AGY quota monitor (every 60s)
    let wd = c.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(25)).await;
        let mut consecutive_fail = 0u8;
        let mut iv = tokio::time::interval(Duration::from_secs(60));
        loop {
            iv.tick().await;
            // Passive quota scan (respect user dismissal of the same log hit)
            let detected = tokio::task::spawn_blocking(detect_agy_quota_from_logs)
                .await
                .unwrap_or_default();
            if detected.limit_reached {
                let det_sig = format!(
                    "{}|{}|{}",
                    detected.kind.as_deref().unwrap_or(""),
                    detected.source.as_deref().unwrap_or(""),
                    detected.message.as_deref().unwrap_or("")
                );
                let is_dismissed = wd
                    .dismissed_quota_sig
                    .read()
                    .await
                    .as_deref()
                    == Some(det_sig.as_str());
                if !is_dismissed {
                    let mut cur = wd.quota_status.write().await;
                    if !cur.limit_reached {
                        wd.logger.warn(
                            "QUOTA",
                            detected
                                .message
                                .as_deref()
                                .unwrap_or("检测到 Antigravity 当前周期额度达上限"),
                        );
                    }
                    *cur = detected;
                }
            }

            // Proxy connectivity auto-heal & external Clash coexistence check
            let (heal_on, yield_ext) = {
                let st = wd.local_state.read().await;
                (st.auto_heal_proxy, st.yield_to_external_proxy)
            };
            let proxy_port = {
                let mut m = wd.mihomo.lock().await;
                if m.is_running() { Some(m.mixed_port) } else { None }
            };
            let Some(p) = proxy_port else {
                consecutive_fail = 0;
                if yield_ext && detect_active_external_proxy().is_some() {
                    wd.spawn_egress_geo_refresh(false);
                } else {
                    wd.clear_egress_geo().await;
                }
                continue;
            };
            wd.spawn_egress_geo_refresh(false);

            // If user opened their own Clash client while Easy2AGY's built-in Mihomo was running,
            // yield immediately so we NEVER fight over Windows/macOS system proxy!
            // (Skip if the user explicitly clicked "改用内置" during this session.)
            if yield_ext && !wd.manual_builtin_override.load(Ordering::Relaxed) {
                if let Some(ext) = detect_active_external_proxy() {
                    wd.cleanup_before_exit().await;
                    wd.logger.ok(
                        "PROXY",
                        format!(
                            "检测到外部代理 {}（{}）已启动，内置加速已自动避让避免冲突",
                            ext.app_name, ext.server
                        ),
                    );
                    consecutive_fail = 0;
                    continue;
                }
            }

            if !heal_on {
                consecutive_fail = 0;
                continue;
            }

            // Self-check Windows/macOS system proxy so external resets never leave proxy silently bypassed
            let expected_proxy = format!("127.0.0.1:{}", p);
            if let Ok(cur_sys) = read_current_system_proxy() {
                if !cur_sys.enabled || !cur_sys.server.contains(&expected_proxy) {
                    let procs = detect_running_processes();
                    if procs.other_proxies.is_empty()
                        && enable_system_proxy(p, &wd.proxy_backup_path()).is_ok()
                    {
                        wd.logger.warn(
                            "PROXY",
                            format!("检测到系统代理被外部重置，已自动恢复托管 (127.0.0.1:{})", p),
                        );
                    }
                }
            }

            if quick_probe_google(p).await.is_some() {
                consecutive_fail = 0;
            } else {
                consecutive_fail = consecutive_fail.saturating_add(1);
                if consecutive_fail >= 2 {
                    consecutive_fail = 0;
                    wd.logger.warn("PROXY", "连续探活超时，后台自动切换更快合规节点...");
                    if let Ok((node, ms)) = wd.mihomo.lock().await.switch_to_next_fast_node().await {
                        wd.record_switched_fast_node(&node).await;
                        wd.logger.ok("PROXY", format!("后台自愈完成 -> {} ({}ms)", node, ms));
                    }
                }
            }
        }
    });

    Ok(port)
}

fn run_headless_smoke(exe: PathBuf) -> Result<()> {
    let smoke_dir = std::env::temp_dir().join(format!("e2agy_smoke_{}", rand::random::<u32>()));
    std::fs::create_dir_all(&smoke_dir)?;
    let smoke_dir_cleanup = smoke_dir.clone();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let res = rt.block_on(async {
        let captured_events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let cap_cb = captured_events.clone();
        let ctrl = Arc::new(DailyController::initialize_in_dir(
            exe,
            Some(smoke_dir),
            Arc::new(move |ev| {
                let tag = match ev {
                    AppEvent::UiControl { navigate, theme, scale, open_tool, .. } => {
                        format!("UiControl(nav={:?},theme={:?},scale={:?},tool={:?})", navigate, theme, scale, open_tool)
                    }
                    AppEvent::OpenTranslate { .. } => "OpenTranslate".into(),
                    AppEvent::OpenGemini { .. } => "OpenGemini".into(),
                    AppEvent::SpawnNotebook { .. } => "SpawnNotebook".into(),
                    AppEvent::OpenBrowser { .. } => "OpenBrowser".into(),
                    AppEvent::WindowAction { id, action } => format!("WindowAction({},{})", id, action),
                    AppEvent::LaunchAgy => "LaunchAgy".into(),
                    AppEvent::OpenAccountLogin { .. } => "OpenAccountLogin".into(),
                    AppEvent::ShowMain => "ShowMain".into(),
                    _ => "Other".into(),
                };
                if let Ok(mut g) = cap_cb.lock() {
                    g.push(tag);
                }
            }),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        *ctrl.server_port.write().await = port;
        let app = Router::new()
            .route("/api/status", get(handle_status))
            .route("/api/accounts/logout", post(handle_account_logout))
            .route("/api/network/probe-egress", post(handle_probe_egress))
            .route("/api/logs", get(handle_logs_get))
            .route("/api/agent/windows", get(handle_agent_windows))
            .route("/api/agent/ui/control", post(handle_agent_ui_control))
            .route("/api/agent/assist", post(handle_agent_assist))
            .route("/api/agent/execute", post(handle_agent_execute))
            .route("/api/engineering/schema", get(handle_engineering_schema))
            .route("/api/engineering/invoke", post(handle_engineering_invoke))
            .route("/api/cu/windows", get(handle_cu_windows))
            .route("/api/agent/quota", post(handle_agent_quota))
            .route("/api/update/status", get(handle_update_status))
            .route("/api/announcement/dismiss", post(handle_dismiss_announcement))
            .route("/api/support/feedback-preview", get(handle_feedback_preview))
            .route("/api/support/send-feedback", post(handle_send_feedback))
            .route("/api/support/compose-email", post(handle_support_compose_email))
            .route("/api/settings/update", post(handle_settings))
            .route("/api/app/show", post(handle_show_main))
            .route("/api/app/quit", post(handle_quit))
            .route("/api/app/confirm-quit", post(handle_confirm_quit))
            .with_state(ctrl.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder().no_proxy().build()?;

        // 1. Auth guard check
        let r401 = client.get(format!("http://127.0.0.1:{}/api/status", port)).send().await?;
        if r401.status().as_u16() != 401 {
            bail!("Expected 401, got {}", r401.status());
        }

        // 2. Main status check
        let r200 = client
            .get(format!("http://127.0.0.1:{}/api/status", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?;
        let body: serde_json::Value = r200.json().await?;
        if body["ok"].as_bool() != Some(true) {
            bail!("Daily status failed: {}", body);
        }

        // 3. Offline checks for Logs, Windows, Quota, Engineering Schema, CU Windows & UI Control
        let logs: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/logs", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if logs["ok"].as_bool() != Some(true) {
            bail!("Logs endpoint failed");
        }

        let wins: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/agent/windows", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if wins["ok"].as_bool() != Some(true) {
            bail!("Windows endpoint failed");
        }

        let quota: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/agent/quota", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"limit_reached": true, "reset_hint": "2h"}))
            .send()
            .await?
            .json()
            .await?;
        if quota["data"]["limit_reached"].as_bool() != Some(true) {
            bail!("Quota endpoint failed");
        }

        let schema: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/engineering/schema", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        let ops_arr = schema["data"]["ops"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Engineering schema missing ops"))?;
        if ops_arr.len() < 42 {
            bail!("Expected >=42 focused ops, got {}", ops_arr.len());
        }
        for op in ops_arr {
            let name = op["op"].as_str().unwrap_or("");
            if name.starts_with("tool.") || name.starts_with("explorer.") || name.starts_with("outputs.") {
                bail!("Removed op still present in engineering schema: {}", name);
            }
        }

        let cu_wins: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/cu/windows", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if cu_wins["ok"].as_bool() != Some(true) {
            bail!("CU windows endpoint failed");
        }

        let ui_ctrl: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/agent/ui/control", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"navigate": "network"}))
            .send()
            .await?
            .json()
            .await?;
        if ui_ctrl["ok"].as_bool() != Some(true) {
            bail!("UI control endpoint failed");
        }

        // 4. End-to-end Floating Helper internal control verification (focused AGY & proxy commands)
        for cmd_text in [
            "帮我把字放大并切到浅色主题",
            "帮我把字体调小",
            "帮我打开翻译窗翻译 Hello",
            "帮我打开设置",
            "帮我打开线路",
            "帮我打开监视窗",
            "帮我打开YouTube",
            "帮我体检一下",
            "帮我问问 Gemini 今天天气",
        ] {
            let resp: serde_json::Value = client
                .post(format!("http://127.0.0.1:{}/api/agent/assist", port))
                .header("X-Easy2AGY-Token", &ctrl.token)
                .json(&serde_json::json!({"text": cmd_text}))
                .send()
                .await?
                .json()
                .await?;
            if resp["ok"].as_bool() != Some(true)
                || resp["data"]["executed_actions"]
                    .as_array()
                    .map(|a| a.is_empty())
                    .unwrap_or(true)
            {
                bail!("Floating helper assist failed for '{}': {}", cmd_text, resp);
            }
        }

        let show_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/app/show", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if show_res["ok"].as_bool() != Some(true) {
            bail!("App show wakeup endpoint failed: {}", show_res);
        }

        let fb_prev: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/support/feedback-preview", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if fb_prev["ok"].as_bool() != Some(true)
            || fb_prev["data"]["to"].as_str() != Some(SUPPORT_EMAIL)
            || fb_prev["data"]["log_text"].as_str().map(|s| s.is_empty()).unwrap_or(true)
        {
            bail!("Feedback preview endpoint failed: {}", fb_prev);
        }

        let exec_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/agent/execute", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({
                "actions": [
                    {"type": "ui_control", "scale": "normal", "theme": "dark"},
                    {"type": "dismiss_quota"}
                ]
            }))
            .send()
            .await?
            .json()
            .await?;
        if exec_res["ok"].as_bool() != Some(true) {
            bail!("Agent execute endpoint failed: {}", exec_res);
        }

        // 5. Verify v3.0.0-beta.20 endpoints: one-time changelog dismiss, support email composer, exit_save_mode
        let dis_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/announcement/dismiss", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"kind": "changelog", "version": APP_VERSION}))
            .send()
            .await?
            .json()
            .await?;
        if dis_res["data"]["seen_changelog_version"].as_str() != Some(APP_VERSION) {
            bail!("Changelog dismiss did not persist seen_changelog_version: {}", dis_res);
        }

        let mail_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/support/compose-email", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"reason": "membership_expired", "detail": "Google One AI Pro 会员已到期"}))
            .send()
            .await?
            .json()
            .await?;
        let gmail_url = mail_res["data"]["gmail_url"].as_str().unwrap_or("");
        if mail_res["ok"].as_bool() != Some(true)
            || !gmail_url.contains("mail.google.com/mail/")
            || !gmail_url.contains("quiverken1%40gmail.com")
        {
            bail!("Support email compose endpoint failed: {}", mail_res);
        }

        let set_exit_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/settings/update", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"exit_save_mode": "always_save"}))
            .send()
            .await?
            .json()
            .await?;
        if set_exit_res["data"]["exit_save_mode"].as_str() != Some("always_save") {
            bail!("exit_save_mode setting failed: {}", set_exit_res);
        }

        let logout_res: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/accounts/logout", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if logout_res["ok"].as_bool() != Some(true)
            || logout_res["data"]["active_account_signed_in"].as_bool() != Some(false)
        {
            bail!("Account logout endpoint failed: {}", logout_res);
        }

        let emitted_count = captured_events.lock().map(|g| g.len()).unwrap_or(0);
        if emitted_count < 8 {
            bail!("Expected >=8 emitted AppEvents from floating helper controls, got {}", emitted_count);
        }

        println!(
            "APP_SMOKE_OK version={} port={} agy_installed={} logs={} windows={} ops={} helper_events={}",
            body["data"]["app_version"],
            port,
            body["data"]["antigravity"]["installed"],
            logs["data"].as_array().map(|a| a.len()).unwrap_or(0),
            wins["data"].as_array().map(|a| a.len()).unwrap_or(0),
            ops_arr.len(),
            emitted_count,
        );
        Ok(())
    });
    let _ = std::fs::remove_dir_all(&smoke_dir_cleanup);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_agy_followup_intent_cases() {
        assert_eq!(extract_agy_followup_intent("打开 agy"), Some((true, None)));
        assert_eq!(extract_agy_followup_intent("打开antigravity"), Some((true, None)));
        assert_eq!(
            extract_agy_followup_intent("帮我打开 agy 写一份周报"),
            Some((true, Some("写一份周报".to_string())))
        );
        assert_eq!(
            extract_agy_followup_intent("让 Antigravity 帮我分析桌面的报告"),
            Some((true, Some("帮我分析桌面的报告".to_string())))
        );
        assert_eq!(extract_agy_followup_intent("帮我切换日本节点"), None);
    }

    #[test]
    fn notebook_renumbering_fills_gaps_after_deletion() {
        let entries = vec![
            (2u64, None, String::new()),
            (5u64, None, String::new()),
            (3u64, Some("物理复习".to_string()), String::new()),
            (7u64, None, "ken".to_string()),
        ];
        let renumbered = compute_renumbered_notebook_titles(&entries);
        assert_eq!(
            renumbered,
            vec![
                (2u64, "NotebookLM #1".to_string()),
                (5u64, "NotebookLM #2".to_string()),
                (7u64, "NotebookLM #3 [ken]".to_string()),
            ]
        );
    }

    #[test]
    fn support_email_builder_targets_quiverken1_with_account() {
        let (gmail, mailto, subject) = build_support_gmail_url(
            Some("family.user@gmail.com"),
            "membership_expired",
            Some("AI Pro 权益已到期"),
        );
        assert!(gmail.starts_with("https://mail.google.com/mail/?view=cm&fs=1&to=quiverken1%40gmail.com"));
        assert!(gmail.contains("authuser=family.user%40gmail.com"));
        assert!(mailto.starts_with("mailto:quiverken1@gmail.com?"));
        assert!(subject.contains("family.user@gmail.com"));
    }

    #[test]
    fn local_webview_permission_uri_matcher_handles_with_and_without_slash() {
        assert!(is_local_app_permission_uri("http://127.0.0.1:17951", 17951));
        assert!(is_local_app_permission_uri("http://127.0.0.1:17951/", 17951));
        assert!(is_local_app_permission_uri("http://127.0.0.1:17951/?token=abc", 17951));
        assert!(is_local_app_permission_uri("http://localhost:17951", 17951));
        assert!(!is_local_app_permission_uri("http://127.0.0.1:17952/", 17951));
        assert!(!is_local_app_permission_uri("https://127.0.0.1:17951/", 17951));
        assert!(!is_local_app_permission_uri("https://evil.example.com/", 17951));
        assert!(!is_local_app_permission_uri("http://127.0.0.1:17951.evil.com/", 17951));
    }

    #[test]
    fn embedded_feedback_payload_includes_user_text_error_and_logs() {
        let (url, subject, body) = build_embedded_feedback_payload(
            Some("family@gmail.com"),
            "error",
            Some("启动失败"),
            Some("点了打开没有反应"),
            "02:10 [ERR][AGY] launch timeout",
        );
        assert!(url.contains("to=quiverken1%40gmail.com"));
        assert!(url.contains("authuser=family%40gmail.com"));
        assert!(subject.contains("报错问题反馈"));
        assert!(body.contains("点了打开没有反应"));
        assert!(body.contains("启动失败"));
        assert!(body.contains("02:10 [ERR][AGY] launch timeout"));
    }

    #[test]
    fn proxy_target_distinguishes_builtin_port_and_tun() {
        assert_eq!(ProxyTarget::Builtin(17890).port(), Some(17890));
        assert!(ProxyTarget::Builtin(17890).is_builtin());
        assert_eq!(ProxyTarget::ExternalPort(7897).port(), Some(7897));
        assert!(!ProxyTarget::ExternalPort(7897).is_builtin());
        assert_eq!(ProxyTarget::ExternalTun.port(), None);
        assert!(!ProxyTarget::ExternalTun.is_builtin());
    }

    #[test]
    fn gemini_prompt_injection_avoids_duplicate_insert_text_event() {
        let js = build_gemini_prompt_injection_js("教我gdb", false, true);
        assert!(js.contains("window.top !== window.self"));
        assert!(js.contains("document.execCommand('insertText', false, txt)"));
        // Must NEVER dispatch a synthetic InputEvent with inputType:'insertText' after execCommand
        assert!(!js.contains("inputType: 'insertText'"));
    }

    #[test]
    fn clean_display_tab_title_strips_notebooklm_suffix_and_keeps_generic_default() {
        assert_eq!(clean_display_tab_title("NotebookLM", "notebooklm"), None);
        assert_eq!(
            clean_display_tab_title("量子力学笔记 - NotebookLM", "notebooklm").as_deref(),
            Some("量子力学笔记")
        );
        assert_eq!(
            clean_display_tab_title("rust tokio - Google 搜索", "browser").as_deref(),
            Some("rust tokio - Google 搜索")
        );
    }

    #[test]
    fn egress_geo_parsers_and_country_mapping_work() {
        let trace = "fl=21f123\nh=www.cloudflare.com\nip=1.2.3.4\nloc=JP\ntls=TLSv1.3\n";
        assert_eq!(parse_cloudflare_trace_country(trace).as_deref(), Some("JP"));
        assert_eq!(parse_country_is_json(r#"{"ip":"1.2.3.4","country":"us"}"#).as_deref(), Some("US"));
        assert_eq!(parse_cloudflare_trace_country("loc=INVALID"), None);
        assert_eq!(map_iso_country_to_cn("JP"), "日本");
        assert_eq!(map_iso_country_to_cn("us"), "美国");
        assert_eq!(map_iso_country_to_cn("SG"), "新加坡");
        assert_eq!(map_iso_country_to_cn("TW"), "台湾");
        assert_eq!(map_iso_country_to_cn("GB"), "英国");
    }
}
