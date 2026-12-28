#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{anyhow, bail, Result};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Json};
use axum::routing::{get, post};
use axum::Router;
use chrono::Utc;
use easy2agy::config::{PresetConfig, RoutingMode};
use easy2agy::mihomo::{
    download_mihomo_release, set_progress, test_subscription_url, ProgressState,
    SubscriptionFetchResult,
};
use easy2agy::win_sys::{
    detect_local_mihomo_candidates, install_panic_hook, open_folder_in_explorer,
    open_url_in_browser, pick_mihomo_file_dialog, pick_save_exe_dialog, webview_data_dir,
};
use easy2agy::{attach_parent_console_if_cli, bundle, APP_ICON_RGBA};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::{Icon as WindowIcon, Theme, WindowBuilder};
use tokio::net::TcpListener;
use tokio::sync::RwLock;
use wry::{WebContext, WebViewBuilder};

const PACKER_HTML: &str = include_str!("../../ui/packer.html");

#[derive(Clone)]
struct PackerState {
    token: String,
    exe_dir: PathBuf,
    progress: Arc<RwLock<ProgressState>>,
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

fn find_kit_binary(exe_dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = exe_dir.join(name);
    if direct.exists() {
        return Some(direct);
    }
    let in_dist = exe_dir.join("dist").join(name);
    if in_dist.exists() {
        return Some(in_dist);
    }
    None
}

#[derive(Deserialize)]
struct IndexQ {
    token: Option<String>,
}

async fn handle_index(
    State(st): State<Arc<PackerState>>,
    Query(q): Query<IndexQ>,
) -> impl IntoResponse {
    if q.token.as_deref() != Some(st.token.as_str()) {
        return (StatusCode::UNAUTHORIZED, Html("<h1>Unauthorized</h1>".to_string()));
    }
    (StatusCode::OK, Html(PACKER_HTML.replace("__EASY2AGY_TOKEN__", &st.token)))
}

#[derive(Serialize)]
struct BootstrapRes {
    setup_exe_ok: bool,
    app_exe_ok: bool,
    default_output: String,
    local_mihomo: Vec<String>,
}

async fn handle_bootstrap(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<BootstrapRes>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    let setup_name = if cfg!(target_os = "windows") { "Easy2AGY-Setup.exe" } else { "Easy2AGY-Setup" };
    let app_name = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    let out_name = if cfg!(target_os = "windows") { "安装_Antigravity助手.exe" } else { "安装_Antigravity助手" };
    Ok(ok_json(
        BootstrapRes {
            setup_exe_ok: find_kit_binary(&st.exe_dir, setup_name).is_some(),
            app_exe_ok: find_kit_binary(&st.exe_dir, app_name).is_some(),
            default_output: st.exe_dir.join(out_name).display().to_string(),
            local_mihomo: detect_local_mihomo_candidates(),
        },
        None,
    ))
}

async fn handle_progress(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<ProgressState>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    Ok(ok_json(st.progress.read().await.clone(), None))
}

#[derive(Deserialize)]
struct TestSubReq {
    url: String,
}

async fn handle_test_sub(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
    Json(req): Json<TestSubReq>,
) -> Result<Json<ApiResp<SubscriptionFetchResult>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    match test_subscription_url(&req.url).await {
        Ok(r) => {
            let mut msg = format!(
                "格式：{}，共 {} 个节点（{} 个支持 Google Antigravity 的非香港节点）",
                r.format_label, r.node_count_estimate, r.non_hk_estimate
            );
            if let Some(ref u) = r.userinfo {
                msg.push_str(&format!(" · {}", u.summary_cn()));
            }
            if r.non_hk_estimate == 0 {
                msg.push_str(" [提示] 未检测到非香港节点！");
            }
            Ok(ok_json(r, Some(msg)))
        }
        Err(e) => Ok(err_json(e.to_string())),
    }
}

async fn handle_pick_mihomo(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
) -> Result<Json<ApiResp<String>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    match tokio::task::spawn_blocking(pick_mihomo_file_dialog).await.ok().flatten() {
        Some(p) => Ok(ok_json(p.display().to_string(), None)),
        None => Ok(err_json("未选择")),
    }
}

#[derive(Deserialize)]
struct OutReq {
    default_name: Option<String>,
}

async fn handle_pick_output(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
    Json(req): Json<OutReq>,
) -> Result<Json<ApiResp<String>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    let n = req.default_name.unwrap_or_else(|| "安装_Antigravity助手.exe".into());
    match tokio::task::spawn_blocking(move || pick_save_exe_dialog(&n)).await.ok().flatten() {
        Some(p) => Ok(ok_json(p.display().to_string(), None)),
        None => Ok(err_json("未选择")),
    }
}

