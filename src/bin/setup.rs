#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{bail, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use easy2agy::antigravity::{
    detect_local_antigravity, download_and_install_antigravity,
    ensure_family_workspace_with_options,
};
use easy2agy::config::{InstallPointer, LocalState, PresetConfig};
use easy2agy::mihomo::{
    fetch_and_save_subscription, set_progress, MihomoManager, ProgressState,
};
use easy2agy::outputs::ensure_output_dirs;
use easy2agy::uninstall::{
    resolve_isolated_install_dir, stop_easy2agy_and_mihomo_under_dir, write_managed_marker,
    MARKER_FILE_NAME,
};
use easy2agy::win_sys::{
    create_shortcuts_and_rescue, install_panic_hook, list_candidate_drives, open_url_in_browser,
    pick_folder_dialog, recover_stale_proxy_if_needed, set_login_autostart, show_info_messagebox,
    validate_install_dir, webview_data_dir, DriveInfo, SingleInstanceGuard,
};
use easy2agy::{attach_parent_console_if_cli, bundle, APP_ICON_RGBA, APP_VERSION};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Icon as WindowIcon, Theme, WindowBuilder};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use wry::{WebContext, WebViewBuilder};

const SETUP_HTML: &str = include_str!("../../ui/setup.html");

#[derive(Clone)]
struct SetupState {
    token: String,
    current_exe: PathBuf,
    preset: Arc<RwLock<PresetConfig>>,
    has_preset: bool,
    has_embedded_mihomo: bool,
    progress: Arc<RwLock<ProgressState>>,
    quit_cb: Arc<dyn Fn() + Send + Sync>,
}

#[derive(Serialize)]
struct ApiResp<T: Serialize> {
    ok: bool,
    message: Option<String>,
    data: Option<T>,
}

fn ok_json<T: Serialize>(data: T, msg: Option<String>) -> Json<ApiResp<T>> {
    Json(ApiResp {
        ok: true,
        message: msg,
        data: Some(data),
    })
}

fn err_json<T: Serialize>(msg: impl Into<String>) -> Json<ApiResp<T>> {
    Json(ApiResp {
        ok: false,
        message: Some(msg.into()),
        data: None,
    })
}

fn check_auth(headers: &HeaderMap, st: &SetupState) -> Result<(), StatusCode> {
    if headers
        .get("x-easy2agy-token")
        .and_then(|v| v.to_str().ok())
        == Some(st.token.as_str())
    {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Deserialize)]
struct IndexQuery {
    token: Option<String>,
}

async fn handle_index(
    State(st): State<Arc<SetupState>>,
    Query(q): Query<IndexQuery>,
) -> impl IntoResponse {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Html("<h1>Unauthorized</h1>".to_string()));
    }
    (
        StatusCode::OK,
        Html(SETUP_HTML.replace("__EASY2AGY_TOKEN__", &st.token)),
    )
}

fn is_existing_install_dir(dir: &Path) -> bool {
    let app_bin = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    dir.join("data").join("state.json").exists()
        || dir.join(MARKER_FILE_NAME).exists()
        || dir.join(app_bin).exists()
}

fn detect_existing_install_dir() -> Option<PathBuf> {
    if let Some(ptr) = InstallPointer::load() {
        if ptr.install_dir.exists() && is_existing_install_dir(&ptr.install_dir) {
            return Some(ptr.install_dir);
        }
    }
    None
}

#[derive(Serialize)]
struct BootstrapRes {
    app_version: String,
    app_title: String,
    greeting: String,
    has_preset: bool,
    has_embedded_mihomo: bool,
    existing_install_dir: Option<String>,
    drives: Vec<DriveInfo>,
}

