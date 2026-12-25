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
    has_webview_session_cookies, normalize_github_repo, redact_url,
    unified_google_webview_subdir, AccountProfile, InstallPointer, LocalState, PresetConfig,
    RemoteConfigUpdate, RoutingMode,
};
use easy2agy::converter::{ensure_tool_dirs, ConverterJob, ConverterManager, ConverterStatus};
use easy2agy::desktop_org::{
    analyze_desktop, apply_desktop_plan, ensure_folder_icons, list_desktop_backups,
    prepare_custom_icon, restore_desktop_backup, DesktopApplyResult, DesktopBackupSummary,
    DesktopOrganizePlan, DesktopRestoreResult,
};
use easy2agy::diagnostics::{quick_probe_google, run_full_diagnostics, DiagnosticReport};
use easy2agy::logger::{LogEntry, StructuredLogger};
use easy2agy::mihomo::{
    fetch_and_save_subscription, test_subscription_url, MihomoManager, MihomoRuntimeStatus,
    ProgressState, SubscriptionFetchResult,
};
use easy2agy::outputs::{
    build_output_config_view, ensure_output_dirs, resolve_output_dir, OutputConfigView, OutputKind,
    SummaryJob, SummaryManager,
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
    spawn_restarted_app, strip_windows_verbatim_prefix, wait_for_pid_exit, AppUpdateInfo,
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
use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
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
    kind: String, // "gemini" | "notebooklm" | "translate" | "browser" | "account_login"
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
    OpenAccountLogin {
        account_id: String,
        account_label: String,
        add_session: bool,
    },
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
    converter: ConverterManager,
    summary_mgr: Arc<SummaryManager>,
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
            recover_stale_proxy_if_needed(&install_dir.join("data").join("proxy_backup.json"));
        }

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

        let _ = ensure_output_dirs(&install_dir);
        ensure_tool_dirs(&install_dir);
        if let Err(e) = ensure_folder_icons(&install_dir) {
            tracing::warn!("初始化内置文件夹图标失败: {}", e);
        }
        let converter = ConverterManager::new(install_dir.clone());
        let summary_mgr = Arc::new(SummaryManager::new(install_dir.clone()));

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
            progress: Arc::new(RwLock::new(ProgressState::default())),
            latest_agy: Arc::new(RwLock::new(None)),
            app_update: Arc::new(RwLock::new(init_update)),
            quota_status: Arc::new(RwLock::new(detect_agy_quota_from_logs())),
            remote_auth: Arc::new(RemoteAuthManager::new()),
            converter,
            summary_mgr,
            logger,
            windows_snapshot: Arc::new(RwLock::new(Vec::new())),
            event_cb,
        }
    }

    async fn active_proxy_port(&self) -> Option<u16> {
        let mut m = self.mihomo.lock().await;
        if m.is_running() {
            Some(m.mixed_port)
        } else {
            None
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

async fn launch_or_drive_antigravity(
    c: &Arc<DailyController>,
    prompt: Option<String>,
    files: Vec<PathBuf>,
    submit: bool,
) -> Result<String> {
    let proxy_port = c.ensure_proxy_running().await.ok();
    let state = c.local_state.read().await.clone();
    let preset = c.preset.read().await.clone();
    let local_agy = detect_local_antigravity(state.agy_install_dir.as_deref(), Some(&c.install_dir));
    let ws = ensure_family_workspace(&c.install_dir, &preset.family_workspace_name);
    let _ = register_family_workspace_project_with_options(
        &ws,
        &preset.family_workspace_name,
        true,
    );
    let exe_opt = local_agy.exe_path.map(PathBuf::from);
    let ws_name = preset.family_workspace_name.clone();
    let cache_dir = c.install_dir.join("data").join("cu_cache");
    let res = tokio::task::spawn_blocking(move || {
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
    .await
    .map_err(|e| anyhow::anyhow!("唤起 Antigravity 任务异常：{}", e))??;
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
        let _ = launch_antigravity(Path::new(&exe), Some(port), Some(&ws));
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
    let (acc_id, acc_label, cur_signed) = {
        let mut st = c.local_state.write().await;
        st.sanitize_accounts(Some(&c.install_dir));
        let cur = st.active_account();
        let cur_signed = cur.email.is_some() || has_webview_session_cookies(&c.install_dir, &cur.id);
        if !cur_signed {
            // Current slot isn't logged in yet — just sign in directly to it!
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
    let port_opt = match c.ensure_proxy_running().await {
        Ok(p) => Some(p),
        Err(_) => c.active_proxy_port().await,
    };
    let agy_exe = match ensure_agy_cli(&c.install_dir, port_opt, c.progress.clone()).await {
        Ok(p) => p,
        Err(e) => return Ok(err_json(e.to_string())),
    };
    let auth = check_auth_status(&c.install_dir);
    if !auth.signed_in {
        let port_for_login = port_opt.unwrap_or(17890);
        let _ = launch_cli_browser_login(&agy_exe, port_for_login);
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
        "desktop_restore" => "tool.desktop_restore",
        "run_diag" => "diag.run",
        "diag_fix" => "diag.fix",
        "check_update" => "update.check",
        "apply_update" => "update.apply",
        "open_folder" => "folder.open",
        "toggle_setting" => "settings.set",
        "dismiss_quota" => "quota.dismiss",
        "launch_agy" => "agy.open_project",
        "prepare_converter_tools" => "tool.converter_prepare",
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
        "tool.converter_status" => {
            let s = c.converter.status();
            ("tool.converter_status".into(), Some("已读取格式转换组件状态。".into()), serde_json::to_value(&s).ok())
        }
        "tool.converter_prepare" => {
            let (tag, note) = execute_legacy_action(c, "prepare_converter_tools", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "tool.converter_convert" => {
            let paths: Vec<PathBuf> = params
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let target_fmt = params.get("target_format").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let override_dir = params.get("output_dir").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(PathBuf::from);
            let st = c.local_state.read().await.clone();
            let out_dir = resolve_output_dir(&c.install_dir, &st, OutputKind::Converted, override_dir.as_deref());
            let proxy_port = c.active_proxy_port().await;
            match c.converter.enqueue_convert(paths, target_fmt.clone(), out_dir, None, proxy_port, c.progress.clone()) {
                Ok(job) => (
                    format!("tool.converter_convert({})", target_fmt),
                    Some(format!("已启动格式转换任务（目标 .{}）。", target_fmt)),
                    serde_json::to_value(&job).ok(),
                ),
                Err(e) => ("tool.converter_convert(err)".into(), Some(e.to_string()), None),
            }
        }
        "tool.converter_job" => {
            let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
            match c.converter.get_job(id) {
                Some(job) => ("tool.converter_job".into(), Some(job.stage.clone()), serde_json::to_value(&job).ok()),
                None => ("tool.converter_job(missing)".into(), Some("未找到该转换任务。".into()), None),
            }
        }
        "tool.summary_run" => {
            let paths: Vec<PathBuf> = params
                .get("paths")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect())
                .unwrap_or_default();
            let instruction = params.get("instruction").and_then(|v| v.as_str()).map(str::to_string);
            let override_dir = params.get("output_dir").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(PathBuf::from);
            let st = c.local_state.read().await.clone();
            let proxy_port = c.active_proxy_port().await;
            match c.summary_mgr.enqueue_summary(st, paths, instruction, override_dir, proxy_port, c.progress.clone()) {
                Ok(job) => (
                    "tool.summary_run".into(),
                    Some("已启动文档总结任务。".into()),
                    serde_json::to_value(&job).ok(),
                ),
                Err(e) => ("tool.summary_run(err)".into(), Some(e.to_string()), None),
            }
        }
        "tool.summary_job" => {
            let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("");
            match c.summary_mgr.get_job(id) {
                Some(job) => ("tool.summary_job".into(), Some(job.stage.clone()), serde_json::to_value(&job).ok()),
                None => ("tool.summary_job(missing)".into(), Some("未找到该总结任务。".into()), None),
            }
        }
        "tool.desktop_analyze" => {
            let use_agy = params.get("use_agy").and_then(|v| v.as_bool()).unwrap_or(false);
            let install_dir = c.install_dir.clone();
            let proxy_port = c.active_proxy_port().await;
            match tokio::task::spawn_blocking(move || analyze_desktop(&install_dir, proxy_port, use_agy)).await {
                Ok(plan) => (
                    "tool.desktop_analyze".into(),
                    Some(plan.summary.clone()),
                    serde_json::to_value(&plan).ok(),
                ),
                Err(e) => ("tool.desktop_analyze(err)".into(), Some(format!("桌面分析异常：{}", e)), None),
            }
        }
        "tool.desktop_backups" => {
            let install_dir = c.install_dir.clone();
            let list = tokio::task::spawn_blocking(move || list_desktop_backups(&install_dir))
                .await
                .unwrap_or_default();
            (
                format!("tool.desktop_backups({})", list.len()),
                Some(format!("共有 {} 份桌面布局备份。", list.len())),
                serde_json::to_value(&list).ok(),
            )
        }
        "tool.desktop_restore" => {
            let (tag, note) = execute_legacy_action(c, "desktop_restore", params).await;
            (tag, note, Some(serde_json::json!({"ok": true})))
        }
        "tool.organize_preview" => {
            let src = params.get("source").and_then(|v| v.as_str()).unwrap_or("downloads").to_string();
            match tokio::task::spawn_blocking(move || preview_organize_folder(&src)).await {
                Ok(Ok(prev)) => (
                    "tool.organize_preview".into(),
                    Some(prev.summary.clone()),
                    serde_json::to_value(&prev).ok(),
                ),
                Ok(Err(e)) => ("tool.organize_preview(err)".into(), Some(e.to_string()), None),
                Err(e) => ("tool.organize_preview(err)".into(), Some(e.to_string()), None),
            }
        }
        "explorer.catalog" => {
            let ws_name = c.preset.read().await.family_workspace_name.clone();
            let install_dir = c.install_dir.clone();
            let cat = tokio::task::spawn_blocking(move || scan_workspace_catalog(&install_dir, &ws_name))
                .await
                .unwrap_or_default();
            (
                format!("explorer.catalog({})", cat.len()),
                Some(format!("已索引 {} 个项目、会话与产出目录。", cat.len())),
                serde_json::to_value(&cat).ok(),
            )
        }
        "explorer.list" => {
            let p = PathBuf::from(params.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            let show_hidden = params.get("show_hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            let listing = tokio::task::spawn_blocking(move || list_directory_contents(&p, show_hidden))
                .await
                .unwrap_or_else(|_| list_directory_contents(Path::new(""), false));
            ("explorer.list".into(), Some(format!("共 {} 个文件夹、{} 个文件。", listing.total_folders, listing.total_files)), serde_json::to_value(&listing).ok())
        }
        "explorer.reveal" => {
            let p = PathBuf::from(params.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            if !p.as_os_str().is_empty() && p.exists() {
                reveal_path_in_explorer(&p);
                ("explorer.reveal".into(), Some(format!("已在资源管理器中定位：{}", p.display())), Some(serde_json::json!({"ok": true})))
            } else {
                ("explorer.reveal(missing)".into(), Some("找不到要定位的路径。".into()), None)
            }
        }
        "outputs.config" => {
            let st = c.local_state.read().await.clone();
            let view = build_output_config_view(&c.install_dir, &st);
            ("outputs.config".into(), Some("已读取默认产出保存目录。".into()), serde_json::to_value(&view).ok())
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
            let _ = c.ensure_proxy_running().await;
            match c.mihomo.lock().await.switch_to_next_fast_node().await {
                Ok((node, ms)) => {
                    c.logger.ok("PROXY", format!("随身助手自动切换节点 -> {} ({}ms)", node, ms));
                    ("proxy_heal(ok)".into(), Some(format!("已为您切换到更快的合规线路：{}（{} ms）。", node, ms)))
                }
                Err(e) => ("proxy_heal(warn)".into(), Some(format!("切线遇到提示：{}。建议打开设置刷新订阅。", e))),
            }
        }
        "proxy_speedtest" => {
            let ctrl = c.clone();
            tokio::spawn(async move {
                if ctrl.ensure_proxy_running().await.is_ok() {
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
            let mut m = c.mihomo.lock().await;
            if m.is_running() {
                let _ = m.reload(&preset, mode).await;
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
        "desktop_restore" => {
            let install_dir = c.install_dir.clone();
            let bid = action.get("backup_id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            match tokio::task::spawn_blocking(move || restore_desktop_backup(&install_dir, bid.as_deref())).await {
                Ok(Ok(res)) => {
                    c.logger.ok("DESKTOP", &res.summary);
                    ("desktop_restore(ok)".into(), Some(res.summary))
                }
                Ok(Err(e)) => ("desktop_restore(err)".into(), Some(format!("还原桌面布置提示：{}", e))),
                Err(e) => ("desktop_restore(err)".into(), Some(format!("还原桌面任务异常：{}", e))),
            }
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
            let _ = c.apply_remote_config_if_configured(None).await;
            let _ = c.refresh_subscription(true).await;
            let mut detail = "已刷新订阅并检查本地配置".to_string();
            if let Ok(port) = c.ensure_proxy_running().await {
                let _ = enable_system_proxy(port, &c.proxy_backup_path());
                if let Ok((node, ms)) = c.mihomo.lock().await.switch_to_next_fast_node().await {
                    detail = format!("已完成全自动修复并切至高速节点 {}（{} ms）", node, ms);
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
            let target = action.get("target").and_then(|v| v.as_str()).unwrap_or("outputs");
            let state = c.local_state.read().await.clone();
            let dir = match target {
                "workspace" => {
                    let ws_name = c.preset.read().await.family_workspace_name.clone();
                    ensure_family_workspace(&c.install_dir, &ws_name)
                }
                "projects" => resolve_output_dir(&c.install_dir, &state, OutputKind::Projects, None),
                "summaries" => resolve_output_dir(&c.install_dir, &state, OutputKind::Summaries, None),
                "converted" => resolve_output_dir(&c.install_dir, &state, OutputKind::Converted, None),
                "outputs" => c.install_dir.join("outputs"),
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
            ("dismiss_quota".into(), Some("已清除额度提醒横幅。".into()))
        }
        "launch_agy" => {
            c.emit(AppEvent::LaunchAgy);
            ("launch_agy".into(), Some("正在为您打开 Antigravity 桌面端并进入家庭工作区。".into()))
        }
        "prepare_converter_tools" => {
            let proxy_port = c.active_proxy_port().await;
            let _ = c.converter.prepare_tools_bg(
                vec!["ffmpeg".into(), "pandoc".into()],
                proxy_port,
                c.progress.clone(),
            );
            ("prepare_converter_tools".into(), Some("已在后台为您准备格式转换组件，顶部会显示实时进度。".into()))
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
    } else if raw.contains("默认保存") || raw.contains("输出设置") || raw.contains("保存位置设置") {
        ui_tool = Some("outputs");
        notes.push("已打开默认产出位置设置".into());
    } else if raw.contains("格式转换") || raw.contains("转格式") || raw.contains("转成pdf") || raw.contains("转pdf") || raw.contains("转mp3") || raw.contains("转mp4") || raw.contains("音频转换") || raw.contains("视频转换") {
        ui_nav = Some("tools");
        ui_tool = Some("format_convert");
        notes.push("已打开格式转换面板，拖入或选择文件即可本地无广告转换".into());
    } else if raw.contains("文档总结") || raw.contains("总结文档") || raw.contains("总结文件") || raw.contains("提炼文档") {
        ui_nav = Some("tools");
        ui_tool = Some("doc_summary");
        notes.push("已打开文档总结上传窗，拖入文档即可由内部 AGY 静默提炼要点".into());
    } else if raw.contains("整理桌面") || raw.contains("清理桌面") {
        ui_nav = Some("tools");
        ui_tool = Some("organize_desktop");
        notes.push("已打开 AGY 智能桌面整理预览窗口".into());
    } else if raw.contains("整理下载") || raw.contains("清理下载") {
        ui_nav = Some("tools");
        ui_tool = Some("organize_downloads");
        notes.push("已打开下载文件夹整理预览窗口".into());
    } else if raw.contains("文档管理") || raw.contains("会话管理") || raw.contains("会话列表") || raw.contains("找文件") || raw.contains("项目文件夹") || raw.contains("会话文件夹") {
        ui_nav = Some("docs");
        ui_tool = Some("doc_manager");
        notes.push("已切换到「会话与文档」，双击任意目录或文件即可直达资源管理器".into());
    } else if raw.contains("监视窗") || raw.contains("监视") || raw.contains("打开了哪些窗") || raw.contains("多开管理") {
        ui_nav = Some("monitor");
        ui_spot = Some("nav-monitor");
        notes.push("已切换到「监视窗」".into());
    } else if raw.contains("打开小工具") || raw.contains("小工具页") || raw == "小工具" {
        ui_nav = Some("tools");
        notes.push("已切换到「小工具」".into());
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

    // 5. Desktop Backup Restore
    if raw.contains("还原桌面") || raw.contains("恢复桌面") || raw.contains("撤销桌面整理") {
        actions.push(serde_json::json!({ "type": "desktop_restore" }));
    }

    // 6. Proxy controls (Heal / Speedtest / Auto-route / Specific Region / Routing mode / Toggle)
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
    if raw.contains("切换账号") || raw.contains("换号") || raw.contains("换个号") {
        actions.push(serde_json::json!({ "type": "account_switch" }));
    } else if raw.contains("登录账号") || raw.contains("登录google") || low.contains("登录 google") {
        actions.push(serde_json::json!({ "type": "account_login" }));
    }

    // 9. Output / Workspace / Log Folders
    if raw.contains("打开输出目录") || raw.contains("打开产出目录") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "outputs" }));
    } else if raw.contains("打开总结目录") || raw.contains("总结在哪里") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "summaries" }));
    } else if raw.contains("打开转换目录") || raw.contains("转换的文件在哪") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "converted" }));
    } else if raw.contains("打开工作区") || raw.contains("家庭工作区") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "workspace" }));
    } else if raw.contains("打开日志") || raw.contains("日志目录") {
        actions.push(serde_json::json!({ "type": "open_folder", "target": "logs" }));
    }

    // 10. Settings toggles
    if raw.contains("开机自启") || raw.contains("开机启动") {
        let val = !(raw.contains("关闭") || raw.contains("取消"));
        actions.push(serde_json::json!({ "type": "toggle_setting", "key": "auto_start_on_login", "value": val }));
    }
    if raw.contains("缩小到托盘") || raw.contains("最小化到托盘") {
        let val = !(raw.contains("关闭") || raw.contains("取消"));
        actions.push(serde_json::json!({ "type": "toggle_setting", "key": "minimize_to_tray", "value": val }));
    }

    // 11. Updates & Tools & Antigravity Desktop
    if raw.contains("立即更新") || raw.contains("一键更新") || raw.contains("马上升级") {
        actions.push(serde_json::json!({ "type": "apply_update" }));
    } else if raw.contains("检查更新") || raw.contains("有没有更新") || raw.contains("新版本") {
        actions.push(serde_json::json!({ "type": "check_update" }));
    }
    if raw.contains("下载ffmpeg") || raw.contains("安装ffmpeg") || raw.contains("准备转换工具") {
        actions.push(serde_json::json!({ "type": "prepare_converter_tools" }));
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
                    "navigate:monitor" => push_unique("打开监视窗"),
                    "navigate:docs" => push_unique("会话与文档"),
                    "navigate:tools" => push_unique("打开小工具"),
                    "navigate:network" => push_unique("打开线路"),
                    "tool:format_convert" => push_unique("打开格式转换"),
                    "tool:organize_desktop" => push_unique("打开整理桌面"),
                    "tool:organize_downloads" => push_unique("打开整理下载"),
                    "tool:doc_summary" => push_unique("打开文档总结"),
                    "tool:study_notebook" => push_unique("建学习笔记本"),
                    "tool:workspace_upload" => push_unique("上传文件"),
                    "tool:doc_manager" => push_unique("会话与文档"),
                    "tool:settings" => push_unique("打开设置"),
                    "tool:close_settings" => push_unique("关闭设置"),
                    "tool:diagnostics" => push_unique("一键体检"),
                    "tool:outputs" => push_unique("保存位置"),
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
        } else if tag.starts_with("desktop_restore") {
            push_unique("还原桌面");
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
        } else if tag.starts_with("prepare_converter_tools") || tag.starts_with("tool.converter_prepare") {
            push_unique("准备转换组件");
        } else if tag.starts_with("proxy.select_node") {
            push_unique("切换线路节点");
        } else if tag.starts_with("proxy.list_nodes") {
            push_unique("查看节点");
        } else if tag.starts_with("proxy.refresh_subscription") {
            push_unique("刷新订阅");
        } else if tag.starts_with("agy.ask") {
            push_unique("打开 Antigravity 执行任务");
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
        let out_view = {
            let st = c.local_state.read().await;
            build_output_config_view(&c.install_dir, &st)
        };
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
                    wins.iter().find(|w| w.process_name.to_ascii_lowercase().contains("antigravity")).cloned()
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
            "quota_limited": snap.quota.limit_reached,
            "outputs": {
                "projects": out_view.projects_effective,
                "summaries": out_view.summaries_effective,
                "converted": out_view.converted_effective,
            },
            "desktop_cu": cu_context,
        })
        .to_string();

        c.logger.agy("AGY", format!("调用内部 agy 控制规划处理：「{}」", raw));
        match query_internal_agy_plan(&agy_cli, &ws, proxy_port, &live_summary, raw).await {
            Ok(plan) => {
                if plan.quota_limited {
                    *c.quota_status.write().await = AgyQuotaStatus {
                        limit_reached: true,
                        message: Some("Antigravity 当前周期额度已达上限".into()),
                        reset_hint: Some("稍后自动恢复 · 如需临时提问可明确说「帮我问问 Gemini」".into()),
                        detected_at: Some(chrono::Local::now().format("%H:%M").to_string()),
                    };
                    c.logger.warn("QUOTA", "内部 agy 对话返回额度上限提示");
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
                    },
                    None,
                ));
            }
            Err(e) => {
                let err_str = e.to_string();
                let err_low = err_str.to_ascii_lowercase();
                c.logger.warn("AGY", format!("内部 agy 调用异常：{}", err_str));
                let friendly_reply = if err_str.contains("超时") || err_low.contains("timeout") {
                    "刚刚响应稍微慢了一点，请再试一次；像打开翻译、格式转换、整理桌面、换线路、调大字等常用操作随时都能秒执行。"
                } else {
                    "随身助手刚才遇到一点小波动，您可以再发一次试试；常用功能（打开翻译、格式转换、整理桌面、换线路等）也可以直接点左侧菜单或继续吩咐我。"
                };
                return Ok(ok_json(
                    AssistRes {
                        reply: friendly_reply.into(),
                        trace: String::new(),
                        executed_actions: Vec::new(),
                        need_agy_setup: false,
                        open_agy_desktop: true,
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
            },
            None,
        ));
    }
    c.logger.info("AGY", "本机尚未安装内部 agy 命令行引擎，已暂存需求并提示一键开启直连");
    Ok(ok_json(
        AssistRes {
            reply: "首次自由对话需要先启用一次随身助手内核（仅需点一次），常用指令（打开翻译、格式转换、整理桌面、换线路、调大字等）现在就能直接使用。".into(),
            trace: String::new(),
            executed_actions: Vec::new(),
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
        "doc_summary" => {
            if path_bufs.is_empty() {
                return Ok(err_json("请先拖入或选择至少 1 份文档"));
            }
            let state = c.local_state.read().await.clone();
            let proxy_port = match c.active_proxy_port().await {
                Some(p) => Some(p),
                None => c.ensure_proxy_running().await.ok(),
            };
            match c.summary_mgr.enqueue_summary(
                state,
                path_bufs,
                req.instruction,
                None,
                proxy_port,
                c.progress.clone(),
            ) {
                Ok(job) => {
                    c.logger.ok("TOOL", format!("已提交静默文档总结任务 {}", job.job_id));
                    Ok(ok_json(
                        serde_json::to_value(&job).unwrap_or_default(),
                        Some("已开始通过内部 AGY 静默总结文档...".into()),
                    ))
                }
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        "format_convert" => {
            c.emit(AppEvent::UiControl {
                navigate: Some("tools".into()),
                theme: None,
                scale: None,
                spotlight_id: None,
                open_tool: Some("format_convert".into()),
                show_main: true,
            });
            Ok(ok_json(
                serde_json::json!({
                    "navigated": true,
                    "open_tool": "format_convert",
                    "paths": req.paths,
                }),
                Some("请在格式转换面板中选择目标格式后开始转换".into()),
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
                    c.logger.ok("TOOL", &msg);
                    Ok(ok_json(
                        serde_json::to_value(&staged).unwrap_or_default(),
                        Some(msg),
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
        "doc_summary" => {
            let picked = tokio::task::spawn_blocking(|| {
                pick_files_dialog("选择需要总结要点的文档（PDF / Word / TXT / Markdown）")
            })
            .await
            .unwrap_or_default();
            if picked.is_empty() {
                return Ok(err_json("已取消选择文件"));
            }
            let state = c.local_state.read().await.clone();
            let proxy_port = match c.active_proxy_port().await {
                Some(p) => Some(p),
                None => c.ensure_proxy_running().await.ok(),
            };
            match c.summary_mgr.enqueue_summary(
                state,
                picked,
                None,
                None,
                proxy_port,
                c.progress.clone(),
            ) {
                Ok(job) => {
                    c.logger.ok("TOOL", format!("已启动静默文档总结任务 {}", job.job_id));
                    Ok(ok_json(
                        serde_json::to_value(&job).unwrap_or_default(),
                        Some("已开始通过内部 AGY 静默总结文档".into()),
                    ))
                }
                Err(e) => Ok(err_json(e.to_string())),
            }
        }
        "format_convert" => {
            c.emit(AppEvent::UiControl {
                navigate: Some("tools".into()),
                theme: None,
                scale: None,
                spotlight_id: None,
                open_tool: Some("format_convert".into()),
                show_main: true,
            });
            Ok(ok_json(
                serde_json::json!({ "navigated": true, "open_tool": "format_convert" }),
                Some("已打开格式转换面板".into()),
            ))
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
                text: None,
                toggle: true,
                always_on_top: None,
                account_id: acc_id,
                account_label: acc_win_label,
            });
            c.logger.info("TOOL", "已切换贴靠谷歌翻译侧窗");
            Ok(ok_json(serde_json::json!({ "opened": true }), Some("已切换谷歌翻译侧窗".into())))
        }
        "youtube" => {
            let _ = c.ensure_proxy_running().await;
            let (acc_id, acc_win_label) = {
                let st = c.local_state.read().await;
                let acc = st.active_account();
                (acc.id.clone(), c.format_account_for_window(&st, &acc))
            };
            c.emit(AppEvent::OpenBrowser {
                url: "https://www.youtube.com".to_string(),
                title: Some("YouTube".to_string()),
                account_id: acc_id,
                account_label: acc_win_label,
            });
            c.logger.info("TOOL", "已在共用 Cookie 内置浏览器中打开 YouTube");
            Ok(ok_json(
                serde_json::json!({ "opened": true, "url": "https://www.youtube.com" }),
                Some("已在共用浏览器中打开 YouTube".into()),
            ))
        }
        _ => Ok(err_json("未知的小工具标识")),
    }
}

// ==================== R2 FORMAT CONVERTER ROUTES ====================

async fn handle_converter_status(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<ConverterStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.converter.status(), None))
}

#[derive(Deserialize, Default)]
struct PrepareToolsReq {
    #[serde(default)]
    tools: Vec<String>,
}

async fn handle_converter_prepare(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<PrepareToolsReq>>,
) -> Result<Json<ApiResp<ConverterStatus>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let tools = body.map(|b| b.0.tools).unwrap_or_default();
    let proxy_port = match c.active_proxy_port().await {
        Some(p) => Some(p),
        None => c.ensure_proxy_running().await.ok(),
    };
    let status = c
        .converter
        .prepare_tools_bg(tools, proxy_port, c.progress.clone());
    c.logger.info("TOOL", "已启动转换引擎后台静默准备");
    Ok(ok_json(status, Some("正在后台静默准备转换引擎...".into())))
}

#[derive(Deserialize)]
struct ConvertReq {
    paths: Vec<String>,
    target_format: String,
    output_dir: Option<String>,
    quality: Option<String>,
}

async fn handle_converter_convert(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<ConvertReq>,
) -> Result<Json<ApiResp<ConverterJob>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let path_bufs: Vec<PathBuf> = req
        .paths
        .iter()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let state = c.local_state.read().await.clone();
    let override_dir = req
        .output_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let out_dir = resolve_output_dir(
        &c.install_dir,
        &state,
        OutputKind::Converted,
        override_dir.as_deref(),
    );
    let proxy_port = match c.active_proxy_port().await {
        Some(p) => Some(p),
        None => c.ensure_proxy_running().await.ok(),
    };
    match c.converter.enqueue_convert(
        path_bufs,
        req.target_format,
        out_dir,
        req.quality,
        proxy_port,
        c.progress.clone(),
    ) {
        Ok(job) => {
            c.logger.ok(
                "TOOL",
                format!("已创建格式转换任务 {} -> .{}", job.job_id, job.target_format),
            );
            Ok(ok_json(job, Some("已开始格式转换（缺失组件将自动静默准备）".into())))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Deserialize)]
struct JobIdQuery {
    id: String,
}

async fn handle_converter_job(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Query(q): Query<JobIdQuery>,
) -> Result<Json<ApiResp<ConverterJob>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match c.converter.get_job(&q.id) {
        Some(job) => Ok(ok_json(job, None)),
        None => Ok(err_json("未找到对应的转换任务")),
    }
}

async fn handle_converter_jobs(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<ConverterJob>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    Ok(ok_json(c.converter.list_jobs(), None))
}

// ==================== R3 AGY DESKTOP ORGANIZER ROUTES ====================

#[derive(Deserialize, Default)]
struct DesktopAnalyzeReq {
    use_agy: Option<bool>,
}

async fn handle_desktop_analyze(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<DesktopAnalyzeReq>>,
) -> Result<Json<ApiResp<DesktopOrganizePlan>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let use_agy = body.and_then(|b| b.0.use_agy).unwrap_or(true);
    let proxy_port = c.active_proxy_port().await;
    let install_dir = c.install_dir.clone();
    match tokio::task::spawn_blocking(move || analyze_desktop(&install_dir, proxy_port, use_agy))
        .await
    {
        Ok(plan) => {
            c.logger.info(
                "TOOL",
                format!(
                    "桌面整理分析完成 ({})：{} 个项目 -> {} 个文件夹",
                    plan.analysis_source,
                    plan.total_items_scanned,
                    plan.folders.len()
                ),
            );
            Ok(ok_json(plan, None))
        }
        Err(e) => Ok(err_json(format!("桌面分析异常：{}", e))),
    }
}

#[derive(Deserialize)]
struct DesktopApplyReq {
    plan: DesktopOrganizePlan,
}

async fn handle_desktop_apply(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(mut req): Json<DesktopApplyReq>,
) -> Result<Json<ApiResp<DesktopApplyResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let Some(real_desktop) = dirs::desktop_dir() else {
        return Ok(err_json("无效的桌面目录"));
    };
    let Ok(canon_real) = std::fs::canonicalize(&real_desktop) else {
        return Ok(err_json("无效的桌面目录"));
    };
    let req_dir_str = req.plan.desktop_dir.trim();
    if req_dir_str.is_empty() {
        return Ok(err_json("无效的桌面目录"));
    }
    let Ok(canon_plan) = std::fs::canonicalize(req_dir_str) else {
        return Ok(err_json("无效的桌面目录"));
    };
    if canon_plan != canon_real {
        return Ok(err_json("无效的桌面目录"));
    }
    req.plan.desktop_dir = real_desktop.display().to_string();

    let install_dir = c.install_dir.clone();
    match tokio::task::spawn_blocking(move || apply_desktop_plan(&install_dir, req.plan)).await {
        Ok(Ok(res)) => {
            c.logger.ok("TOOL", &res.summary);
            Ok(ok_json(res.clone(), Some(res.summary)))
        }
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(format!("执行桌面整理异常：{}", e))),
    }
}

async fn handle_desktop_backups(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<Vec<DesktopBackupSummary>>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let install_dir = c.install_dir.clone();
    let list = tokio::task::spawn_blocking(move || list_desktop_backups(&install_dir))
        .await
        .unwrap_or_default();
    Ok(ok_json(list, None))
}

#[derive(Deserialize, Default)]
struct DesktopRestoreReq {
    backup_id: Option<String>,
}

async fn handle_desktop_restore(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    body: Option<Json<DesktopRestoreReq>>,
) -> Result<Json<ApiResp<DesktopRestoreResult>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let backup_id = body.and_then(|b| b.0.backup_id);
    let install_dir = c.install_dir.clone();
    match tokio::task::spawn_blocking(move || {
        restore_desktop_backup(&install_dir, backup_id.as_deref())
    })
    .await
    {
        Ok(Ok(res)) => {
            c.logger.ok("TOOL", &res.summary);
            Ok(ok_json(res.clone(), Some(res.summary)))
        }
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(format!("恢复桌面备份异常：{}", e))),
    }
}