#[derive(Deserialize)]
struct BuildReq {
    app_title: String,
    greeting: String,
    subscription_url: String,
    backup_subscription_url: Option<String>,
    remote_config_url: Option<String>,
    github_repo: Option<String>,
    routing_mode: RoutingMode,
    embed_mihomo: bool,
    mihomo_source_path: Option<String>,
    output_path: Option<String>,
}

async fn handle_build(
    State(st): State<Arc<PackerState>>,
    headers: HeaderMap,
    Json(req): Json<BuildReq>,
) -> Result<Json<ApiResp<bundle::PackStats>>, StatusCode> {
    check_auth(&headers, &st.token)?;
    if req.subscription_url.trim().is_empty() {
        return Ok(err_json("请先填入 Clash 订阅链接"));
    }

    let setup_name = if cfg!(target_os = "windows") { "Easy2AGY-Setup.exe" } else { "Easy2AGY-Setup" };
    let app_name = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    let Some(setup_exe) = find_kit_binary(&st.exe_dir, setup_name) else {
        return Ok(err_json(format!("找不到同目录下的 {}", setup_name)));
    };
    let Some(app_exe) = find_kit_binary(&st.exe_dir, app_name) else {
        return Ok(err_json(format!("找不到同目录下的 {}", app_name)));
    };

    let mut preset = PresetConfig::default();
    if !req.app_title.trim().is_empty() {
        preset.app_title = req.app_title.trim().to_string();
    }
    if !req.greeting.trim().is_empty() {
        preset.greeting = req.greeting.trim().to_string();
    }
    preset.subscription_url = req.subscription_url.trim().to_string();
    preset.backup_subscription_url = req.backup_subscription_url.filter(|s| !s.trim().is_empty());
    preset.remote_config_url = req.remote_config_url.filter(|s| !s.trim().is_empty());
    preset.github_repo = req
        .github_repo
        .as_deref()
        .and_then(easy2agy::config::normalize_github_repo);
    preset.routing_mode = req.routing_mode;
    preset.created_at = Utc::now();

    let out_exe = req
        .output_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| st.exe_dir.join("安装_Antigravity助手.exe"));

    let tmp_dir = std::env::temp_dir().join(format!("e2agy_pk_{}", rand::random::<u32>()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    set_progress(&st.progress, true, "正在压缩极简日常主程序", "压缩 Easy2AGY.exe...", 20).await;
    let app_zip = tmp_dir.join("app.zip");
    let app_zip_c = app_zip.clone();
    let app_exe_c = app_exe.clone();
    let zip_app_res = tokio::task::spawn_blocking(move || {
        bundle::zip_single_exe(&app_exe_c, "Easy2AGY.exe", &app_zip_c)
    })
    .await
    .map_err(|e| anyhow!(e))
    .and_then(|r| r);
    if let Err(e) = zip_app_res {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        set_progress(&st.progress, false, "", "", 0).await;
        return Ok(err_json(format!("压缩主程序失败：{}", e)));
    }

    let mut mihomo_zip_opt: Option<PathBuf> = None;
    if req.embed_mihomo {
        let mzip = tmp_dir.join("mihomo.zip");
        if let Some(src) = req.mihomo_source_path.filter(|s| !s.trim().is_empty()) {
            let sp = PathBuf::from(src.trim());
            if !sp.exists() {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                set_progress(&st.progress, false, "", "", 0).await;
                return Ok(err_json(format!("找不到内核文件：{}", sp.display())));
            }
            set_progress(&st.progress, true, "正在压缩离线加速内核", "打包 Mihomo 内核...", 55).await;
            let mz = mzip.clone();
            let res = tokio::task::spawn_blocking(move || bundle::zip_single_exe(&sp, "mihomo.exe", &mz))
                .await
                .map_err(|e| anyhow!(e))
                .and_then(|r| r);
            if let Err(e) = res {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                set_progress(&st.progress, false, "", "", 0).await;
                return Ok(err_json(e.to_string()));
            }
            mihomo_zip_opt = Some(mzip);
        } else {
            let dl = tmp_dir.join("mihomo.exe");
            if let Err(e) = download_mihomo_release(&dl, None, st.progress.clone()).await {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                return Ok(err_json(format!("下载官方 Mihomo 失败：{}", e)));
            }
            let mz = mzip.clone();
            let res = tokio::task::spawn_blocking(move || bundle::zip_single_exe(&dl, "mihomo.exe", &mz))
                .await
                .map_err(|e| anyhow!(e))
                .and_then(|r| r);
            if let Err(e) = res {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                set_progress(&st.progress, false, "", "", 0).await;
                return Ok(err_json(e.to_string()));
            }
            mihomo_zip_opt = Some(mzip);
        }
    }

    set_progress(&st.progress, true, "正在合成单文件安装程序", "生成中...", 92).await;
    let out_c = out_exe.clone();
    let pack_res = tokio::task::spawn_blocking(move || {
        bundle::write_packed_installer(
            &setup_exe,
            &out_c,
            &preset,
            Some(&app_zip),
            mihomo_zip_opt.as_deref(),
        )
    })
    .await
    .map_err(|e| anyhow!(e))
    .and_then(|r| r);

    let _ = std::fs::remove_dir_all(&tmp_dir);
    set_progress(&st.progress, false, "", "", 0).await;

    match pack_res {
        Ok(stats) => {
            if let Some(parent) = out_exe.parent() {
                open_folder_in_explorer(parent);
            }
            let mb = stats.total_bytes as f64 / (1024.0 * 1024.0);
            Ok(ok_json(
                stats,
                Some(format!("生成成功！单文件安装包大小 {:.1} MB，可直接发给家人双击安装！", mb)),
            ))
        }
        Err(e) => Ok(err_json(format!("生成失败：{}", e))),
    }
}

fn main() {
    install_panic_hook("Antigravity 打包器");
    let args: Vec<String> = std::env::args().collect();
    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Easy2AGY-Packer.exe"));
    let exe_dir = current_exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    if args.len() > 1 {
        match args[1].as_str() {
            "pack" => {
                attach_parent_console_if_cli();
                if let Err(e) = run_cli_pack(&exe_dir, &args[2..]) {
                    eprintln!("Pack error: {:#}", e);
                    std::process::exit(1);
                }
                return;
            }
            "--headless-smoke" => {
                attach_parent_console_if_cli();
                if let Err(e) = run_headless_smoke(exe_dir) {
                    eprintln!("Packer smoke failed: {:#}", e);
                    std::process::exit(1);
                }
                return;
            }
            _ => {}
        }
    }

    let token: String = rand::thread_rng()
        .sample_iter(&rand::distributions::Alphanumeric)
        .take(32)
        .map(char::from)
        .collect();

    let state = Arc::new(PackerState {
        token: token.clone(),
        exe_dir,
        progress: Arc::new(RwLock::new(ProgressState::default())),
    });

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let port = rt.block_on(start_server(state)).unwrap();
    let url = format!("http://127.0.0.1:{}/?token={}", port, token);

    let sys_dark = easy2agy::win_sys::is_system_dark_mode();
    let event_loop = EventLoop::new();
    let win_icon = WindowIcon::from_rgba(APP_ICON_RGBA.to_vec(), 32, 32).ok();
    let window = WindowBuilder::new()
        .with_title("Easy2AGY 家人专属安装包生成器")
        .with_inner_size(LogicalSize::new(780.0, 760.0))
        .with_min_inner_size(LogicalSize::new(660.0, 620.0))
        .with_theme(Some(if sys_dark { Theme::Dark } else { Theme::Light }))
        .with_window_icon(win_icon)
        .build(&event_loop)
        .unwrap();

    let mut web_context = WebContext::new(Some(webview_data_dir("packer")));
    let wv = match WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color(if sys_dark { (19, 20, 22, 255) } else { (246, 247, 249, 255) })
        .with_url(&url)
        .with_devtools(cfg!(debug_assertions))
        .build(&window)
    {
        Ok(w) => Some(w),
        Err(e) => {
            let _ = std::fs::write(
                std::env::temp_dir().join("easy2agy_packer_fallback.log"),
                format!("WebView2 fallback: {}", e),
            );
            open_url_in_browser(&url);
            window.set_visible(false);
            None
        }
    };

    event_loop.run(move |event, _, cf| {
        *cf = ControlFlow::Wait;
        let _keep = (&wv, &web_context);
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            *cf = ControlFlow::Exit;
        }
    });
}