async fn handle_bootstrap(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<BootstrapRes>>, StatusCode> {
    check_auth(&headers, &st)?;
    let p = st.preset.read().await.clone();
    let existing = detect_existing_install_dir().map(|d| d.display().to_string());
    Ok(ok_json(
        BootstrapRes {
            app_version: APP_VERSION.to_string(),
            app_title: p.app_title,
            greeting: p.greeting,
            has_preset: st.has_preset,
            has_embedded_mihomo: st.has_embedded_mihomo,
            existing_install_dir: existing,
            drives: list_candidate_drives(),
        },
        None,
    ))
}

async fn handle_progress(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<ProgressState>>, StatusCode> {
    check_auth(&headers, &st)?;
    Ok(ok_json(st.progress.read().await.clone(), None))
}

#[derive(Deserialize)]
struct PickReq {
    path: Option<String>,
}

#[derive(Serialize)]
struct PickRes {
    final_path: String,
    free_gb: f64,
    is_existing_install: bool,
}

async fn handle_pick_folder(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
    Json(req): Json<PickReq>,
) -> Result<Json<ApiResp<PickRes>>, StatusCode> {
    check_auth(&headers, &st)?;
    let init = req.path.map(PathBuf::from);
    let picked = tokio::task::spawn_blocking(move || pick_folder_dialog(init.as_deref()))
        .await
        .ok()
        .flatten();
    let Some(raw) = picked else {
        return Ok(err_json("未选择文件夹"));
    };
    let isolated = resolve_isolated_install_dir(&raw);
    match validate_install_dir(&isolated) {
        Ok(free_gb) => Ok(ok_json(
            PickRes {
                is_existing_install: is_existing_install_dir(&isolated),
                final_path: isolated.display().to_string(),
                free_gb,
            },
            None,
        )),
        Err(e) => Ok(err_json(e.to_string())),
    }
}

#[derive(Serialize)]
struct CheckDirRes {
    final_path: String,
    is_existing_install: bool,
}

async fn handle_check_dir(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
    Json(req): Json<PickReq>,
) -> Result<Json<ApiResp<CheckDirRes>>, StatusCode> {
    check_auth(&headers, &st)?;
    let raw = PathBuf::from(req.path.unwrap_or_default().trim());
    if raw.as_os_str().is_empty() {
        return Ok(ok_json(
            CheckDirRes {
                final_path: String::new(),
                is_existing_install: false,
            },
            None,
        ));
    }
    let isolated = resolve_isolated_install_dir(&raw);
    Ok(ok_json(
        CheckDirRes {
            is_existing_install: is_existing_install_dir(&isolated),
            final_path: isolated.display().to_string(),
        },
        None,
    ))
}

#[derive(Deserialize)]
struct InstallReq {
    picked_dir: String,
    subscription_url: Option<String>,
}

#[derive(Serialize)]
struct InstallRes {
    install_dir: String,
    upgraded: bool,
}

async fn handle_install(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
    Json(req): Json<InstallReq>,
) -> Result<Json<ApiResp<InstallRes>>, StatusCode> {
    check_auth(&headers, &st)?;
    let raw_dir = PathBuf::from(req.picked_dir.trim());
    let install_dir = resolve_isolated_install_dir(&raw_dir);

    if let Err(e) = validate_install_dir(&install_dir) {
        return Ok(err_json(e.to_string()));
    }

    // Detect existing installation BEFORE modifying anything so we preserve all user settings & workspace!
    let is_upgrade = is_existing_install_dir(&install_dir);
    let existing_state = LocalState::load(&install_dir);
    let existing_preset: Option<PresetConfig> = std::fs::read_to_string(
        install_dir.join("data").join("preset.json"),
    )
    .ok()
    .and_then(|s| serde_json::from_str(&s).ok());

    // Update incoming preset if provided manually, then merge safely with existing preset on upgrade
    let incoming_preset = {
        let mut p = st.preset.write().await;
        if let Some(sub) = req
            .subscription_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            p.subscription_url = sub.to_string();
        }
        p.clone()
    };

    let preset = match existing_preset {
        Some(ref old_p) if is_upgrade => PresetConfig::merge_for_upgrade(old_p, &incoming_preset),
        _ => incoming_preset,
    };

    let mut local_state = match existing_state {
        Some(old_st) if is_upgrade => {
            LocalState::merge_for_upgrade(old_st, install_dir.clone(), &preset)
        }
        _ => LocalState::new_installed(install_dir.clone(), &preset),
    };

    let effective_sub = local_state.effective_subscription_url(&preset);
    if effective_sub.trim().is_empty() {
        return Ok(err_json("缺少 Clash 订阅链接，请填入后重试。"));
    }

    if is_upgrade {
        set_progress(
            &st.progress,
            true,
            "步骤 1/5：检测到旧版，正在安全停旧并保留原有配置",
            &install_dir.display().to_string(),
            10,
        )
        .await;
        recover_stale_proxy_if_needed(&install_dir.join("data").join("proxy_backup.json"));
        let stop_dir = install_dir.clone();
        let _ = tokio::task::spawn_blocking(move || stop_easy2agy_and_mihomo_under_dir(&stop_dir)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    } else {
        set_progress(
            &st.progress,
            true,
            "步骤 1/5：创建专属独立文件夹",
            &install_dir.display().to_string(),
            10,
        )
        .await;
    }

    if let Err(e) = write_managed_marker(&install_dir, &preset.app_title, &preset.family_workspace_name) {
        set_progress(&st.progress, false, "", "", 0).await;
        return Ok(err_json(format!("写入目录保护标记失败：{}", e)));
    }

    // 1. Extract embedded daily launcher (`Easy2AGY.exe` on Windows, `Easy2AGY` on macOS)
    let app_bin_name = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    let app_exe_dest = install_dir.join(app_bin_name);
    let extracted_app = match bundle::extract_embedded_app_exe(&st.current_exe, &app_exe_dest) {
        Ok(v) => v,
        Err(e) => {
            set_progress(&st.progress, false, "", "", 0).await;
            return Ok(err_json(format!(
                "覆盖写入主程序失败：{}。若安装了安全软件请暂时放行，或先退出旧版助手后重试。",
                e
            )));
        }
    };
    if !extracted_app {
        let sibling = st
            .current_exe
            .parent()
            .map(|p| p.join(app_bin_name))
            .unwrap_or_default();
        if sibling.exists() {
            if let Err(e) = std::fs::copy(&sibling, &app_exe_dest) {
                set_progress(&st.progress, false, "", "", 0).await;
                return Ok(err_json(format!("复制主程序失败：{}", e)));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&app_exe_dest, std::fs::Permissions::from_mode(0o755));
            }
        } else {
            set_progress(&st.progress, false, "", "", 0).await;
            return Ok(err_json(
                "当前运行的是未封装的裸安装器（Easy2AGY-Setup.exe，约 5 MB），里面未内嵌主程序。请把由打包器生成的「安装_Antigravity助手.exe」（约 30 MB）发到这台电脑运行！",
            ));
        }
    }

    // Save merged preset, preserved local state, and install pointer
    let data_dir = install_dir.join("data");
    let _ = std::fs::create_dir_all(&data_dir);
    let _ = std::fs::write(
        data_dir.join("preset.json"),
        serde_json::to_string_pretty(&preset).unwrap_or_default(),
    );
    let _ = local_state.save();
    let _ = InstallPointer::save(&install_dir);

    // 2. Provision Mihomo core (keeps existing healthy core if no update needed; 100% offline if embedded!)
    set_progress(
        &st.progress,
        true,
        if is_upgrade { "步骤 2/5：校验并更新内置加速内核" } else { "步骤 2/5：释放内置加速内核" },
        "准备 Mihomo 加速引擎...",
        26,
    )
    .await;
    let mut mihomo = MihomoManager::new(install_dir.clone());
    if let Err(e) = mihomo.ensure_binary(&st.current_exe, st.progress.clone()).await {
        set_progress(&st.progress, false, "", "", 0).await;
        return Ok(err_json(e.to_string()));
    }

    // 3. Fetch & validate Clash subscription (on upgrade, preserve working cached provider.yaml if network hiccups)
    let backup_url = local_state.effective_backup_url(&preset);
    let has_cached_provider = mihomo.provider_path().exists()
        && std::fs::metadata(mihomo.provider_path())
            .map(|m| m.len() > 200)
            .unwrap_or(false);
    set_progress(&st.progress, true, "步骤 3/5：同步网络加速节点", "正在验证订阅节点...", 44).await;
    match fetch_and_save_subscription(
        &effective_sub,
        backup_url.as_deref(),
        &mihomo.provider_path(),
        None,
    )
    .await
    {
        Ok(res) => {
            local_state.last_sub_update = Some(chrono::Utc::now());
            if res.userinfo.is_some() {
                local_state.sub_userinfo = res.userinfo;
            }
            let _ = local_state.save();
        }
        Err(e) => {
            if !(is_upgrade && has_cached_provider) {
                set_progress(&st.progress, false, "", "", 0).await;
                return Ok(err_json(e.to_string()));
            }
        }
    }

    // 4. Check Antigravity Desktop (on upgrade, skip re-downloading if already installed & healthy!)
    let local_agy =
        detect_local_antigravity(local_state.agy_install_dir.as_deref(), Some(&install_dir));
    if !local_agy.installed || local_agy.needs_proxy_upgrade {
        set_progress(&st.progress, true, "步骤 4/5：下载官方 Antigravity 客户端", "启动临时高速通道...", 52).await;
        if let Err(e) = mihomo.start(&preset, local_state.routing_mode).await {
            set_progress(&st.progress, false, "", "", 0).await;
            return Ok(err_json(e.to_string()));
        }
        tokio::time::sleep(Duration::from_millis(800)).await;

        let dl_res = download_and_install_antigravity(
            &install_dir,
            &st.current_exe,
            mihomo.mixed_port,
            st.progress.clone(),
        )
        .await;
        mihomo.stop();
        match dl_res {
            Ok(info) => {
                if let Some(ref p) = info.exe_path {
                    if let Some(parent) = Path::new(p).parent() {
                        local_state.agy_install_dir = Some(parent.to_path_buf());
                        let _ = local_state.save();
                    }
                }
            }
            Err(e) => {
                set_progress(&st.progress, false, "", "", 0).await;
                let _ = ensure_output_dirs(&install_dir);
                let _ = ensure_family_workspace_with_options(
                    &install_dir,
                    &preset.family_workspace_name,
                    true,
                    !is_upgrade,
                );
                let _ = create_shortcuts_and_rescue(&install_dir, &app_exe_dest, &preset.app_title);
                return Ok(err_json(format!(
                    "加速环境已装好，但下载 Antigravity 桌面端时超时：{}。您可以稍后重试，或直接打开桌面的助手图标在里面切换线路后再装。",
                    e
                )));
            }
        }
    } else {
        set_progress(
            &st.progress,
            true,
            "步骤 4/5：保留已安装的 Antigravity 客户端",
            &format!(
                "已检测到 Antigravity v{}，跳过重复下载",
                local_agy.version.as_deref().unwrap_or("已安装")
            ),
            85,
        )
        .await;
    }

    // 5. Refresh workspace AGENTS.md (non-destructive), shortcuts, and login auto-start
    set_progress(&st.progress, true, "步骤 5/5：刷新快捷方式与工作区协同配置", "即将完成...", 96).await;
    let _ = ensure_output_dirs(&install_dir);
    let _ = ensure_family_workspace_with_options(
        &install_dir,
        &preset.family_workspace_name,
        true,
        !is_upgrade,
    );
    let _ = create_shortcuts_and_rescue(&install_dir, &app_exe_dest, &preset.app_title);
    if !is_upgrade {
        if set_login_autostart(true, &app_exe_dest).is_ok() {
            local_state.auto_start_on_login = true;
            let _ = local_state.save();
        }
    } else if local_state.auto_start_on_login {
        let _ = set_login_autostart(true, &app_exe_dest);
    }

    set_progress(
        &st.progress,
        false,
        if is_upgrade { "覆盖升级完成" } else { "安装完成" },
        if is_upgrade { "已更新至最新版并完整保留您的原有配置！" } else { "已全部就绪！" },
        100,
    )
    .await;
    Ok(ok_json(
        InstallRes {
            install_dir: install_dir.display().to_string(),
            upgraded: is_upgrade,
        },
        None,
    ))
}

#[derive(Deserialize)]
struct LaunchReq {
    install_dir: String,
}

async fn handle_launch_installed(
    State(st): State<Arc<SetupState>>,
    headers: HeaderMap,
    Json(req): Json<LaunchReq>,
) -> Result<Json<ApiResp<bool>>, StatusCode> {
    check_auth(&headers, &st)?;
    let app_bin_name = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    let exe = PathBuf::from(req.install_dir).join(app_bin_name);
    if exe.exists() {
        let _ = Command::new(&exe).spawn();
    }
    let cb = st.quit_cb.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cb();
    });
    Ok(ok_json(true, None))
}