async fn handle_desktop_pick_icon(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<String>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let install_dir = c.install_dir.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut dlg = rfd::FileDialog::new().set_title("选择自定义文件夹图标");
        #[cfg(target_os = "windows")]
        {
            dlg = dlg.add_filter(
                "图标与图片 (*.ico;*.png;*.exe;*.dll)",
                &["ico", "png", "exe", "dll"],
            );
        }
        #[cfg(target_os = "macos")]
        {
            dlg = dlg.add_filter("图标与图片 (*.icns;*.png)", &["icns", "png"]);
        }
        let Some(picked) = dlg.pick_file() else {
            return Ok(None);
        };
        prepare_custom_icon(&install_dir, &picked).map(Some)
    })
    .await;

    match res {
        Ok(Ok(Some(path))) => Ok(ok_json(
            path.display().to_string(),
            Some("已选择并准备好自定义文件夹图标".into()),
        )),
        Ok(Ok(None)) => Ok(err_json("未选择图标文件")),
        Ok(Err(e)) => Ok(err_json(e.to_string())),
        Err(e) => Ok(err_json(format!("选择图标异常：{}", e))),
    }
}

// ==================== R4 OUTPUT DIR & ASYNC SUMMARY ROUTES ====================

async fn handle_outputs_config(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<OutputConfigView>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let st = c.local_state.read().await.clone();
    Ok(ok_json(build_output_config_view(&c.install_dir, &st), None))
}

