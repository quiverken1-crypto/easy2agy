#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{bail, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use chrono::Utc;
use easy2agy::antigravity::{
    compare_semver, detect_agy_quota_from_logs, detect_local_antigravity,
    download_and_install_antigravity, ensure_family_workspace, fetch_latest_official_release,
    launch_antigravity, write_local_bridge_manifest, AgyQuotaStatus, AntigravityLocalInfo,
    AntigravityReleaseInfo,
};
use easy2agy::auth::{
    check_auth_status, ensure_agy_cli, find_agy_cli, launch_cli_browser_login, query_internal_agy,
    AuthStatusInfo, RemoteAuthManager, RemoteLoginState,
};
use easy2agy::config::{
    account_webview_subdir, has_webview_session_cookies, normalize_github_repo, redact_url,
    AccountProfile, InstallPointer, LocalState, PresetConfig, RemoteConfigUpdate, RoutingMode,
};
use easy2agy::diagnostics::{quick_probe_google, run_full_diagnostics, DiagnosticReport};
use easy2agy::logger::{LogEntry, StructuredLogger};
use easy2agy::mihomo::{
    fetch_and_save_subscription, test_subscription_url, MihomoManager, MihomoRuntimeStatus,
    ProgressState, SubscriptionFetchResult,
};
use easy2agy::tools::{
    describe_picked_files, execute_organize_folder, list_directory_contents,
    preview_organize_folder, scan_workspace_catalog, stage_files_for_workspace, CatalogLocation,
    DirectoryListing, OrganizePreview, OrganizeResult, PickedFileInfo, StagedFilesResult,
};
use easy2agy::uninstall::{
    execute_safe_uninstall, inspect_uninstall_plan, UninstallOutcome, UninstallPlan,
};
use easy2agy::updater::{
    check_github_release, cleanup_old_update_artifacts, download_and_stage_update,
    spawn_restarted_app, AppUpdateInfo,
};
use easy2agy::win_sys::{
    copy_text_to_clipboard, detect_running_processes, enable_system_proxy, install_panic_hook,
    is_login_autostart_enabled, open_folder_in_explorer, open_url_in_browser, pick_files_dialog,
    pick_folder_with_title, recover_stale_proxy_if_needed, restore_system_proxy,
    reveal_path_in_explorer, set_login_autostart, show_info_messagebox, webview_data_dir_in,
    SingleInstanceGuard,
};
use easy2agy::{attach_parent_console_if_cli, bundle, APP_ICON_RGBA, APP_VERSION};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Icon as WindowIcon, Theme, Window, WindowBuilder, WindowId};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, RwLock};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconData, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use wry::{DragDropEvent, WebContext, WebView, WebViewBuilder};

const APP_HTML: &str = include_str!("../../ui/app.html");
const UNINSTALL_HTML: &str = include_str!("../../ui/uninstall.html");

/// IMPORTANT: `webview` MUST be declared before `window` so Rust drops WebView2 before destroying HWND!
struct ManagedNativeWin {
    webview: WebView,
    window: Window,
    id: String,
    kind: String, // "gemini" | "notebooklm" | "translate" | "account_login"
    account_id: String,
    account_label: String,
    title: String,
    files: Vec<String>,
    always_on_top: bool,
    visible: bool,
    created_at: String,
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
        files: Vec<String>,
        account_id: Option<String>,
        account_label: Option<String>,
    },
    OpenTranslate {
        account_id: String,
        account_label: String,
    },
    OpenAccountLogin {
        account_id: String,
        account_label: String,
    },
    GoogleAccountDetected {
        account_id: String,
        email: String,
        display_name: Option<String>,
    },
    WindowAction {
        id: String,
        action: String, // "focus" | "close" | "pin" | "toggle"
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
    SwitchFast,
    UpdateSub,
    Quit,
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
    progress: Arc<RwLock<ProgressState>>,
    latest_agy: Arc<RwLock<Option<AntigravityReleaseInfo>>>,
    app_update: Arc<RwLock<AppUpdateInfo>>,
    quota_status: Arc<RwLock<AgyQuotaStatus>>,
    remote_auth: Arc<RemoteAuthManager>,
    logger: StructuredLogger,
    windows_snapshot: Arc<RwLock<Vec<ManagedWindowInfo>>>,
    event_cb: Arc<dyn Fn(AppEvent) + Send + Sync>,
}

impl DailyController {
    fn initialize(current_exe: PathBuf, event_cb: Arc<dyn Fn(AppEvent) + Send + Sync>) -> Self {
        let exe_dir = current_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let install_dir = if exe_dir.join("data").join("state.json").exists() {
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
        local_state.auto_start_on_login = is_login_autostart_enabled();

        recover_stale_proxy_if_needed(&install_dir.join("data").join("proxy_backup.json"));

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

        let ws = ensure_family_workspace(&install_dir, &preset.family_workspace_name);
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
            progress: Arc::new(RwLock::new(ProgressState::default())),
            latest_agy: Arc::new(RwLock::new(None)),
            app_update: Arc::new(RwLock::new(init_update)),
            quota_status: Arc::new(RwLock::new(detect_agy_quota_from_logs())),
            remote_auth: Arc::new(RemoteAuthManager::new()),
            logger,
            windows_snapshot: Arc::new(RwLock::new(Vec::new())),
            event_cb,
        }
    }

    fn emit(&self, ev: AppEvent) {
        (self.event_cb)(ev);
    }

    fn proxy_backup_path(&self) -> PathBuf {
        self.install_dir.join("data").join("proxy_backup.json")
    }

    async fn cleanup_before_exit(&self) {
        self.remote_auth.cancel().await;
        let _ = restore_system_proxy(&self.proxy_backup_path());
        let mut m = self.mihomo.lock().await;
        m.stop();
        self.logger.info("CORE", "已安全关闭加速并恢复系统正常网络");
    }