async fn start_server(state: Arc<PackerState>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/api/packer/bootstrap", get(handle_bootstrap))
        .route("/api/packer/progress", get(handle_progress))
        .route("/api/packer/test-sub", post(handle_test_sub))
        .route("/api/packer/pick-mihomo", post(handle_pick_mihomo))
        .route("/api/packer/pick-output", post(handle_pick_output))
        .route("/api/packer/build", post(handle_build))
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(port)
}

fn run_cli_pack(exe_dir: &Path, args: &[String]) -> Result<()> {
    let mut sub = String::new();
    let mut backup: Option<String> = None;
    let mut remote: Option<String> = None;
    let mut github_repo: Option<String> = None;
    let mut title = "Antigravity AI 助手".to_string();
    let mut out = exe_dir.join("安装_Antigravity助手.exe");
    let mut mihomo_src: Option<PathBuf> = None;
    let mut routing = RoutingMode::RuleSocial;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sub" => { i += 1; sub = args.get(i).cloned().unwrap_or_default(); }
            "--backup-sub" => { i += 1; backup = args.get(i).cloned(); }
            "--remote-config" => { i += 1; remote = args.get(i).cloned(); }
            "--github-repo" => { i += 1; github_repo = args.get(i).cloned(); }
            "--title" => { i += 1; if let Some(v) = args.get(i) { title = v.clone(); } }
            "--out" => { i += 1; if let Some(v) = args.get(i) { out = PathBuf::from(v); } }
            "--embed-mihomo" => { i += 1; if let Some(v) = args.get(i) { mihomo_src = Some(PathBuf::from(v)); } }
            "--global" => { routing = RoutingMode::GlobalOverseas; }
            _ => {}
        }
        i += 1;
    }

    if sub.trim().is_empty() {
        bail!("用法: Easy2AGY-Packer.exe pack --sub <Clash订阅> [--github-repo owner/repo] [--embed-mihomo mihomo.exe] [--out 输出.exe]");
    }

    let setup_exe = find_kit_binary(exe_dir, "Easy2AGY-Setup.exe")
        .ok_or_else(|| anyhow!("找不到 Easy2AGY-Setup.exe"))?;
    let app_exe = find_kit_binary(exe_dir, "Easy2AGY.exe")
        .ok_or_else(|| anyhow!("找不到 Easy2AGY.exe"))?;

    let mut preset = PresetConfig::default();
    preset.app_title = title;
    preset.subscription_url = sub.trim().to_string();
    preset.backup_subscription_url = backup;
    preset.remote_config_url = remote;
    preset.github_repo = github_repo.as_deref().and_then(easy2agy::config::normalize_github_repo);
    preset.routing_mode = routing;

    let tmp_dir = std::env::temp_dir().join(format!("e2agy_clipk_{}", rand::random::<u32>()));
    std::fs::create_dir_all(&tmp_dir)?;
    let app_zip = tmp_dir.join("app.zip");
    bundle::zip_single_exe(&app_exe, "Easy2AGY.exe", &app_zip)?;

    let mzip = tmp_dir.join("mihomo.zip");
    let mzip_opt = if let Some(ms) = mihomo_src {
        bundle::zip_single_exe(&ms, "mihomo.exe", &mzip)?;
        Some(mzip.as_path())
    } else {
        None
    };

    let stats = bundle::write_packed_installer(&setup_exe, &out, &preset, Some(&app_zip), mzip_opt)?;
    let _ = std::fs::remove_dir_all(&tmp_dir);
    println!("{}", serde_json::to_string_pretty(&stats)?);
    Ok(())
}

fn run_headless_smoke(exe_dir: PathBuf) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        let token = "pk_smoke".to_string();
        let st = Arc::new(PackerState {
            token: token.clone(),
            exe_dir,
            progress: Arc::new(RwLock::new(ProgressState::default())),
        });
        let port = start_server(st).await?;
        let client = reqwest::Client::builder().no_proxy().build()?;
        let r401 = client.get(format!("http://127.0.0.1:{}/api/packer/bootstrap", port)).send().await?;
        if r401.status().as_u16() != 401 {
            bail!("Expected 401, got {}", r401.status());
        }
        let r200 = client
            .get(format!("http://127.0.0.1:{}/api/packer/bootstrap", port))
            .header("X-Easy2AGY-Token", token)
            .send()
            .await?;
        let body: serde_json::Value = r200.json().await?;
        if body["ok"].as_bool() != Some(true) {
            bail!("Packer bootstrap failed: {}", body);
        }
        println!(
            "PACKER_SMOKE_OK port={} setup_ok={} app_ok={}",
            port, body["data"]["setup_exe_ok"], body["data"]["app_exe_ok"]
        );
        Ok(())
    })
}