#[derive(Deserialize, Default)]
struct SetOutputDirReq {
    kind: Option<String>,
    path: Option<String>,
    #[serde(default)]
    pick: bool,
    #[serde(default)]
    reset: bool,
}

async fn handle_outputs_set_dir(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SetOutputDirReq>,
) -> Result<Json<ApiResp<OutputConfigView>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("global")
        .to_ascii_lowercase();

    if req.reset {
        let mut st = c.local_state.write().await;
        match kind.as_str() {
            "projects" => st.custom_output_projects = None,
            "summaries" => st.custom_output_summaries = None,
            "converted" => st.custom_output_converted = None,
            "all" => {
                st.custom_output_dir = None;
                st.custom_output_projects = None;
                st.custom_output_summaries = None;
                st.custom_output_converted = None;
            }
            _ => st.custom_output_dir = None,
        }
        let _ = st.save();
        let view = build_output_config_view(&c.install_dir, &st);
        c.logger.info("CORE", format!("已恢复默认产出保存目录 ({})", kind));
        return Ok(ok_json(view, Some("已恢复安装目录内的默认保存文件夹".into())));
    }

    let chosen: Option<PathBuf> = if req.pick {
        tokio::task::spawn_blocking(|| pick_folder_with_title("选择默认保存文件夹"))
            .await
            .ok()
            .flatten()
    } else {
        req.path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };

    let Some(dir) = chosen else {
        return Ok(err_json("未选择文件夹"));
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Ok(err_json(format!("无法创建或使用该文件夹：{}", e)));
    }

    let mut st = c.local_state.write().await;
    match kind.as_str() {
        "projects" => st.custom_output_projects = Some(dir.clone()),
        "summaries" => st.custom_output_summaries = Some(dir.clone()),
        "converted" => st.custom_output_converted = Some(dir.clone()),
        _ => st.custom_output_dir = Some(dir.clone()),
    }
    let _ = st.save();
    let view = build_output_config_view(&c.install_dir, &st);
    c.logger.ok(
        "CORE",
        format!("已设置默认保存目录 ({}) -> {}", kind, dir.display()),
    );
    Ok(ok_json(
        view,
        Some(format!("已更新默认保存路径：{}", dir.display())),
    ))
}