fn main() {
    install_panic_hook("Antigravity 安装程序");
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            "inspect" => {
                attach_parent_console_if_cli();
                let target = args
                    .get(2)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| std::env::current_exe().unwrap_or_default());
                match bundle::read_bundle_meta(&target) {
                    Ok(Some(meta)) => {
                        println!("V2 Installer Bundle OK!");
                        println!("  Setup base bytes : {}", meta.base_exe_len);
                        println!("  App ZIP bytes    : {}", meta.app_len);
                        println!("  Mihomo ZIP bytes : {}", meta.mihomo_len);
                        println!("  Title            : {}", meta.preset.app_title);
                        println!(
                            "  Subscription     : {}",
                            easy2agy::config::redact_url(&meta.preset.subscription_url)
                        );
                    }
                    Ok(None) => println!("No V2 bundle trailer in {}", target.display()),
                    Err(e) => {
                        eprintln!("Inspect error: {:#}", e);
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--headless-smoke" => {
                attach_parent_console_if_cli();
                if let Err(e) = run_headless_smoke() {
                    eprintln!("Setup smoke failed: {:#}", e);
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    let _guard = match SingleInstanceGuard::acquire("Local\\Easy2AGY_Setup_SingleInstance_V2") {
        Some(g) => g,
        None => {
            show_info_messagebox("安装程序已在运行", "Easy2AGY 安装向导已经打开了，请查看任务栏。");
            return;
        }
    };

    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Easy2AGY-Setup.exe"));
    let (preset, has_preset, has_embedded_mihomo) = bundle::load_preset(&current_exe, None);
    let title = format!("安装 {}", preset.app_title);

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

    let state = Arc::new(SetupState {
        token: token.clone(),
        current_exe,
        preset: Arc::new(RwLock::new(preset)),
        has_preset,
        has_embedded_mihomo,
        progress: Arc::new(RwLock::new(ProgressState::default())),
        quit_cb,
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio");
    let port = rt.block_on(start_server(state.clone())).expect("bind");
    let url = format!("http://127.0.0.1:{}/?token={}", port, token);

    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let window = WindowBuilder::new()
        .with_title(&title)
        .with_inner_size(LogicalSize::new(640.0, 620.0))
        .with_min_inner_size(LogicalSize::new(560.0, 520.0))
        .with_theme(Some(Theme::Dark))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .expect("window");

    let mut web_context = WebContext::new(Some(webview_data_dir("setup")));
    let webview_opt = match WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color((19, 20, 22, 255))
        .with_url(&url)
        .with_devtools(cfg!(debug_assertions))
        .build(&window)
    {
        Ok(wv) => Some(wv),
        Err(e) => {
            let _ = std::fs::write(
                std::env::temp_dir().join("easy2agy_setup_fallback.log"),
                format!("WebView2 fallback: {}", e),
            );
            open_url_in_browser(&url);
            window.set_visible(false);
            None
        }
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep = (&webview_opt, &web_context);
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(()) => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

async fn start_server(state: Arc<SetupState>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/api/setup/bootstrap", get(handle_bootstrap))
        .route("/api/setup/progress", get(handle_progress))
        .route("/api/setup/pick-folder", post(handle_pick_folder))
        .route("/api/setup/check-dir", post(handle_check_dir))
        .route("/api/setup/install", post(handle_install))
        .route("/api/setup/launch-installed", post(handle_launch_installed))
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(port)
}

fn run_headless_smoke() -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let exe = std::env::current_exe()?;
        let (preset, has_preset, has_embedded_mihomo) = bundle::load_preset(&exe, None);
        let token = "smoke_tok".to_string();
        let state = Arc::new(SetupState {
            token: token.clone(),
            current_exe: exe,
            preset: Arc::new(RwLock::new(preset)),
            has_preset,
            has_embedded_mihomo,
            progress: Arc::new(RwLock::new(ProgressState::default())),
            quit_cb: Arc::new(|| {}),
        });
        let port = start_server(state).await?;
        let client = reqwest::Client::builder().no_proxy().build()?;
        let unauth = client
            .get(format!("http://127.0.0.1:{}/api/setup/bootstrap", port))
            .send()
            .await?;
        if unauth.status().as_u16() != 401 {
            bail!("Expected 401, got {}", unauth.status());
        }
        let ok = client
            .get(format!("http://127.0.0.1:{}/api/setup/bootstrap", port))
            .header("X-Easy2AGY-Token", token)
            .send()
            .await?;
        let body: serde_json::Value = ok.json().await?;
        if body["ok"].as_bool() != Some(true) {
            bail!("Bootstrap failed: {}", body);
        }
        println!(
            "SETUP_SMOKE_OK port={} has_preset={} embedded_mihomo={} drives={}",
            port,
            body["data"]["has_preset"],
            body["data"]["has_embedded_mihomo"],
            body["data"]["drives"].as_array().map(|a| a.len()).unwrap_or(0)
        );
        Ok(())
    })
}