    async fn boot_services(&self) {
        // 1. Trigger a fast background GitHub update check right at startup (direct or via proxy once ready)
        let upd_ctrl = self.clone();
        tokio::spawn(async move {
            let auto_check = upd_ctrl.local_state.read().await.auto_check_update_on_start;
            if auto_check {
                let _ = upd_ctrl.check_app_update_now().await;
            }
        });

        let _ = self.apply_remote_config_if_configured(None).await;
        let preset = self.preset.read().await.clone();
        let state = self.local_state.read().await.clone();

        let needs_refresh = {
            let m = self.mihomo.lock().await;
            let missing = !m.provider_path().exists();
            let stale = state
                .last_sub_update
                .map(|t| (Utc::now() - t).num_hours() >= preset.auto_update_hours.max(1) as i64)
                .unwrap_or(true);
            missing || stale
        };

        if needs_refresh && !state.effective_subscription_url(&preset).is_empty() {
            match self.refresh_subscription(false).await {
                Ok(r) => self.logger.ok(
                    "PROXY",
                    format!("订阅已同步：{} 个合规节点 / 共 {} 个", r.non_hk_estimate, r.node_count_estimate),
                ),
                Err(e) => self.logger.warn("PROXY", format!("启动拉取订阅失败：{}", e)),
            }
        }

        match self.ensure_proxy_running().await {
            Ok(port) => self.logger.ok("PROXY", format!("本地加速引擎已托管（端口 {}）", port)),
            Err(e) => self.logger.warn("PROXY", format!("等待订阅配置或引擎启动：{}", e)),
        }

        let proxy_port = {
            let mut m = self.mihomo.lock().await;
            if m.is_running() { Some(m.mixed_port) } else { None }
        };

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

        let proxy_port = {
            let mut m = self.mihomo.lock().await;
            if m.is_running() { Some(m.mixed_port) } else { None }
        };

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

        let (provider_path, proxy_port, was_running) = {
            let mut m = self.mihomo.lock().await;
            let running = m.is_running();
            (
                m.provider_path(),
                if running { Some(m.mixed_port) } else { None },
                running,
            )
        };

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
            let m = self.mihomo.lock().await;
            let _ = m.reload(&preset, routing).await;
        }
        Ok(res)
    }

    async fn ensure_proxy_running(&self) -> Result<u16> {
        let preset = self.preset.read().await.clone();
        let routing = self.local_state.read().await.routing_mode;
        let port = {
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
                    m2.mixed_port
                } else {
                    m.start(&preset, routing).await?;
                    m.mixed_port
                }
            } else {
                m.mixed_port
            }
        };
        enable_system_proxy(port, &self.proxy_backup_path())?;
        Ok(port)
    }

    fn build_account_views(&self, state: &LocalState) -> Vec<AccountView> {
        state
            .accounts
            .iter()
            .enumerate()
            .map(|(idx, acc)| {
                let has_cookies = has_webview_session_cookies(&self.install_dir, &acc.id);
                let signed_in = acc.email.is_some() || has_cookies;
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
        let local_agy =
            detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&self.install_dir));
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

        DailyStatus {
            app_version: APP_VERSION.to_string(),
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
            auto_start_on_login: is_login_autostart_enabled(),
            floating_helper_enabled: state.floating_helper_enabled,
            auto_check_update_on_start: state.auto_check_update_on_start,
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
            auth_status: check_auth_status(&self.install_dir),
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
    auto_start_on_login: bool,
    floating_helper_enabled: bool,
    auto_check_update_on_start: bool,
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
    match c.ensure_proxy_running().await {
        Ok(p) => {
            c.logger.ok("PROXY", format!("加速引擎已启动（端口 {}）", p));
            Ok(ok_json(c.snapshot().await, Some("网络加速已开启".into())))
        }
        Err(e) => {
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
    c.cleanup_before_exit().await;
    Ok(ok_json(c.snapshot().await, Some("已关闭加速并恢复正常网络".into())))
}

async fn handle_switch_fast(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    if let Err(e) = c.ensure_proxy_running().await {
        return Ok(err_json(e.to_string()));
    }
    let res = c.mihomo.lock().await.switch_to_next_fast_node().await;
    match res {
        Ok((n, ms)) => {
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
    if let Err(e) = c.ensure_proxy_running().await {
        return Ok(err_json(e.to_string()));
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
    let mut m = c.mihomo.lock().await;
    if m.is_running() {
        let _ = m.reload(&preset, req.mode).await;
    }
    drop(m);
    c.logger.info("PROXY", format!("分流模式切换为 {:?}", req.mode));
    Ok(ok_json(c.snapshot().await, Some("分流规则已切换".into())))
}

async fn handle_sub_update(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let proxy_port = {
        let mut m = c.mihomo.lock().await;
        if m.is_running() { Some(m.mixed_port) } else { None }
    };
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
    let proxy_port = {
        let mut m = c.mihomo.lock().await;
        if m.is_running() { Some(m.mixed_port) } else { None }
    };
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

async fn handle_agy_launch(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let port = match c.ensure_proxy_running().await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let state = c.local_state.read().await.clone();
    let preset = c.preset.read().await.clone();
    let mut local_agy =
        detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    if !local_agy.installed {
        match download_and_install_antigravity(
            &c.install_dir,
            &c.current_exe,
            port,
            c.progress.clone(),
        )
        .await
        {
            Ok(info) => {
                local_agy = info;
                if let Some(ref p) = local_agy.exe_path {
                    if let Some(parent) = Path::new(p).parent() {
                        let mut st = c.local_state.write().await;
                        st.agy_install_dir = Some(parent.to_path_buf());
                        let _ = st.save();
                    }
                }
            }
            Err(e) => return Ok(err_json(e.to_string())),
        }
    }
    let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
    let Some(exe) = local_agy.exe_path else {
        return Ok(err_json("未找到 Antigravity 客户端，请在设置里点击一键体检修复"));
    };
    match launch_antigravity(Path::new(&exe), port, Some(&ws)) {
        Ok(_) => {
            c.logger.ok("AGY", format!("已启动 Antigravity 桌面端（工作区 {}）", ws.display()));
            Ok(ok_json(c.snapshot().await, Some("已打开 Antigravity（进入家庭工作区）".into())))
        }
        Err(e) => Ok(err_json(e.to_string())),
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
        return Ok(ok_json(c.snapshot().await, Some("已拉起浏览器登录页面".into())));
    }
    let state = c.local_state.read().await.clone();
    let preset = c.preset.read().await.clone();
    let local_agy =
        detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    if let Some(exe) = local_agy.exe_path {
        let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
        let _ = launch_antigravity(Path::new(&exe), port, Some(&ws));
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
    let agy_exe = match ensure_agy_cli(&c.install_dir, port, c.progress.clone()).await {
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
    let (acc_id, acc_label) = {
        let mut st = c.local_state.write().await;
        st.sanitize_accounts(Some(&c.install_dir));
        let cur = st.active_account();
        let cur_signed = cur.email.is_some() || has_webview_session_cookies(&c.install_dir, &cur.id);
        if !cur_signed {
            // Current slot isn't logged in yet — just sign in directly to it!
            (cur.id.clone(), cur.display_label(false))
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
            let _ = st.save();
            (new_id, "登录其他账号".to_string())
        }
    };
    c.logger.info("ACCOUNT", format!("打开 Google 登录窗口（slot={}）", acc_id));
    c.emit(AppEvent::OpenAccountLogin {
        account_id: acc_id,
        account_label: acc_label,
    });
    Ok(ok_json(
        c.snapshot().await,
        Some("已打开 Google 登录窗口，登录后自动识别账号并在全部窗体共用".into()),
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
    let (acc_id, acc_label) = {
        let st = c.local_state.read().await;
        let acc = if let Some(id) = target_id {
            st.accounts
                .iter()
                .find(|a| a.id == id)
                .cloned()
                .unwrap_or_else(|| st.active_account())
        } else {
            st.active_account()
        };
        let signed = acc.email.is_some() || has_webview_session_cookies(&c.install_dir, &acc.id);
        (acc.id.clone(), acc.display_label(signed))
    };
    c.logger.info("ACCOUNT", format!("打开 Google 登录窗口（{}）", acc_label));
    c.emit(AppEvent::OpenAccountLogin {
        account_id: acc_id,
        account_label: acc_label,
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
    let port = match c.ensure_proxy_running().await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let agy_exe = match ensure_agy_cli(&c.install_dir, port, c.progress.clone()).await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let auth = check_auth_status(&c.install_dir);
    if !auth.signed_in {
        let _ = launch_cli_browser_login(&agy_exe, port);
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
    c.emit(AppEvent::WindowAction {
        id: req.id,
        action: req.action,
    });
    Ok(ok_json(true, None))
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
            "前端调控 navigate={:?} theme={:?} scale={:?}",
            req.navigate, req.theme, req.scale
        ),
    );
    c.emit(AppEvent::UiControl {
        navigate: req.navigate,
        theme: req.theme,
        scale: req.scale,
        spotlight_id: req.spotlight_id,
        open_tool: None,
        show_main: req.show_main,
    });
    Ok(ok_json(true, Some("前端界面指令已执行".into())))
}

#[derive(Deserialize)]
struct QuotaReq {
    limit_reached: bool,
    message: Option<String>,
    reset_hint: Option<String>,
}

async fn handle_agent_quota(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<QuotaReq>,
) -> Result<Json<ApiResp<AgyQuotaStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let next = AgyQuotaStatus {
        limit_reached: req.limit_reached,
        message: req.message.or_else(|| {
            if req.limit_reached {
                Some("Antigravity 当前周期额度已达上限".into())
            } else {
                None
            }
        }),
        reset_hint: req.reset_hint.or_else(|| {
            if req.limit_reached {
                Some("稍后自动恢复 · 期间可先使用 Gemini 侧窗".into())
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
    *c.quota_status.write().await = next.clone();
    if req.limit_reached {
        c.logger.warn("QUOTA", "Antigravity 当前周期额度已达上限，已提醒切换 Gemini 侧窗");
    } else {
        c.logger.ok("QUOTA", "Antigravity 额度提示已清除");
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

// ==================== FLOATING HELPER & NATURAL-LANGUAGE DISPATCHER ====================

#[derive(Deserialize)]
struct AssistReq {
    text: String,
}

#[derive(Serialize)]
struct AssistRes {
    reply: String,
    trace: String,
    #[serde(default)]
    need_agy_setup: bool,
    #[serde(default)]
    open_agy_desktop: bool,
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
    let low = raw.to_ascii_lowercase();
    c.logger.agy("BRIDGE", format!("随身助手收到指令：「{}」", raw));

    // 1. UI Font Size / Theme / View navigation (Instant local execution)
    if raw.contains("大字") || raw.contains("字小") || raw.contains("字太小") || raw.contains("放大") {
        c.emit(AppEvent::UiControl {
            navigate: None,
            theme: None,
            scale: Some("large".into()),
            spotlight_id: Some("btnScale".into()),
            open_tool: None,
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已为您切换到「关怀大字」模式，界面字体已放大。".into(),
                trace: "AGY -> ui/control { scale:\"large\" }".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }
    if raw.contains("浅色") || raw.contains("白色") || raw.contains("亮色") {
        c.emit(AppEvent::UiControl {
            navigate: None,
            theme: Some("light".into()),
            scale: None,
            spotlight_id: None,
            open_tool: None,
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已为您切换为浅色主题。".into(),
                trace: "AGY -> ui/control { theme:\"light\" }".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }
    if raw.contains("深色") || raw.contains("暗色") || raw.contains("黑色") {
        c.emit(AppEvent::UiControl {
            navigate: None,
            theme: Some("dark".into()),
            scale: None,
            spotlight_id: None,
            open_tool: None,
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已为您切换为 Antigravity 深色主题。".into(),
                trace: "AGY -> ui/control { theme:\"dark\" }".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }
    if raw.contains("监视") || raw.contains("多开") || raw.contains("打开了哪些") {
        c.emit(AppEvent::UiControl {
            navigate: Some("monitor".into()),
            theme: None,
            scale: None,
            spotlight_id: Some("nav-monitor".into()),
            open_tool: None,
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已带您切到「监视窗」，所有已打开的窗口都在小方块里一目了然。".into(),
                trace: "AGY -> ui/control { navigate:\"monitor\" }".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }
    if raw.contains("文档管理") || raw.contains("会话管理") || raw.contains("找文件") || raw.contains("项目文件夹") || raw.contains("会话文件夹") {
        c.emit(AppEvent::UiControl {
            navigate: Some("tools".into()),
            theme: None,
            scale: None,
            spotlight_id: None,
            open_tool: Some("doc_manager".into()),
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已为您打开「会话与文档管理」，可查看所有工作区、项目与会话资料位置，双击即可在资源管理器中打开。".into(),
                trace: "AGY -> ui/control { open_tool:\"doc_manager\" }".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }

    // 2. Account Switching / Login
    if raw.contains("切换账号") || raw.contains("换号") || raw.contains("换个号") || raw.contains("登录账号") {
        let mut switched_to: Option<String> = None;
        let mut open_login_slot: Option<(String, String)> = None;
        {
            let mut st = c.local_state.write().await;
            st.sanitize_accounts(Some(&c.install_dir));
            if st.accounts.len() >= 2 && !raw.contains("登录新") {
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
                if !cur_signed {
                    open_login_slot = Some((cur.id.clone(), cur.display_label(false)));
                } else {
                    let new_id = format!("acct_{}", rand::random::<u32>() % 100000);
                    st.accounts.push(AccountProfile {
                        id: new_id.clone(),
                        email: None,
                        display_name: None,
                        label: String::new(),
                        note: None,
                    });
                    st.active_account_id = new_id.clone();
                    let _ = st.save();
                    open_login_slot = Some((new_id, "登录其他账号".into()));
                }
            }
        }
        if let Some(label) = switched_to {
            c.logger.ok("ACCOUNT", format!("随身助手已切换账号 -> {}", label));
            return Ok(ok_json(
                AssistRes {
                    reply: format!("已为您切换到 {}，接下来打开的 Gemini / NotebookLM / 翻译都将自动共用此账号登录。", label),
                    trace: format!("AGY -> accounts/select {{ account:\"{}\" }}", label),
                    need_agy_setup: false,
                    open_agy_desktop: false,
                },
                None,
            ));
        }
        if let Some((aid, alabel)) = open_login_slot {
            let _ = c.ensure_proxy_running().await;
            c.emit(AppEvent::OpenAccountLogin {
                account_id: aid,
                account_label: alabel,
            });
            return Ok(ok_json(
                AssistRes {
                    reply: "已为您打开 Google 登录窗口，登录完成后会自动识别账号并在所有窗体共用。".into(),
                    trace: "AGY -> accounts/open-login".into(),
                    need_agy_setup: false,
                    open_agy_desktop: false,
                },
                None,
            ));
        }
    }

    // 3. Proxy Heal / Switch Fast Node
    if raw.contains("换线") || raw.contains("网慢") || raw.contains("连不上") || raw.contains("卡顿") || raw.contains("修复网络") {
        let _ = c.ensure_proxy_running().await;
        match c.mihomo.lock().await.switch_to_next_fast_node().await {
            Ok((node, ms)) => {
                c.logger.ok("PROXY", format!("随身助手自动切换节点 -> {} ({}ms)", node, ms));
                return Ok(ok_json(
                    AssistRes {
                        reply: format!("已为您自动切换到更快的合规线路：{}（{} ms）。", node, ms),
                        trace: "AGY -> proxy/heal -> ok".into(),
                        need_agy_setup: false,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
            Err(e) => {
                return Ok(ok_json(
                    AssistRes {
                        reply: format!("切线时遇到提示：{}。建议打开左下角设置刷新订阅。", e),
                        trace: "AGY -> proxy/heal -> warn".into(),
                        need_agy_setup: false,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
        }
    }

    // 4. NotebookLM + File Import
    if raw.contains("笔记本") || low.contains("notebook") || raw.contains("导文件") || raw.contains("复习资料") {
        let _ = c.ensure_proxy_running().await;
        let (acc_id, acc_win_label) = {
            let st = c.local_state.read().await;
            let acc = st.active_account();
            (acc.id.clone(), c.format_account_for_window(&st, &acc))
        };
        let want_pick = raw.contains("导") || raw.contains("文件") || raw.contains("资料");
        let mut staged_names = Vec::new();
        if want_pick {
            let picked = tokio::task::spawn_blocking(|| pick_files_dialog("选择要导入 NotebookLM 的文件"))
                .await
                .unwrap_or_default();
            if !picked.is_empty() {
                let ws_name = c.preset.read().await.family_workspace_name.clone();
                let ws = ensure_family_workspace(&c.install_dir, &ws_name);
                if let Ok(st) = stage_files_for_workspace(&ws, &picked, Some(raw)) {
                    staged_names = st.files;
                    open_folder_in_explorer(Path::new(&st.staged_dir));
                }
            }
        }
        c.emit(AppEvent::SpawnNotebook {
            title: Some("学习笔记本".into()),
            files: staged_names.clone(),
            account_id: Some(acc_id),
            account_label: Some(acc_win_label),
        });
        let reply = if staged_names.is_empty() {
            "已为您单开一个新的 NotebookLM 窗体，直接拖入资料即可检索问答或生成中文音频。".to_string()
        } else {
            format!(
                "已单开 NotebookLM 窗体，并整理好 {} 份资料（{}），把弹出的文件夹内容拖进去即可开始学习。",
                staged_names.len(),
                staged_names.iter().take(2).cloned().collect::<Vec<_>>().join("、")
            )
        };
        return Ok(ok_json(
            AssistRes {
                reply,
                trace: format!("AGY -> notebooklm/open {{ files:{} }}", staged_names.len()),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }

    // 5. Desktop Organizer (Always open preview first so family sees what will move!)
    if raw.contains("整理桌面") || raw.contains("整理下载") {
        let tool = if raw.contains("下载") { "organize_downloads" } else { "organize_desktop" };
        c.emit(AppEvent::UiControl {
            navigate: Some("tools".into()),
            theme: None,
            scale: None,
            spotlight_id: None,
            open_tool: Some(tool.into()),
            show_main: true,
        });
        return Ok(ok_json(
            AssistRes {
                reply: "已为您打开整理预览窗口，您可以先确认待归类的文件清单，再点「确认整理」。".into(),
                trace: format!("AGY -> ui/control {{ open_tool:\"{}\" }}", tool),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }

    // 6. GitHub Update Check
    if raw.contains("更新") || raw.contains("新版本") || raw.contains("升级") {
        match c.check_app_update_now().await {
            Ok(info) if info.update_available => {
                c.emit(AppEvent::UiControl {
                    navigate: Some("home".into()),
                    theme: None,
                    scale: None,
                    spotlight_id: None,
                    open_tool: None,
                    show_main: true,
                });
                return Ok(ok_json(
                    AssistRes {
                        reply: format!(
                            "检测到 GitHub 新版本 {}，已在主界面弹出「立即更新」按钮，点击即可自动升级并查看实时进度。",
                            info.latest_tag.as_deref().unwrap_or("")
                        ),
                        trace: "AGY -> update/check -> update_available".into(),
                        need_agy_setup: false,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
            Ok(_) => {
                return Ok(ok_json(
                    AssistRes {
                        reply: format!("当前 v{} 已经是最新版本，无需更新。", APP_VERSION),
                        trace: "AGY -> update/check -> up_to_date".into(),
                        need_agy_setup: false,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
            Err(e) => {
                return Ok(ok_json(
                    AssistRes {
                        reply: format!("检查更新时遇到提示：{}", e),
                        trace: "AGY -> update/check -> err".into(),
                        need_agy_setup: false,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
        }
    }

    // 7. Launch Antigravity Desktop explicitly
    if low.contains("打开agy") || low.contains("打开 antigravity") || raw.contains("启动主程序") {
        c.emit(AppEvent::LaunchAgy);
        return Ok(ok_json(
            AssistRes {
                reply: "正在为您打开 Antigravity 桌面端，已自动进入家庭工作区。".into(),
                trace: "AGY -> agy/launch".into(),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }

    // 8. ONLY route to Gemini Side-Wing when the user EXPLICITLY asks for Gemini or creating a Gemini task!
    let explicit_gemini = low.contains("gemini")
        || raw.contains("杰米尼")
        || raw.contains("侧窗")
        || (raw.contains("建") && raw.contains("任务"))
        || (raw.contains("提醒") && raw.contains("任务"));
    if explicit_gemini {
        let _ = c.ensure_proxy_running().await;
        let (acc_id, acc_win_label) = {
            let st = c.local_state.read().await;
            let acc = st.active_account();
            (acc.id.clone(), c.format_account_for_window(&st, &acc))
        };
        let is_task = raw.contains("任务") || raw.contains("提醒") || raw.contains("定时");
        c.emit(AppEvent::OpenGemini {
            prompt: Some(raw.to_string()),
            create_task: is_task,
            toggle: false,
            always_on_top: None,
            account_id: Some(acc_id),
            account_label: Some(acc_win_label),
        });
        let reply = if is_task {
            "已按您的要求展开右侧 Gemini 外展侧窗并填好定时任务，直接在侧窗中发送即可。".to_string()
        } else {
            "已按您的要求展开右侧 Gemini 外展侧窗并填好您的问题。".to_string()
        };
        return Ok(ok_json(
            AssistRes {
                reply,
                trace: format!("AGY -> gemini/open {{ create_task:{} }}", is_task),
                need_agy_setup: false,
                open_agy_desktop: false,
            },
            None,
        ));
    }

    // 9. DEFAULT ROUTE: Connect directly to internal Antigravity (`agy -p`)! NEVER hijack to Gemini!
    let proxy_port = {
        let mut m = c.mihomo.lock().await;
        if m.is_running() { Some(m.mixed_port) } else { None }
    };
    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let ws = ensure_family_workspace(&c.install_dir, &ws_name);
    let bridge_port = *c.server_port.read().await;

    if let Some(agy_cli) = find_agy_cli(&c.install_dir) {
        c.logger.agy("AGY", format!("调用内部 agy -p 处理自然语言需求：「{}」", raw));
        match query_internal_agy(&agy_cli, &ws, proxy_port, bridge_port, &c.token, raw).await {
            Ok(res) => {
                if res.quota_limited {
                    *c.quota_status.write().await = AgyQuotaStatus {
                        limit_reached: true,
                        message: Some("Antigravity 当前周期额度已达上限".into()),
                        reset_hint: Some("稍后自动恢复 · 如需临时提问可明确说「帮我问问 Gemini」".into()),
                        detected_at: Some(chrono::Local::now().format("%H:%M").to_string()),
                    };
                    c.logger.warn("QUOTA", "内部 agy 对话返回额度上限提示");
                }
                return Ok(ok_json(
                    AssistRes {
                        reply: res.answer,
                        trace: "内部 AGY (agy -p) 已直接回复".into(),
                        need_agy_setup: res.auth_required,
                        open_agy_desktop: false,
                    },
                    None,
                ));
            }
            Err(e) => {
                c.logger.warn("AGY", format!("内部 agy 调用异常：{}", e));
                return Ok(ok_json(
                    AssistRes {
                        reply: format!("内部 AGY 响应遇到小状况：{}。您可以直接点击下方「打开 Antigravity 桌面端」继续。", e),
                        trace: "内部 AGY -> fallback".into(),
                        need_agy_setup: false,
                        open_agy_desktop: true,
                    },
                    None,
                ));
            }
        }
    }

    // Internal `agy` CLI not downloaded yet — hand off cleanly to workspace + offer 1-click CLI setup (never wrongly open Gemini!)
    let _ = copy_text_to_clipboard(raw);
    let brief_path = ws.join("待处理文件").join("随身助手最新需求.txt");
    let _ = std::fs::write(&brief_path, raw);
    c.logger.info("AGY", "本机尚未安装内部 agy 命令行引擎，已暂存需求并提示一键开启直连");
    Ok(ok_json(
        AssistRes {
            reply: "本机还没有下载内部 AGY 随身引擎（只需一键准备一次，之后即可直接在随身助手内与内部 Antigravity 对话并控制全部功能）。\n\n同时我已把您的这句话复制到剪贴板并存入家庭工作区，您也可以直接点下方「打开 Antigravity 桌面端」粘贴使用；如果确实想问 Gemini，只需说「帮我问问 Gemini ...」。".into(),
            trace: "内部 AGY 引擎待一键准备（已保留原意，未误发至 Gemini）".into(),
            need_agy_setup: true,
            open_agy_desktop: true,
        },
        None,
    ))
}

// ==================== TOOLS, UPLOAD DROPZONE & DOCUMENT MANAGER ====================

#[derive(Deserialize, Default)]
struct OrganizePreviewReq {
    source: Option<String>,
}

async fn handle_organize_preview(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<OrganizePreviewReq>>,
) -> Result<Json<ApiResp<OrganizePreview>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let kind = body
        .and_then(|b| b.0.source)
        .unwrap_or_else(|| "desktop".to_string());
    match tokio::task::spawn_blocking(move || preview_organize_folder(&kind)).await {
        Ok(Ok(prev)) => Ok(ok_json(prev, None)),
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize, Default)]
struct OrganizeExecReq {
    source: Option<String>,
    categories: Option<Vec<String>>,
}

async fn handle_organize_exec(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<OrganizeExecReq>>,
) -> Result<Json<ApiResp<OrganizeResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let kind = req.source.unwrap_or_else(|| "desktop".to_string());
    let cats = req.categories;
    match tokio::task::spawn_blocking(move || execute_organize_folder(&kind, cats.as_deref())).await {
        Ok(Ok(res)) => {
            c.logger.ok("TOOL", &res.summary);
            Ok(ok_json(res.clone(), Some(res.summary)))
        }
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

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
            c.logger.ok("TOOL", &msg);
            Ok(ok_json(
                serde_json::json!({ "files": files, "staged_dir": staged_dir }),
                Some(msg),
            ))
        }
        "doc_summary" | "format_convert" | "workspace_upload" => {
            if path_bufs.is_empty() {
                return Ok(err_json("请先拖入或选择至少 1 份文件"));
            }
            let default_instr = match req.tool.as_str() {
                "doc_summary" => "请用通俗易懂的简体中文帮我提炼这些文档的核心要点与行动清单。",
                "format_convert" => "请帮我把这些文件按需求转换格式或压缩整理好（本地无广告处理）。",
                _ => "请帮我查看并协助处理这些放入工作区的文件。",
            };
            let final_instr = req
                .instruction
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_instr);
            match stage_files_for_workspace(&ws, &path_bufs, Some(final_instr)) {
                Ok(staged) => {
                    c.logger.ok("TOOL", &staged.summary);
                    c.emit(AppEvent::LaunchAgy);
                    Ok(ok_json(
                        serde_json::to_value(&staged).unwrap_or_default(),
                        Some(format!("{}，正在打开 Antigravity 处理", staged.summary)),
                    ))
                }
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        _ => Ok(err_json("不支持的上传工具类型")),
    }
}

async fn handle_explorer_catalog(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<CatalogLocation>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let install_dir = c.install_dir.clone();
    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let items = tokio::task::spawn_blocking(move || scan_workspace_catalog(&install_dir, &ws_name))
        .await
        .unwrap_or_default();
    Ok(ok_json(items, None))
}

#[derive(Deserialize)]
struct ExplorerListReq {
    path: String,
    #[serde(default)]
    show_hidden: bool,
}

async fn handle_explorer_list(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ExplorerListReq>,
) -> Result<Json<ApiResp<DirectoryListing>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let target = PathBuf::from(req.path.trim());
    if target.as_os_str().is_empty() {
        return Ok(err_json("目录路径不能为空"));
    }
    let show_hidden = req.show_hidden;
    let listing = tokio::task::spawn_blocking(move || list_directory_contents(&target, show_hidden))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(ok_json(listing, None))
}

#[derive(Deserialize)]
struct ExplorerRevealReq {
    path: String,
}

async fn handle_explorer_reveal(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ExplorerRevealReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let p = PathBuf::from(req.path.trim());
    if p.as_os_str().is_empty() || !p.exists() {
        return Ok(err_json("目标路径不存在或已被移动"));
    }
    reveal_path_in_explorer(&p);
    Ok(ok_json(true, Some("已在系统资源管理器中打开".into())))
}

#[derive(Deserialize)]
struct ToolRunReq {
    tool: String,
}

async fn handle_tool_run(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ToolRunReq>,
) -> Result<Json<ApiResp<serde_json::Value>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match req.tool.as_str() {
        "organize_desktop" | "organize_downloads" => {
            let kind = if req.tool == "organize_downloads" { "downloads" } else { "desktop" };
            match tokio::task::spawn_blocking(move || execute_organize_folder(kind, None)).await {
                Ok(Ok(res)) => {
                    c.logger.ok("TOOL", &res.summary);
                    if res.moved_count > 0 {
                        open_folder_in_explorer(Path::new(&res.target_dir));
                    }
                    Ok(ok_json(serde_json::to_value(&res).unwrap_or_default(), Some(res.summary)))
                }
                Ok(Err(e)) => Ok(err_json(e.to_string())),
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        "doc_summary" | "format_convert" => {
            let title = if req.tool == "doc_summary" {
                "选择需要总结要点的文档（PDF / Word / TXT）"
            } else {
                "选择需要转换格式的图片或文档"
            };
            let picked = tokio::task::spawn_blocking(move || pick_files_dialog(title))
                .await
                .unwrap_or_default();
            if picked.is_empty() {
                return Ok(err_json("已取消选择文件"));
            }
            let ws_name = c.preset.read().await.family_workspace_name.clone();
            let ws = ensure_family_workspace(&c.install_dir, &ws_name);
            let instr = if req.tool == "doc_summary" {
                "请用通俗易懂的简体中文帮我提炼这些文档的核心要点与行动清单。"
            } else {
                "请帮我把这些文件按需求转换格式或压缩整理好（无广告本地处理）。"
            };
            match stage_files_for_workspace(&ws, &picked, Some(instr)) {
                Ok(staged) => {
                    c.logger.ok("TOOL", &staged.summary);
                    c.emit(AppEvent::LaunchAgy);
                    Ok(ok_json(
                        serde_json::to_value(&staged).unwrap_or_default(),
                        Some(format!("{}，正在打开 Antigravity 处理", staged.summary)),
                    ))
                }
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        "study_notebook" => {
            let _ = c.ensure_proxy_running().await;
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            let picked = tokio::task::spawn_blocking(|| pick_files_dialog("选择要导入学习笔记本的文件（可多选，也可直接取消空白打开）"))
                .await
                .unwrap_or_default();
            let mut files = Vec::new();
            if !picked.is_empty() {
                let ws_name = c.preset.read().await.family_workspace_name.clone();
                let ws = ensure_family_workspace(&c.install_dir, &ws_name);
                if let Ok(staged) = stage_files_for_workspace(&ws, &picked, Some("学习笔记本资料")) {
                    files = staged.files;
                    open_folder_in_explorer(Path::new(&staged.staged_dir));
                }
            }
            c.emit(AppEvent::SpawnNotebook {
                title: Some("学习笔记本".into()),
                files: files.clone(),
                account_id: Some(acc_id),
                account_label: Some(acc_win_label),
            });
            c.logger.ok("TOOL", format!("打开学习笔记本（准备 {} 份文件）", files.len()));
            Ok(ok_json(
                serde_json::json!({ "files": files }),
                Some("已新开独立 NotebookLM 学习窗体".into()),
            ))
        }
        "translate" => {
            let _ = c.ensure_proxy_running().await;
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            c.emit(AppEvent::OpenTranslate {
                account_id: acc_id,
                account_label: acc_win_label,
            });
            c.logger.info("TOOL", "已打开独立谷歌翻译窗口");
            Ok(ok_json(serde_json::json!({ "opened": true }), Some("已打开谷歌翻译".into())))
        }
        "youtube" => {
            let _ = c.ensure_proxy_running().await;
            open_url_in_browser("https://www.youtube.com");
            c.logger.info("TOOL", "已通过规则代理打开 YouTube");
            Ok(ok_json(serde_json::json!({ "opened": true }), Some("已打开 YouTube".into())))
        }
        _ => Ok(err_json("未知的小工具标识")),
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
    let ws_name = c.preset.read().await.family_workspace_name.clone();
    let ws = ensure_family_workspace(&c.install_dir, &ws_name);
    match stage_files_for_workspace(&ws, &picked, Some("请帮我查看并处理这些文件")) {
        Ok(res) => {
            c.logger.ok("AGY", &res.summary);
            c.emit(AppEvent::LaunchAgy);
            Ok(ok_json(res, Some("文件已转入家庭工作区，正在打开 Antigravity".into())))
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
            if let Err(e) = c.ensure_proxy_running().await {
                return Ok(err_json(e.to_string()));
            }
        }
        "update_sub" => {
            if let Err(e) = c.refresh_subscription(true).await {
                return Ok(err_json(e.to_string()));
            }
            let _ = c.ensure_proxy_running().await;
        }
        "switch_node" => {
            if let Err(e) = c.ensure_proxy_running().await {
                return Ok(err_json(e.to_string()));
            }
            if let Err(e) = c.mihomo.lock().await.switch_to_next_fast_node().await {
                return Ok(err_json(e.to_string()));
            }
        }
        "sync_sys_proxy" => {
            if let Ok(port) = c.ensure_proxy_running().await {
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
        }
        "open_folder" => open_folder_in_explorer(&c.install_dir),
        "fix_all" => {
            let _ = c.apply_remote_config_if_configured(None).await;
            let _ = c.refresh_subscription(true).await;
            if let Ok(port) = c.ensure_proxy_running().await {
                let _ = enable_system_proxy(port, &c.proxy_backup_path());
                let _ = c.mihomo.lock().await.switch_to_next_fast_node().await;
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
    auto_start_on_login: Option<bool>,
    floating_helper_enabled: Option<bool>,
    auto_check_update_on_start: Option<bool>,
}

async fn handle_settings(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SettingsReq>,
) -> Result<Json<ApiResp<DailyStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    {
        let mut st = c.local_state.write().await;
        if let Some(v) = req.minimize_to_tray {
            st.minimize_to_tray = v;
        }
        if let Some(v) = req.auto_heal_proxy {
            st.auto_heal_proxy = v;
            c.logger.info("PROXY", if v { "已开启断流自动切线自愈" } else { "已暂停断流自动自愈" });
        }
        if let Some(v) = req.auto_start_on_login {
            if let Err(e) = set_login_autostart(v, &c.current_exe) {
                return Ok(err_json(format!("设置开机自启失败：{}", e)));
            }
            st.auto_start_on_login = v;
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
        let _ = st.save();
    }
    Ok(ok_json(c.snapshot().await, None))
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

async fn handle_quit(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let ctrl = c.clone();
    tokio::spawn(async move {
        ctrl.cleanup_before_exit().await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        ctrl.emit(AppEvent::Quit);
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
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let window = WindowBuilder::new()
        .with_title(&format!("卸载 {}", preset.app_title))
        .with_inner_size(LogicalSize::new(560.0, 560.0))
        .with_min_inner_size(LogicalSize::new(480.0, 480.0))
        .with_theme(Some(Theme::Dark))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .unwrap();

    let mut web_context = WebContext::new(Some(webview_data_dir_in(Some(&install_dir), "uninstall")));
    let wv = WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color((19, 20, 22, 255))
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

fn sync_windows_snapshot(
    rt: &tokio::runtime::Runtime,
    ctrl: &DailyController,
    children: &HashMap<WindowId, ManagedNativeWin>,
) {
    let mut items: Vec<ManagedWindowInfo> = children
        .values()
        .map(|w| ManagedWindowInfo {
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
        })
        .collect();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    rt.block_on(async {
        *ctrl.windows_snapshot.write().await = items;
    });
}

fn position_gemini_outside_right(main_win: &Window, gemini_win: &Window) {
    let Ok(pos) = main_win.outer_position() else { return; };
    let size = main_win.outer_size();
    let sf = main_win.scale_factor().max(1.0);
    let gap = (10.0 * sf).round() as i32;
    let wing_w = (420.0 * sf).round() as i32;

    let mut target_x = pos.x + size.width as i32 + gap;
    let mut target_y = pos.y;

    if let Some(mon) = main_win.current_monitor() {
        let mpos = mon.position();
        let msize = mon.size();
        let max_x = mpos.x + msize.width as i32 - wing_w - gap;
        if target_x > max_x {
            // If near right screen edge, dock outside left edge if room, otherwise clamp at right edge
            let left_x = pos.x - wing_w - gap;
            if left_x >= mpos.x + gap {
                target_x = left_x;
            } else {
                target_x = max_x.max(mpos.x + gap);
            }
        }
        target_y = target_y.max(mpos.y + gap);
    }

    gemini_win.set_outer_position(PhysicalPosition::new(target_x, target_y));
    let logical_h = (size.height as f64 / sf).clamp(520.0, 920.0);
    gemini_win.set_inner_size(LogicalSize::new(420.0, logical_h));
}

fn build_gemini_prompt_injection_js(prompt: &str, create_task: bool) -> String {
    let full = if create_task {
        format!("请帮我创建一个定时任务或提醒：{}", prompt)
    } else {
        prompt.to_string()
    };
    let encoded = serde_json::to_string(&full).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function(){{
  const txt = {encoded};
  let tries = 0;
  const iv = setInterval(() => {{
    tries++;
    const el = document.querySelector('rich-textarea [contenteditable="true"], div.ql-editor[contenteditable="true"], textarea');
    if (el) {{
      clearInterval(iv);
      el.focus();
      if (el.tagName === 'TEXTAREA') {{
        el.value = txt;
      }} else {{
        el.textContent = txt;
      }}
      el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    }} else if (tries > 24) {{
      clearInterval(iv);
    }}
  }}, 350);
}})();"#,
        encoded = encoded
    )
}

const GOOGLE_ACCOUNT_DETECT_JS: &str = r#"(function(){
  if (window.__e2aAcctObserver) return;
  window.__e2aAcctObserver = true;
  let lastSent = '';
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

  function detect() {
    const host = (location.hostname || '').toLowerCase();
    if (!host.endsWith('google.com')) return;
    let found = null;

    // 1. Google One-Bar account button present on Gemini, NotebookLM, Translate, MyAccount, etc.
    const selectors = [
      'a[href*="SignOutOptions"]',
      'a[aria-label*="Google"][aria-label*="@"]',
      'button[aria-label*="Google"][aria-label*="@"]',
      'a[title*="Google"][title*="@"]'
    ];
    for (const sel of selectors) {
      const el = document.querySelector(sel);
      if (el) {
        const raw = el.getAttribute('aria-label') || el.getAttribute('title') || '';
        found = parseAria(raw);
        if (found) break;
      }
    }

    // 2. Signed-in Google Account homepage (myaccount.google.com)
    if (!found && host === 'myaccount.google.com') {
      const el = document.querySelector('[data-email]');
      if (el) {
        const em = (el.getAttribute('data-email') || '').trim();
        if (EMAIL_RE.test(em)) found = { email: em, name: null };
      }
      if (!found) {
        const candidates = document.querySelectorAll('header [aria-label*="@"], [role="banner"] [aria-label*="@"]');
        for (const c of candidates) {
          found = parseAria(c.getAttribute('aria-label') || '');
          if (found) break;
        }
      }
    }

    if (found && found.email && found.email !== lastSent && window.ipc && window.ipc.postMessage) {
      lastSent = found.email;
      try {
        window.ipc.postMessage(JSON.stringify({
          type: 'google_account',
          email: found.email,
          name: found.name
        }));
      } catch (e) {}
    }
  }

  let ticks = 0;
  const iv = setInterval(() => {
    detect();
    ticks++;
    if (ticks > 25) clearInterval(iv);
  }, 1500);
  window.addEventListener('load', () => setTimeout(detect, 600));
  window.addEventListener('focus', detect);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) detect(); });
})();"#;

fn get_or_create_account_context<'a>(
    contexts: &'a mut HashMap<String, WebContext>,
    install_dir: &Path,
    account_id: &str,
) -> &'a mut WebContext {
    let subdir = account_webview_subdir(account_id);
    if !contexts.contains_key(&subdir) {
        let dir = webview_data_dir_in(Some(install_dir), &subdir);
        contexts.insert(subdir.clone(), WebContext::new(Some(dir)));
    }
    contexts.get_mut(&subdir).unwrap()
}

fn spawn_google_child_window(
    target: &EventLoopWindowTarget<AppEvent>,
    event_proxy: EventLoopProxy<AppEvent>,
    google_ctx: &mut WebContext,
    id: String,
    kind: &str,
    account_id: &str,
    account_label: &str,
    title: &str,
    url: &str,
    size: (f64, f64),
    cascade_index: usize,
    files: Vec<String>,
) -> Option<ManagedNativeWin> {
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let offset = (cascade_index % 6) as f64;
    let window = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(LogicalSize::new(size.0, size.1))
        .with_min_inner_size(LogicalSize::new(360.0, 460.0))
        .with_position(LogicalPosition::new(110.0 + offset * 32.0, 80.0 + offset * 28.0))
        .with_theme(Some(Theme::Dark))
        .with_window_icon(win_icon)
        .build(target)
        .ok()?;

    let ipc_acct_id = account_id.to_string();
    let webview = WebViewBuilder::with_web_context(google_ctx)
        .with_background_color((18, 19, 22, 255))
        .with_initialization_script(GOOGLE_ACCOUNT_DETECT_JS)
        .with_ipc_handler(move |req| {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(req.body()) {
                if v.get("type").and_then(|t| t.as_str()) == Some("google_account") {
                    if let Some(email) = v.get("email").and_then(|e| e.as_str()) {
                        let email = email.trim().to_string();
                        if !email.is_empty() && email.contains('@') {
                            let name = v
                                .get("name")
                                .and_then(|n| n.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            let _ = event_proxy.send_event(AppEvent::GoogleAccountDetected {
                                account_id: ipc_acct_id.clone(),
                                email,
                                display_name: name,
                            });
                        }
                    }
                }
            }
        })
        .with_url(url)
        .with_new_window_req_handler(|u| {
            // Allow Google OAuth popups; open external target links cleanly in default browser
            if u.contains("accounts.google.com") || u.contains("google.com") {
                true
            } else {
                open_url_in_browser(&u);
                false
            }
        })
        .build(&window)
        .ok()?;

    Some(ManagedNativeWin {
        webview,
        window,
        id,
        kind: kind.to_string(),
        account_id: account_id.to_string(),
        account_label: account_label.to_string(),
        title: title.to_string(),
        files,
        always_on_top: false,
        visible: true,
        created_at: chrono::Local::now().format("%H:%M").to_string(),
    })
}

fn main() {
    install_panic_hook("Antigravity AI 助手");
    let args: Vec<String> = std::env::args().collect();
    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Easy2AGY.exe"));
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
                    show_info_messagebox(
                        "Antigravity AI 助手已在运行",
                        "助手正在后台为您保持网络加速，请点屏幕右下角任务栏托盘图标打开主界面。",
                    );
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
    if is_post_update {
        ctrl.logger.ok("UPDATE", format!("已成功升级并启动 v{}", APP_VERSION));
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

    let url = format!("http://127.0.0.1:{}/?token={}", port, ctrl.token);
    let initial_title = rt.block_on(async { ctrl.preset.read().await.app_title.clone() });

    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let window = WindowBuilder::new()
        .with_title(&initial_title)
        .with_inner_size(LogicalSize::new(900.0, 650.0))
        .with_min_inner_size(LogicalSize::new(740.0, 540.0))
        .with_visible(!is_autostart)
        .with_theme(Some(Theme::Dark))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .unwrap();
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

    let drop_proxy = proxy.clone();
    let webview_res = WebViewBuilder::with_web_context(&mut app_web_context)
        .with_background_color((18, 19, 22, 255))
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
        Ok(wv) => Some(wv),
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
    let item_nlm = MenuItem::new("新开 NotebookLM 窗体", true, None);
    let item_switch = MenuItem::new("切换更快合规线路", true, None);
    let item_update = MenuItem::new("刷新订阅", true, None);
    let item_quit = MenuItem::new("退出并恢复正常网络", true, None);
    let _ = tray_menu.append_items(&[
        &item_show,
        &item_launch,
        &item_gemini,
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
        } else if ev.id == id_nlm {
            let _ = p_menu.send_event(AppEvent::SpawnNotebook {
                title: None,
                files: Vec::new(),
                account_id: None,
                account_label: None,
            });
        } else if ev.id == id_switch {
            let _ = p_menu.send_event(AppEvent::SwitchFast);
        } else if ev.id == id_update {
            let _ = p_menu.send_event(AppEvent::UpdateSub);
        } else if ev.id == id_quit {
            let _ = p_menu.send_event(AppEvent::Quit);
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
    let mut gemini_wins: HashMap<String, WindowId> = HashMap::new();
    let mut nlm_counter: usize = 0;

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
                            let min_tray = rt.block_on(async {
                                ctrl_loop.local_state.read().await.minimize_to_tray
                            });
                            if min_tray && webview_opt.is_some() {
                                window.set_visible(false);
                            } else {
                                children.clear();
                                rt.block_on(ctrl_loop.cleanup_before_exit());
                                *cf = ControlFlow::Exit;
                            }
                        }
                        WindowEvent::Moved(_) => {
                            for gid in gemini_wins.values() {
                                if let Some(g) = children.get(gid) {
                                    if g.visible {
                                        position_gemini_outside_right(&window, &g.window);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                } else if let WindowEvent::CloseRequested = win_ev {
                    let is_gemini = gemini_wins.values().any(|&id| id == window_id);
                    if is_gemini {
                        if let Some(g) = children.get_mut(&window_id) {
                            g.window.set_visible(false);
                            g.visible = false;
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
                    } else if let Some(removed) = children.remove(&window_id) {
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
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
                    }
                }
            }

            Event::UserEvent(AppEvent::ShowMain) => {
                if webview_opt.is_some() {
                    window.set_visible(true);
                    window.set_minimized(false);
                    window.set_focus();
                } else {
                    open_url_in_browser(&url);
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

                // Hide any other account's visible Gemini wing when switching accounts cleanly
                for (other_acc, &other_wid) in &gemini_wins {
                    if other_acc != &acc_id {
                        if let Some(og) = children.get_mut(&other_wid) {
                            og.window.set_visible(false);
                            og.visible = false;
                        }
                    }
                }

                if let Some(&gid) = gemini_wins.get(&acc_id) {
                    if let Some(g) = children.get_mut(&gid) {
                        if toggle && g.visible && prompt.is_none() {
                            g.window.set_visible(false);
                            g.visible = false;
                        } else {
                            position_gemini_outside_right(&window, &g.window);
                            g.window.set_visible(true);
                            g.window.set_minimized(false);
                            if let Some(pin) = always_on_top {
                                g.always_on_top = pin;
                                g.window.set_always_on_top(pin);
                            }
                            g.window.set_focus();
                            g.visible = true;
                            if let Some(ref p) = prompt {
                                let _ = g
                                    .webview
                                    .evaluate_script(&build_gemini_prompt_injection_js(p, create_task));
                            }
                        }
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                if let Some(mut g) = spawn_google_child_window(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    win_id_str,
                    "gemini",
                    &acc_id,
                    &acc_label,
                    &win_title,
                    "https://gemini.google.com/app",
                    (420.0, 650.0),
                    0,
                    Vec::new(),
                ) {
                    position_gemini_outside_right(&window, &g.window);
                    if let Some(pin) = always_on_top {
                        g.always_on_top = pin;
                        g.window.set_always_on_top(pin);
                    }
                    if let Some(ref p) = prompt {
                        let _ = g
                            .webview
                            .evaluate_script(&build_gemini_prompt_injection_js(p, create_task));
                    }
                    let wid = g.window.id();
                    gemini_wins.insert(acc_id, wid);
                    children.insert(wid, g);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                } else {
                    open_url_in_browser("https://gemini.google.com/app");
                }
            }

            Event::UserEvent(AppEvent::SpawnNotebook {
                title,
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
                let id = format!("nlm-{}", nlm_counter);
                let base_label = match title.filter(|s| !s.trim().is_empty()) {
                    Some(t) => format!("NotebookLM · {}", t.trim()),
                    None => format!("NotebookLM #{}", nlm_counter),
                };
                let label = if acc_label.is_empty() {
                    base_label
                } else {
                    format!("{} [{}]", base_label, acc_label)
                };
                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                if let Some(win) = spawn_google_child_window(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    id,
                    "notebooklm",
                    &acc_id,
                    &acc_label,
                    &label,
                    "https://notebooklm.google.com/",
                    (960.0, 680.0),
                    nlm_counter,
                    files,
                ) {
                    let wid = win.window.id();
                    children.insert(wid, win);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                } else {
                    open_url_in_browser("https://notebooklm.google.com/");
                }
            }

            Event::UserEvent(AppEvent::OpenTranslate {
                account_id,
                account_label,
            }) => {
                let win_key = format!("translate-{}", account_id);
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
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                } else {
                    let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &account_id);
                    let tr_title = if account_label.is_empty() {
                        "谷歌翻译".to_string()
                    } else {
                        format!("谷歌翻译 · {}", account_label)
                    };
                    if let Some(win) = spawn_google_child_window(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        win_key,
                        "translate",
                        &account_id,
                        &account_label,
                        &tr_title,
                        "https://translate.google.com/",
                        (860.0, 620.0),
                        2,
                        Vec::new(),
                    ) {
                        let wid = win.window.id();
                        children.insert(wid, win);
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
                    } else {
                        open_url_in_browser("https://translate.google.com/");
                    }
                }
            }

            Event::UserEvent(AppEvent::OpenAccountLogin {
                account_id,
                account_label,
            }) => {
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
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                } else {
                    let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &account_id);
                    if let Some(win) = spawn_google_child_window(
                        target,
                        child_ipc_proxy.clone(),
                        ctx,
                        win_key,
                        "account_login",
                        &account_id,
                        &account_label,
                        "登录 Google 账号",
                        "https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Fmyaccount.google.com%2F",
                        (540.0, 680.0),
                        1,
                        Vec::new(),
                    ) {
                        let wid = win.window.id();
                        children.insert(wid, win);
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                    if let Some(acc) = st.accounts.iter_mut().find(|a| a.id == account_id) {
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
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                }
            }

            Event::UserEvent(AppEvent::WindowAction { id, action }) => {
                let found_wid = children
                    .iter()
                    .find(|(_, w)| w.id == id)
                    .map(|(k, _)| *k);
                if let Some(wid) = found_wid {
                    match action.as_str() {
                        "focus" => {
                            if let Some(w) = children.get_mut(&wid) {
                                if w.kind == "gemini" {
                                    position_gemini_outside_right(&window, &w.window);
                                }
                                w.window.set_visible(true);
                                w.window.set_minimized(false);
                                w.window.set_focus();
                                w.visible = true;
                            }
                        }
                        "pin" => {
                            if let Some(w) = children.get_mut(&wid) {
                                w.always_on_top = !w.always_on_top;
                                w.window.set_always_on_top(w.always_on_top);
                            }
                        }
                        "close" => {
                            let is_gem = gemini_wins.values().any(|&g| g == wid);
                            if is_gem {
                                if let Some(w) = children.get_mut(&wid) {
                                    w.window.set_visible(false);
                                    w.visible = false;
                                }
                            } else {
                                children.remove(&wid);
                            }
                        }
                        _ => {}
                    }
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                    if let Ok(port) = c.ensure_proxy_running().await {
                        let st = c.local_state.read().await.clone();
                        let preset = c.preset.read().await.clone();
                        let info = detect_local_antigravity(
                            st.agy_install_dir.as_deref(),
                            Some(&c.install_dir),
                        );
                        if let Some(exe) = info.exe_path {
                            let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
                            let _ = launch_antigravity(Path::new(&exe), port, Some(&ws));
                            c.logger.ok("AGY", "已唤起 Antigravity 桌面端");
                        }
                    }
                });
            }

            Event::UserEvent(AppEvent::SwitchFast) => {
                let c = ctrl_loop.clone();
                rt.spawn(async move {
                    if c.ensure_proxy_running().await.is_ok() {
                        if let Ok((n, ms)) = c.mihomo.lock().await.switch_to_next_fast_node().await {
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

            Event::UserEvent(AppEvent::Quit) => {
                children.clear();
                rt.block_on(ctrl_loop.cleanup_before_exit());
                *cf = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

async fn start_daily_server(c: Arc<DailyController>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/api/status", get(handle_status))
        .route("/api/progress", get(handle_progress))
        .route("/api/accounts/select", post(handle_account_select))
        .route("/api/accounts/add-login", post(handle_account_add_login))
        .route("/api/accounts/remove", post(handle_account_remove))
        .route("/api/accounts/open-login", post(handle_account_open_login))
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
        .route("/api/agy/launch", post(handle_agy_launch))
        .route("/api/agy/update", post(handle_agy_update))
        .route("/api/auth/browser-login", post(handle_browser_login))
        .route("/api/auth/remote-start", post(handle_remote_start))
        .route("/api/auth/remote-submit", post(handle_remote_submit))
        .route("/api/auth/remote-cancel", post(handle_remote_cancel))
        .route("/api/tools/run", post(handle_tool_run))
        .route("/api/tools/organize-preview", post(handle_organize_preview))
        .route("/api/tools/organize-exec", post(handle_organize_exec))
        .route("/api/tools/run-with-files", post(handle_tool_run_with_files))
        .route("/api/files/pick-only", post(handle_pick_files_only))
        .route("/api/files/pick-stage", post(handle_pick_and_stage_files))
        .route("/api/explorer/catalog", get(handle_explorer_catalog))
        .route("/api/explorer/list", post(handle_explorer_list))
        .route("/api/explorer/reveal", post(handle_explorer_reveal))
        .route("/api/diagnostics/run", post(handle_diag_run))
        .route("/api/diagnostics/fix", post(handle_diag_fix))
        .route("/api/logs", get(handle_logs_get))
        .route("/api/diag-bundle", get(handle_diag_bundle))
        .route("/api/clipboard/copy", post(handle_copy))
        .route("/api/settings/update", post(handle_settings))
        .route("/api/open-folder", post(handle_open_folder))
        .route("/api/open-url", post(handle_open_url))
        .route("/api/app/open-uninstall", post(handle_open_uninstall))
        .route("/api/app/quit", post(handle_quit))
        // Open AGY Local Control Bridge endpoints
        .route("/api/agent/gemini/open", post(handle_agent_gemini_open))
        .route("/api/agent/notebooklm/open", post(handle_agent_notebooklm_open))
        .route("/api/agent/ui/control", post(handle_agent_ui_control))
        .route("/api/agent/windows", get(handle_agent_windows))
        .route("/api/agent/windows/action", post(handle_agent_window_action))
        .route("/api/agent/proxy/heal", post(handle_switch_fast))
        .route("/api/agent/logs", get(handle_logs_get))
        .route("/api/agent/diag-bundle", get(handle_diag_bundle))
        .route("/api/agent/quota", post(handle_agent_quota))
        .route("/api/agent/assist", post(handle_agent_assist))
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
                let port = {
                    let mut m = bg.mihomo.lock().await;
                    if m.is_running() { Some(m.mixed_port) } else { None }
                };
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
            // Passive quota scan
            let detected = tokio::task::spawn_blocking(detect_agy_quota_from_logs)
                .await
                .unwrap_or_default();
            if detected.limit_reached {
                let mut cur = wd.quota_status.write().await;
                if !cur.limit_reached {
                    wd.logger.warn("QUOTA", "检测到 Antigravity 当前周期额度达上限，已提醒家人切换 Gemini 侧窗");
                }
                *cur = detected;
            }

            // Proxy connectivity auto-heal
            let heal_on = wd.local_state.read().await.auto_heal_proxy;
            if !heal_on {
                consecutive_fail = 0;
                continue;
            }
            let proxy_port = {
                let mut m = wd.mihomo.lock().await;
                if m.is_running() { Some(m.mixed_port) } else { None }
            };
            let Some(p) = proxy_port else {
                consecutive_fail = 0;
                continue;
            };
            if quick_probe_google(p).await.is_some() {
                consecutive_fail = 0;
            } else {
                consecutive_fail = consecutive_fail.saturating_add(1);
                if consecutive_fail >= 2 {
                    consecutive_fail = 0;
                    wd.logger.warn("PROXY", "连续探活超时，后台自动切换更快合规节点...");
                    if let Ok((node, ms)) = wd.mihomo.lock().await.switch_to_next_fast_node().await {
                        wd.logger.ok("PROXY", format!("后台自愈完成 -> {} ({}ms)", node, ms));
                    }
                }
            }
        }
    });

    Ok(port)
}

fn run_headless_smoke(exe: PathBuf) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        let ctrl = Arc::new(DailyController::initialize(exe, Arc::new(|_| {})));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        *ctrl.server_port.write().await = port;
        let app = Router::new()
            .route("/api/status", get(handle_status))
            .route("/api/logs", get(handle_logs_get))
            .route("/api/agent/windows", get(handle_agent_windows))
            .route("/api/agent/ui/control", post(handle_agent_ui_control))
            .route("/api/agent/quota", post(handle_agent_quota))
            .route("/api/update/status", get(handle_update_status))
            .route("/api/explorer/catalog", get(handle_explorer_catalog))
            .route("/api/tools/organize-preview", post(handle_organize_preview))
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

        // 3. v3 Logs, Windows, Quota & Update endpoints check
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

        let cat: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/explorer/catalog", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if cat["ok"].as_bool() != Some(true) {
            bail!("Explorer catalog endpoint failed");
        }

        let org_prev: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/tools/organize-preview", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"source": "desktop"}))
            .send()
            .await?
            .json()
            .await?;
        if org_prev["ok"].as_bool() != Some(true) {
            bail!("Organize preview endpoint failed");
        }

        println!(
            "APP_SMOKE_OK version={} port={} agy_installed={} logs={} windows={} catalog={}",
            body["data"]["app_version"],
            port,
            body["data"]["antigravity"]["installed"],
            logs["data"].as_array().map(|a| a.len()).unwrap_or(0),
            wins["data"].as_array().map(|a| a.len()).unwrap_or(0),
            cat["data"].as_array().map(|a| a.len()).unwrap_or(0),
        );
        Ok(())
    })
}