#[derive(Deserialize)]
struct SummaryRunReq {
    paths: Vec<String>,
    instruction: Option<String>,
    output_dir: Option<String>,
}

async fn handle_summary_run(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Json(req): Json<SummaryRunReq>,
) -> Result<Json<ApiResp<SummaryJob>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    let path_bufs: Vec<PathBuf> = req
        .paths
        .iter()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    let override_dir = req
        .output_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let state = c.local_state.read().await.clone();
    let proxy_port = match c.active_proxy_port().await {
        Some(p) => Some(p),
        None => c.ensure_proxy_running().await.ok(),
    };
    match c.summary_mgr.enqueue_summary(
        state,
        path_bufs,
        req.instruction,
        override_dir,
        proxy_port,
        c.progress.clone(),
    ) {
        Ok(job) => {
            c.logger.ok("TOOL", format!("已启动静默文档总结任务 {}", job.job_id));
            Ok(ok_json(job, Some("已开始通过内部 AGY 静默总结文档...".into())))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_summary_job(
    State(c): State<Arc<DailyController>>,
    headers: HeaderMap,
    Query(q): Query<JobIdQuery>,
) -> Result<Json<ApiResp<SummaryJob>>, StatusCode> {
    check_auth(&headers, &c.token)?;
    match c.summary_mgr.get_job(&q.id) {
        Some(job) => Ok(ok_json(job, None)),
        None => Ok(err_json("未找到对应的总结任务")),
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

fn position_sidecar_outside_right(main_win: &Window, sidecar_win: &Window, allow_nudge_main: bool) {
    let Ok(mut main_pos) = main_win.outer_position() else { return; };
    let main_outer = main_win.outer_size();
    let main_inner = main_win.inner_size();
    let sf = main_win.scale_factor().max(1.0);

    // Windows 10/11 DWM invisible resize border per window = (outer_width - inner_width) / 2 (~7-8px each side).
    // Subtracting the combined invisible frame widths makes the VISIBLE window edges sit tightly with a sleek 2px seam!
    let h_frame_total = main_outer.width.saturating_sub(main_inner.width) as i32;
    let visual_gap = (2.0 * sf).round() as i32;
    let wing_inner_w = (420.0 * sf).round() as u32;
    let wing_inner_h = main_inner.height.max((480.0 * sf).round() as u32);
    let wing_outer_w = wing_inner_w as i32 + h_frame_total;
    let step_right = main_outer.width as i32 - h_frame_total + visual_gap;

    let mut target_x = main_pos.x + step_right;
    let mut target_y = main_pos.y;

    if let Some(mon) = main_win.current_monitor() {
        let mpos = mon.position();
        let msize = mon.size();
        let mon_left = mpos.x;
        let mon_right = mpos.x + msize.width as i32;
        let visible_sidecar_right = target_x + wing_outer_w - (h_frame_total / 2);

        if visible_sidecar_right > mon_right {
            let total_visible_w = main_inner.width as i32 + wing_inner_w as i32 + visual_gap;
            if allow_nudge_main && total_visible_w <= msize.width as i32 {
                // Gently shift main window left so BOTH main + sidecar sit flush side-by-side with ZERO overlap!
                let desired_visible_left = (mon_right - total_visible_w - visual_gap).max(mon_left);
                let new_main_x = desired_visible_left - (h_frame_total / 2);
                main_win.set_outer_position(PhysicalPosition::new(new_main_x, main_pos.y));
                main_pos.x = new_main_x;
                target_x = main_pos.x + step_right;
            } else {
                // Fall back to docking flush on the left edge if there's space
                let left_x = main_pos.x - wing_outer_w + h_frame_total - visual_gap;
                if left_x + (h_frame_total / 2) >= mon_left {
                    target_x = left_x;
                } else {
                    target_x = (mon_right - wing_outer_w + (h_frame_total / 2)).max(mon_left);
                }
            }
        }
        target_y = target_y.max(mpos.y);
    }

    // Match exact client height of main window so top title bar & bottom border align pixel-for-pixel!
    sidecar_win.set_inner_size(PhysicalSize::new(wing_inner_w, wing_inner_h));
    sidecar_win.set_outer_position(PhysicalPosition::new(target_x, target_y));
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
  const nonce = {nonce};
  try {{
    if (window.sessionStorage && sessionStorage.getItem(nonce)) return;
  }} catch (e) {{}}
  const txt = {encoded};
  const autoSend = {auto_send};
  if (!txt || !txt.trim()) return;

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
      if (tries > 50) clearInterval(iv);
      return;
    }}
    const el = findEditor();
    if (el && !filled) {{
      filled = true;
      try {{
        if (window.sessionStorage) sessionStorage.setItem(nonce, '1');
      }} catch (e) {{}}
      el.focus();
      if (el.tagName === 'TEXTAREA') {{
        const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set;
        if (setter) setter.call(el, txt); else el.value = txt;
        el.dispatchEvent(new Event('input', {{ bubbles: true }}));
      }} else {{
        try {{
          const sel = window.getSelection();
          const range = document.createRange();
          range.selectNodeContents(el);
          sel.removeAllRanges();
          sel.addRange(range);
          document.execCommand('delete', false, null);
          document.execCommand('insertText', false, txt);
        }} catch (e) {{}}
        if ((el.innerText || '').trim().length < Math.min(2, txt.length)) {{
          el.classList.remove('ql-blank');
          el.textContent = txt;
        }}
        el.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: txt }}));
        el.dispatchEvent(new Event('change', {{ bubbles: true }}));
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
    }} else if (tries > 50) {{
      clearInterval(iv);
    }}
  }}, 350);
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

  let ticks = 0;
  const iv = setInterval(() => {
    detect(false);
    ticks++;
    if (ticks > 25) clearInterval(iv);
  }, 1500);
  window.addEventListener('load', () => setTimeout(() => detect(false), 600));
  window.addEventListener('focus', () => detect(false));
  document.addEventListener('visibilitychange', () => { if (!document.hidden) detect(false); });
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
    spawn_google_child_window_with_init(
        target,
        event_proxy,
        google_ctx,
        id,
        kind,
        account_id,
        account_label,
        title,
        url,
        size,
        cascade_index,
        files,
        None,
    )
}

fn spawn_google_child_window_with_init(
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
    extra_init_script: Option<&str>,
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
    let ipc_proxy = event_proxy.clone();
    let nw_acct_id = account_id.to_string();
    let nw_acct_label = account_label.to_string();
    let nw_proxy = event_proxy;
    let mut builder = WebViewBuilder::with_web_context(google_ctx)
        .with_background_color((18, 19, 22, 255))
        .with_initialization_script(GOOGLE_ACCOUNT_DETECT_JS);
    if let Some(extra_js) = extra_init_script {
        builder = builder.with_initialization_script(extra_js);
    }
    let webview = builder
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
                            let _ = ipc_proxy.send_event(AppEvent::GoogleAccountDetected {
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
    let mut translate_wins: HashMap<String, WindowId> = HashMap::new();
    let mut nlm_counter: usize = 0;
    let mut browser_counter: usize = 0;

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
                                let mut hid_sidecar = false;
                                for w in children.values_mut() {
                                    if w.visible && (w.kind == "gemini" || w.kind == "translate") {
                                        w.window.set_visible(false);
                                        w.visible = false;
                                        hid_sidecar = true;
                                    }
                                }
                                if hid_sidecar {
                                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                                }
                            } else {
                                children.clear();
                                rt.block_on(ctrl_loop.cleanup_before_exit());
                                *cf = ControlFlow::Exit;
                            }
                        }
                        WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                            for w in children.values() {
                                if w.visible && (w.kind == "gemini" || w.kind == "translate") {
                                    position_sidecar_outside_right(&window, &w.window, false);
                                }
                            }
                        }
                        _ => {}
                    }
                } else if let WindowEvent::CloseRequested = win_ev {
                    if let Some(removed) = children.remove(&window_id) {
                        if removed.kind == "gemini" {
                            gemini_wins.retain(|_, v| *v != window_id);
                        } else if removed.kind == "translate" {
                            translate_wins.retain(|_, v| *v != window_id);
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
                let init_prompt_js = prompt
                    .as_ref()
                    .map(|p| build_gemini_prompt_injection_js(p, create_task, true));
                if let Some(mut g) = spawn_google_child_window_with_init(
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
                    init_prompt_js.as_deref(),
                ) {
                    position_sidecar_outside_right(&window, &g.window, true);
                    if let Some(pin) = always_on_top {
                        g.always_on_top = pin;
                        g.window.set_always_on_top(pin);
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
                        sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                if let Some(mut win) = spawn_google_child_window(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    win_key,
                    "translate",
                    &acc_id,
                    &acc_label,
                    &tr_title,
                    &tr_url,
                    (420.0, 650.0),
                    0,
                    Vec::new(),
                ) {
                    position_sidecar_outside_right(&window, &win.window, true);
                    if let Some(pin) = always_on_top {
                        win.always_on_top = pin;
                        win.window.set_always_on_top(pin);
                    }
                    let wid = win.window.id();
                    translate_wins.insert(acc_id, wid);
                    children.insert(wid, win);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                let id = format!("browser-{}", browser_counter);
                let base_title = match title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(t) => t.to_string(),
                    None => {
                        let host = url::Url::parse(&br_url)
                            .ok()
                            .and_then(|p| p.host_str().map(|s| s.to_string()))
                            .unwrap_or_else(|| "内置浏览器".to_string());
                        if host.contains("youtube.com") || host == "youtu.be" {
                            "YouTube".to_string()
                        } else {
                            format!("内置浏览器 · {}", host)
                        }
                    }
                };
                let full_title = if acc_label.is_empty() {
                    base_title
                } else {
                    format!("{} [{}]", base_title, acc_label)
                };
                let ctx = get_or_create_account_context(&mut google_contexts, &ctrl_loop.install_dir, &acc_id);
                if let Some(win) = spawn_google_child_window(
                    target,
                    child_ipc_proxy.clone(),
                    ctx,
                    id,
                    "browser",
                    &acc_id,
                    &acc_label,
                    &full_title,
                    &br_url,
                    (1080.0, 740.0),
                    browser_counter,
                    Vec::new(),
                ) {
                    let wid = win.window.id();
                    children.insert(wid, win);
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
                } else {
                    open_url_in_browser(&br_url);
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
                        login_url,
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

            Event::UserEvent(AppEvent::RefreshAccountDetect) => {
                for w in children.values() {
                    let _ = w
                        .webview
                        .evaluate_script("window.__e2aDetectAccount && window.__e2aDetectAccount(true);");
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
                    sync_windows_snapshot(&rt, &ctrl_loop, &children);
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
                                }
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
                    if let Err(e) = launch_or_drive_antigravity(&c, None, Vec::new(), false).await {
                        c.logger.warn("AGY", format!("唤起 Antigravity 桌面端失败：{}", e));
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
        .route("/api/accounts/refresh", post(handle_accounts_refresh))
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
        .route("/api/tools/converter/status", get(handle_converter_status))
        .route("/api/tools/converter/prepare", post(handle_converter_prepare))
        .route("/api/tools/converter/convert", post(handle_converter_convert))
        .route("/api/tools/converter/job", get(handle_converter_job))
        .route("/api/tools/converter/jobs", get(handle_converter_jobs))
        .route("/api/tools/desktop/analyze", post(handle_desktop_analyze))
        .route("/api/tools/desktop/apply", post(handle_desktop_apply))
        .route("/api/tools/desktop/backups", get(handle_desktop_backups))
        .route("/api/tools/desktop/restore", post(handle_desktop_restore))
        .route("/api/tools/desktop/pick-icon", post(handle_desktop_pick_icon))
        .route("/api/tools/summary/run", post(handle_summary_run))
        .route("/api/tools/summary/job", get(handle_summary_job))
        .route("/api/outputs/config", get(handle_outputs_config))
        .route("/api/outputs/set-dir", post(handle_outputs_set_dir))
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
            .route("/api/explorer/catalog", get(handle_explorer_catalog))
            .route("/api/tools/organize-preview", post(handle_organize_preview))
            .route("/api/outputs/config", get(handle_outputs_config))
            .route("/api/tools/converter/status", get(handle_converter_status))
            .route("/api/tools/converter/jobs", get(handle_converter_jobs))
            .route("/api/tools/desktop/backups", get(handle_desktop_backups))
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

        // 3. Offline checks for Logs, Windows, Quota, Outputs, Converter, Desktop Backups, Catalog & UI Control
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

        let out_cfg: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/outputs/config", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if out_cfg["ok"].as_bool() != Some(true) || out_cfg["data"]["summaries_effective"].as_str().is_none() {
            bail!("Outputs config endpoint failed");
        }

        let conv_status: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/tools/converter/status", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if conv_status["ok"].as_bool() != Some(true) || conv_status["data"]["tools"].as_array().is_none() {
            bail!("Converter status endpoint failed");
        }

        let conv_jobs: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/tools/converter/jobs", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if conv_jobs["ok"].as_bool() != Some(true) {
            bail!("Converter jobs endpoint failed");
        }

        let desk_backups: serde_json::Value = client
            .get(format!("http://127.0.0.1:{}/api/tools/desktop/backups", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .send()
            .await?
            .json()
            .await?;
        if desk_backups["ok"].as_bool() != Some(true) {
            bail!("Desktop backups endpoint failed");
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

        let ui_ctrl: serde_json::Value = client
            .post(format!("http://127.0.0.1:{}/api/agent/ui/control", port))
            .header("X-Easy2AGY-Token", &ctrl.token)
            .json(&serde_json::json!({"navigate": "home", "open_tool": "format_convert"}))
            .send()
            .await?
            .json()
            .await?;
        if ui_ctrl["ok"].as_bool() != Some(true) {
            bail!("UI control endpoint failed");
        }

        // 4. End-to-end Floating Helper internal control verification (single + compound commands!)
        for cmd_text in [
            "帮我把字放大并切到浅色主题",
            "帮我把字体调小",
            "帮我打开翻译窗翻译 Hello",
            "帮我打开格式转换",
            "帮我打开文档总结",
            "帮我整理桌面",
            "帮我打开设置",
            "帮我打开会话管理",
            "帮我打开YouTube",
            "帮我体检一下",
            "帮我打开监视窗",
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

        let emitted_count = captured_events.lock().map(|g| g.len()).unwrap_or(0);
        if emitted_count < 10 {
            bail!("Expected >=10 emitted AppEvents from floating helper controls, got {}", emitted_count);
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
            "APP_SMOKE_OK version={} port={} agy_installed={} logs={} windows={} catalog={} tools={} helper_events={}",
            body["data"]["app_version"],
            port,
            body["data"]["antigravity"]["installed"],
            logs["data"].as_array().map(|a| a.len()).unwrap_or(0),
            wins["data"].as_array().map(|a| a.len()).unwrap_or(0),
            cat["data"].as_array().map(|a| a.len()).unwrap_or(0),
            conv_status["data"]["tools"].as_array().map(|a| a.len()).unwrap_or(0),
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
}
