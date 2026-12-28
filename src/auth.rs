use crate::mihomo::{set_progress, stream_download_to_file, ProgressState};
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::io::Read;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex, RwLock};

const CLI_MANIFEST_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";

#[derive(Debug, Clone, Deserialize)]
struct CliManifest {
    version: String,
    url: String,
    sha512: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AuthStatusInfo {
    pub cli_installed: bool,
    pub cli_path: Option<String>,
    pub signed_in: bool,
    pub account_email: Option<String>,
    pub status_text: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RemoteLoginState {
    /// "idle" | "preparing_cli" | "starting" | "waiting_code" | "verifying" | "success" | "already_signed_in" | "error"
    pub phase: String,
    pub auth_url: Option<String>,
    pub account_email: Option<String>,
    pub message: String,
    pub log_tail: String,
}

pub struct RemoteAuthManager {
    pub state: Arc<RwLock<RemoteLoginState>>,
    child: Arc<Mutex<Option<Child>>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
}

impl RemoteAuthManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(RemoteLoginState {
                phase: "idle".into(),
                ..Default::default()
            })),
            child: Arc::new(Mutex::new(None)),
            stdin: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn get_state(&self) -> RemoteLoginState {
        self.state.read().await.clone()
    }

    pub async fn cancel(&self) {
        if let Some(mut c) = self.child.lock().await.take() {
            let _ = c.kill().await;
            let _ = c.wait().await;
        }
        *self.stdin.lock().await = None;
        let mut s = self.state.write().await;
        s.phase = "idle".into();
        s.auth_url = None;
        s.message = "已取消远程协助登录".into();
    }

    /// Start official `agy login --no-browser` and stream stdout/stderr to capture the OAuth URL.
    pub async fn start_no_browser_login(&self, agy_exe: PathBuf, proxy_port: u16) -> Result<RemoteLoginState> {
        self.cancel().await;

        {
            let mut s = self.state.write().await;
            s.phase = "starting".into();
            s.auth_url = None;
            s.account_email = None;
            s.message = "正在向 Google 请求一次性官方登录链接...".into();
            s.log_tail.clear();
        }

        let mut cmd = tokio::process::Command::new(&agy_exe);
        cmd.args(["login", "--no-browser"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if proxy_port > 0 {
            let proxy_url = format!("http://127.0.0.1:{}", proxy_port);
            cmd.env("HTTP_PROXY", &proxy_url)
                .env("HTTPS_PROXY", &proxy_url)
                .env("ALL_PROXY", &proxy_url)
                .env("http_proxy", &proxy_url)
                .env("https_proxy", &proxy_url)
                .env("NO_PROXY", "localhost,127.0.0.1,::1");
        }
        #[cfg(target_os = "windows")]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("无法启动官方登录组件 {}", agy_exe.display()))?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        *self.stdin.lock().await = stdin;
        *self.child.lock().await = Some(child);

        // Spawn reader tasks for stdout and stderr
        let shared_buf = Arc::new(Mutex::new(String::new()));
        if let Some(out) = stdout {
            spawn_stream_reader(out, self.state.clone(), shared_buf.clone());
        }
        if let Some(err) = stderr {
            spawn_stream_reader(err, self.state.clone(), shared_buf.clone());
        }

        // Background exit watcher
        let child_arc = self.child.clone();
        let state_arc = self.state.clone();
        let agy_for_status = agy_exe.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(350)).await;
                let exited = {
                    let mut guard = child_arc.lock().await;
                    match guard.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(Some(st)) => {
                                *guard = None;
                                Some(st)
                            }
                            Ok(None) => None,
                            Err(_) => {
                                *guard = None;
                                Some(std::process::ExitStatus::default())
                            }
                        },
                        None => return,
                    }
                };

                if let Some(exit_status) = exited {
                    let check = check_auth_status_with_exe(&agy_for_status);
                    let mut s = state_arc.write().await;
                    if check.signed_in {
                        s.phase = if s.phase == "starting" {
                            "already_signed_in".into()
                        } else {
                            "success".into()
                        };
                        s.account_email = check.account_email.clone();
                        s.message = match check.account_email {
                            Some(ref email) => format!(
                                "登录成功！当前账号：{}。现在点「一键启动 Antigravity」就会自动保持登录！",
                                email
                            ),
                            None => "登录成功！现在可以直接打开 Antigravity 使用啦！".into(),
                        };
                    } else if exit_status.success() {
                        s.phase = "success".into();
                        s.message = "登录流程已完成！".into();
                    } else if s.phase != "idle" {
                        s.phase = "error".into();
                        if s.message.is_empty() || s.phase == "verifying" {
                            s.message = "授权验证未通过（可能是授权码填错或已超时），请点「重新生成链接」再试一次。".into();
                        }
                    }
                    return;
                }
            }
        });

        // Wait up to 12 seconds for either an OAuth URL or already-signed-in completion
        for _ in 0..48 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let snap = self.state.read().await.clone();
            if snap.auth_url.is_some()
                || snap.phase == "already_signed_in"
                || snap.phase == "success"
                || snap.phase == "error"
            {
                return Ok(snap);
            }
        }

        Ok(self.state.read().await.clone())
    }

    /// Feed the authorization code (or interactive reply) to `agy login --no-browser` stdin.
    pub async fn submit_code(&self, code: &str) -> Result<RemoteLoginState> {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            bail!("请先粘贴家人发回来的授权码");
        }

        {
            let mut guard = self.stdin.lock().await;
            let Some(stdin) = guard.as_mut() else {
                bail!("登录会话已结束，请先点击「重新获取登录链接」");
            };
            stdin
                .write_all(format!("{}\r\n", trimmed).as_bytes())
                .await
                .context("发送授权码失败")?;
            let _ = stdin.flush().await;
        }

        {
            let mut s = self.state.write().await;
            s.phase = "verifying".into();
            s.message = "正在向 Google 验证授权码并写入本机安全凭据，请稍候...".into();
        }

        // Wait up to 15 seconds for completion
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let snap = self.state.read().await.clone();
            if snap.phase == "success"
                || snap.phase == "already_signed_in"
                || snap.phase == "error"
            {
                return Ok(snap);
            }
        }

        Ok(self.state.read().await.clone())
    }
}

fn spawn_stream_reader<R>(
    mut reader: R,
    state: Arc<RwLock<RemoteLoginState>>,
    shared_buf: Arc<Mutex<String>>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let url_re = Regex::new(r#"https://[^\s"'<>)\]]+"#).unwrap();
        let email_re = Regex::new(r#"([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})"#).unwrap();
        let mut chunk = [0u8; 2048];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let piece = strip_ansi(&String::from_utf8_lossy(&chunk[..n]));
                    let full_text = {
                        let mut b = shared_buf.lock().await;
                        b.push_str(&piece);
                        if b.len() > 16384 {
                            let keep = b.len() - 8192;
                            *b = b[keep..].to_string();
                        }
                        b.clone()
                    };

                    let mut s = state.write().await;
                    s.log_tail = full_text
                        .lines()
                        .rev()
                        .take(8)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join("\n");

                    if let Some(m) = email_re.find(&full_text) {
                        s.account_email = Some(m.as_str().to_string());
                    }

                    // Prefer Google OAuth URL over generic links
                    let mut best_url: Option<String> = None;
                    for m in url_re.find_iter(&full_text) {
                        let u = m.as_str().trim_end_matches(|c| matches!(c, '.' | ',' | ';'));
                        if u.contains("accounts.google.com") || u.contains("oauth") {
                            best_url = Some(u.to_string());
                            break;
                        } else if best_url.is_none() {
                            best_url = Some(u.to_string());
                        }
                    }

                    if let Some(u) = best_url {
                        if s.auth_url.is_none() {
                            s.auth_url = Some(u);
                            s.phase = "waiting_code".into();
                            s.message = "登录链接已生成！点「复制链接发给家人」，等家人把授权码发回后粘贴在下方即可。".into();
                        }
                    }

                    let lower = full_text.to_ascii_lowercase();
                    if lower.contains("already signed in") {
                        s.phase = "already_signed_in".into();
                        s.message = "本机已经登录过 Google 账号啦！无需重复登录。".into();
                    }
                }
                Err(_) => break,
            }
        }
    });
}

/// Strip ANSI escape codes from CLI terminal output.
pub fn strip_ansi(input: &str) -> String {
    let re = Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07").unwrap();
    re.replace_all(input, "").to_string()
}

pub fn find_agy_cli(install_dir: &Path) -> Option<PathBuf> {
    let bin_name = if cfg!(target_os = "windows") { "agy.exe" } else { "agy" };
    let candidates = [
        install_dir.join("core").join(bin_name),
        dirs::data_local_dir()
            .map(|d| d.join("agy").join("bin").join(bin_name))
            .unwrap_or_default(),
        dirs::home_dir()
            .map(|d| d.join(".local").join("bin").join(bin_name))
            .unwrap_or_default(),
    ];
    for c in candidates {
        if !c.as_os_str().is_empty() && c.exists() {
            return Some(c);
        }
    }
    let finder = if cfg!(target_os = "windows") { "where.exe" } else { "which" };
    let mut cmd = Command::new(finder);
    cmd.arg(bin_name);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            if let Some(line) = String::from_utf8_lossy(&out.stdout).lines().next() {
                let p = PathBuf::from(line.trim());
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Check current unified Antigravity sign-in status via official `agy login --status`,
/// falling back cleanly to detecting an initialized Antigravity desktop profile so desktop users never see a false "未登录".
pub fn check_auth_status(install_dir: &Path) -> AuthStatusInfo {
    if let Some(exe) = find_agy_cli(install_dir) {
        return check_auth_status_with_exe(&exe);
    }
    let desktop_profile_exists = dirs::home_dir()
        .map(|h| h.join(".gemini").join("antigravity").exists())
        .unwrap_or(false)
        || dirs::config_dir()
            .map(|c| c.join("Antigravity").join("User").exists())
            .unwrap_or(false);

    if desktop_profile_exists {
        AuthStatusInfo {
            cli_installed: false,
            cli_path: None,
            signed_in: true,
            account_email: None,
            status_text: "桌面端已配置（可在客户端内管理账号）".into(),
        }
    } else {
        AuthStatusInfo {
            cli_installed: false,
            cli_path: None,
            signed_in: false,
            account_email: None,
            status_text: "首次打开客户端时通过浏览器登录即可".into(),
        }
    }
}

pub fn check_auth_status_with_exe(exe: &Path) -> AuthStatusInfo {
    let mut cmd = Command::new(exe);
    cmd.args(["login", "--status"]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output();

    match out {
        Ok(o) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let clean = strip_ansi(&combined).trim().to_string();
            let email_re =
                Regex::new(r#"([A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,})"#).unwrap();
            let email = email_re.find(&clean).map(|m| m.as_str().to_string());
            let signed_in = o.status.success();
            let status_text = if signed_in {
                match &email {
                    Some(e) => format!("已登录：{}", e),
                    None => "已登录 Google 账号".into(),
                }
            } else {
                "尚未登录 Google 账号".into()
            };
            AuthStatusInfo {
                cli_installed: true,
                cli_path: Some(exe.display().to_string()),
                signed_in,
                account_email: email,
                status_text,
            }
        }
        Err(_) => AuthStatusInfo {
            cli_installed: true,
            cli_path: Some(exe.display().to_string()),
            signed_in: false,
            account_email: None,
            status_text: "无法查询登录状态".into(),
        },
    }
}

/// Download official `agy.exe` CLI binary with SHA-512 verification.
/// Tries through local proxy first when running, falling back to direct connection if proxy is unavailable.
pub async fn ensure_agy_cli(
    install_dir: &Path,
    proxy_port: Option<u16>,
    progress: Arc<RwLock<ProgressState>>,
) -> Result<PathBuf> {
    if let Some(existing) = find_agy_cli(install_dir) {
        return Ok(existing);
    }

    let platform = match (cfg!(target_os = "macos"), cfg!(target_arch = "aarch64")) {
        (true, true) => "darwin_arm64",
        (true, false) => "darwin_amd64",
        (false, true) => "windows_arm64",
        (false, false) => "windows_amd64",
    };
    let bin_name = if cfg!(target_os = "windows") { "agy.exe" } else { "agy" };

    set_progress(
        &progress,
        true,
        "正在准备随身助手内核",
        "首次启用需要下载官方随身助手内核（约 320 MB，仅需一次）...",
        5,
    )
    .await;

    let mut proxy_attempts: Vec<Option<u16>> = Vec::new();
    if let Some(p) = proxy_port {
        proxy_attempts.push(Some(p));
    }
    proxy_attempts.push(None);

    let manifest_url = format!("{}/{}.json", CLI_MANIFEST_BASE, platform);
    let mut chosen_client: Option<reqwest::Client> = None;
    let mut manifest_opt: Option<CliManifest> = None;
    let mut last_err = anyhow!("获取官方 agy 组件清单失败");

    for p_opt in proxy_attempts {
        let mut b = reqwest::Client::builder()
            .user_agent("Easy2AGY/3.0")
            .timeout(Duration::from_secs(600));
        if let Some(p) = p_opt {
            if let Ok(pr) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p)) {
                b = b.proxy(pr);
            }
        } else {
            b = b.no_proxy();
        }
        let Ok(c) = b.build() else { continue; };
        match c
            .get(&manifest_url)
            .timeout(Duration::from_secs(20))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.json::<CliManifest>().await {
                Ok(m) => {
                    chosen_client = Some(c);
                    manifest_opt = Some(m);
                    break;
                }
                Err(e) => last_err = anyhow!("解析官方 agy 清单失败: {}", e),
            },
            Ok(resp) => last_err = anyhow!("官方清单返回 HTTP {}", resp.status()),
            Err(e) => last_err = anyhow!("连接官方服务器失败: {}", e),
        }
    }

    let (client, manifest) = match (chosen_client, manifest_opt) {
        (Some(c), Some(m)) => (c, m),
        _ => {
            set_progress(&progress, false, "", "", 0).await;
            return Err(last_err.context("获取官方 agy 组件清单失败，请确认网络或切换线路后重试"));
        }
    };

    let core_dir = install_dir.join("core");
    std::fs::create_dir_all(&core_dir)?;
    let target = core_dir.join(bin_name);
    let part = core_dir.join(format!("{}.part", bin_name));

    if let Err(e) = stream_download_to_file(
        &client,
        &manifest.url,
        &part,
        &progress,
        &format!("正在下载官方内部 AGY 引擎 v{}", manifest.version),
        10,
        88,
    )
    .await
    {
        set_progress(&progress, false, "", "", 0).await;
        return Err(e.context("下载官方 AGY 组件失败，请换一条更快线路后重试"));
    }

    set_progress(
        &progress,
        true,
        "正在校验官方文件完整性",
        "SHA-512 安全校验中...",
        92,
    )
    .await;

    let part_clone = part.clone();
    let actual_hash = tokio::task::spawn_blocking(move || compute_sha512_hex(&part_clone))
        .await
        .map_err(|e| anyhow!(e))??;

    if !actual_hash.eq_ignore_ascii_case(manifest.sha512.trim()) {
        let _ = std::fs::remove_file(&part);
        set_progress(&progress, false, "", "", 0).await;
        bail!("官方组件校验和不一致，文件可能下载不完整，请重试。");
    }

    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::rename(&part, &target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
    }
    set_progress(&progress, false, "官方内部 AGY 引擎已就绪", "", 100).await;
    Ok(target)
}

/// Start normal local browser login via official `agy login` (if CLI present).
pub fn launch_cli_browser_login(agy_exe: &Path, proxy_port: u16) -> Result<()> {
    let mut cmd = Command::new(agy_exe);
    cmd.arg("login");
    if proxy_port > 0 {
        let proxy_url = format!("http://127.0.0.1:{}", proxy_port);
        cmd.env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("https_proxy", &proxy_url)
            .env("NO_PROXY", "localhost,127.0.0.1,::1");
    }
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().context("无法拉起浏览器登录")?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgyAssistPlan {
    #[serde(default)]
    pub actions: Vec<serde_json::Value>,
    #[serde(default)]
    pub reply: String,
    #[serde(default)]
    pub quota_limited: bool,
    #[serde(default)]
    pub membership_expired: bool,
    #[serde(default)]
    pub auth_required: bool,
}

/// Detect quota exhaustion and membership/plan expiration signals from CLI/service text.
pub fn detect_quota_or_membership_signal(combined_low: &str) -> (bool, bool) {
    let membership_expired = combined_low.contains("subscription expired")
        || combined_low.contains("subscription inactive")
        || combined_low.contains("membership expired")
        || combined_low.contains("membership ended")
        || combined_low.contains("no active subscription")
        || combined_low.contains("no active plan")
        || combined_low.contains("plan expired")
        || combined_low.contains("plan downgraded")
        || combined_low.contains("entitlement expired")
        || combined_low.contains("会员过期")
        || combined_low.contains("会员已过期")
        || combined_low.contains("会员失效")
        || combined_low.contains("权益失效");
    let quota_limited = combined_low.contains("quota exceeded")
        || combined_low.contains("quota limit")
        || combined_low.contains("quota exhausted")
        || combined_low.contains("out of quota")
        || combined_low.contains("insufficient quota")
        || combined_low.contains("resource_exhausted")
        || combined_low.contains("rate_limit_exceeded")
        || combined_low.contains("rate limit exceeded")
        || combined_low.contains("usage limit reached")
        || combined_low.contains("reached your limit")
        || combined_low.contains("insufficient credits")
        || combined_low.contains("credits exhausted")
        || combined_low.contains("额度不足")
        || combined_low.contains("额度已达上限")
        || combined_low.contains("额度已用完")
        || combined_low.contains("额度耗尽");
    (quota_limited, membership_expired)
}

/// Parse a structured JSON action plan from `agy -p` output (handles raw JSON, markdown fences,
/// or plain prose fallback when no JSON block was produced).
pub fn parse_agy_assist_plan(raw_output: &str) -> AgyAssistPlan {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        return AgyAssistPlan::default();
    }

    // 1. Direct JSON object
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(plan) = value_to_assist_plan(&v) {
            return plan;
        }
    }

    // 2. Markdown ```json ... ``` fenced block
    if let Some(start) = trimmed.find("```") {
        let after_ticks = &trimmed[start + 3..];
        let body_start = after_ticks.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after_ticks[body_start..];
        if let Some(end) = body.find("```") {
            let candidate = body[..end].trim();
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate) {
                if let Some(plan) = value_to_assist_plan(&v) {
                    return plan;
                }
            }
        }
    }

    // 3. First `{` .. last `}` slice
    if let (Some(first), Some(last)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if last > first {
            let candidate = &trimmed[first..=last];
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate) {
                if let Some(plan) = value_to_assist_plan(&v) {
                    return plan;
                }
            }
        }
    }

    // 4. Plain conversational reply (no actions)
    AgyAssistPlan {
        actions: Vec::new(),
        reply: trimmed.to_string(),
        quota_limited: false,
        membership_expired: false,
        auth_required: false,
    }
}

fn value_to_assist_plan(v: &serde_json::Value) -> Option<AgyAssistPlan> {
    let obj = v.as_object()?;
    if !obj.contains_key("actions") && !obj.contains_key("reply") {
        return None;
    }
    let actions = obj
        .get("actions")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    let reply = obj
        .get("reply")
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Some(AgyAssistPlan {
        actions,
        reply,
        quota_limited: false,
        membership_expired: false,
        auth_required: false,
    })
}

/// Ask local `agy` CLI (`agy -p ... --output-format text --disable-slash-commands --effort low`)
/// to produce a structured JSON action plan (`{ "actions": [...], "reply": "..." }`).
/// NEVER lets headless `agy` hang waiting for interactive shell/curl tool approval:
/// Easy2AGY's Rust backend executes every returned action directly inside the app!
pub async fn query_internal_agy_plan(
    agy_exe: &Path,
    workspace_dir: &Path,
    proxy_port: Option<u16>,
    live_state_summary: &str,
    user_text: &str,
) -> Result<AgyAssistPlan> {
    let prompt = format!(
        "你是 Easy2AGY 家庭助手内置的 Antigravity 控制大脑。请用通俗亲切的简体中文帮助家庭用户操控软件、Antigravity 桌面端或外部软件并解答疑问。\n\
        【硬性规则】\n\
        1. 严禁调用任何终端/Shell/文件/网络工具！只输出一行严格 JSON：{{\"actions\":[...],\"reply\":\"简短中文答复\"}}。\n\
        2. 绝不擅自输出 window.open_gemini / open_gemini，除非用户明确说出 Gemini / 杰米尼 / 侧窗 / 定时任务。\n\
        3. 如果只是普通问答，输出 {{\"actions\":[],\"reply\":\"你的回答\"}}；如需操作，把动作按顺序放入 actions 数组（支持多动作连发，优先使用 {{\"op\":\"domain.method\",\"params\":{{...}}}} 格式）。\n\
        4. 只要用户希望打开 Antigravity 或在 Antigravity 中完成后续任务（如写代码、写文档、分析项目/资料，或提到「打开 agy / 用 agy / 让 Antigravity / 交给 agy」），必须输出 {{\"op\":\"agy.ask\",\"params\":{{\"prompt\":\"具体任务指令\",\"submit\":true}}}}（有文件路径时使用 agy.send_files），不要仅做文字回答。\n\
        5. 操作其他外部桌面软件时，优先使用 cu.*（UIA 元素定位点击 + 虚拟输入 + 视觉截图坐标辅助）。\n\
        【当前软件与桌面实时状态】\n\
        {state}\n\
        【全部可用工程接口与 Computer-Use 动作】\n\
        {catalog}\n\n\
        用户需求：{user}",
        state = live_state_summary,
        catalog = crate::engineering::compact_prompt_catalog(),
        user = user_text
    );

    let mut cmd = tokio::process::Command::new(agy_exe);
    cmd.args([
        "-p",
        &prompt,
        "--output-format",
        "text",
        "--disable-slash-commands",
        "--effort",
        "low",
        "--print-timeout",
        "40s",
    ]);
    if let Some(pid) = crate::antigravity::family_project_cli_arg() {
        cmd.args(["--project", pid]);
    }
    cmd.current_dir(workspace_dir)
    .env("NO_PROXY", "localhost,127.0.0.1,::1")
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);

    if let Some(p) = proxy_port {
        let proxy_url = format!("http://127.0.0.1:{}", p);
        cmd.env("HTTP_PROXY", &proxy_url)
            .env("HTTPS_PROXY", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("https_proxy", &proxy_url);
    }

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(52), cmd.output())
        .await
        .map_err(|_| anyhow!("内部 Antigravity 响应超时（超过 52 秒），请稍后重试或检查线路"))?
        .context("无法调用内部 agy 组件")?;

    let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout)).trim().to_string();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr)).trim().to_string();
    let combined_low = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();

    let (quota_limited, membership_expired) = detect_quota_or_membership_signal(&combined_low);
    let auth_required = !output.status.success()
        && (combined_low.contains("not signed in")
            || combined_low.contains("unauthenticated")
            || combined_low.contains("please login")
            || combined_low.contains("agy login")
            || combined_low.contains("authenticate"));

    if auth_required {
        return Ok(AgyAssistPlan {
            actions: Vec::new(),
            reply: "内部 AGY 组件尚未完成账号授权，请点击下方「一键连接内部 AGY」用浏览器登录一次即可。".into(),
            quota_limited: false,
            membership_expired: false,
            auth_required: true,
        });
    }

    if (quota_limited || membership_expired) && stdout.is_empty() {
        return Ok(AgyAssistPlan {
            actions: Vec::new(),
            reply: if membership_expired {
                "检测到当前账号会员权益已失效或到期，可直接点击下方按钮用当前账号发邮件给 quiverken1@gmail.com 处理。".into()
            } else {
                "Antigravity 当前周期额度已达上限，可稍后再试、切换 Gemini，或直接发邮件给 quiverken1@gmail.com 反馈。".into()
            },
            quota_limited,
            membership_expired,
            auth_required: false,
        });
    }

    if !stdout.is_empty() {
        let mut plan = parse_agy_assist_plan(&stdout);
        plan.quota_limited = quota_limited;
        plan.membership_expired = membership_expired;
        Ok(plan)
    } else if !stderr.is_empty() {
        bail!(
            "随身助手暂时未能响应：{}",
            stderr.lines().take(2).collect::<Vec<_>>().join(" ")
        )
    } else {
        bail!("随身助手暂时未返回内容（状态 {:?}）", output.status.code())
    }
}

fn compute_sha512_hex(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_cleans_escape_codes() {
        let raw = "\x1b[32mSigned in\x1b[0m as user@gmail.com";
        assert_eq!(strip_ansi(raw), "Signed in as user@gmail.com");
    }

    #[test]
    fn sha512_matches_known_vector() {
        let p = std::env::temp_dir().join(format!("e2agy_sha_{}.bin", rand::random::<u32>()));
        std::fs::write(&p, b"abc").unwrap();
        let h = compute_sha512_hex(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(
            h,
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn parse_agy_assist_plan_handles_raw_fenced_and_prose() {
        let raw = r#"{"actions":[{"type":"open_translate","text":"hello"},{"type":"ui_control","theme":"light"}],"reply":"已打开翻译并切换浅色主题"}"#;
        let p1 = parse_agy_assist_plan(raw);
        assert_eq!(p1.actions.len(), 2);
        assert_eq!(p1.reply, "已打开翻译并切换浅色主题");

        let fenced = "好的：\n```json\n{\"actions\":[{\"type\":\"proxy_heal\"}],\"reply\":\"已换线\"}\n```";
        let p2 = parse_agy_assist_plan(fenced);
        assert_eq!(p2.actions.len(), 1);
        assert_eq!(p2.actions[0]["type"], "proxy_heal");
        assert_eq!(p2.reply, "已换线");

        let prose = "NotebookLM 可以帮你把 PDF 转成中文播客和复习笔记。";
        let p3 = parse_agy_assist_plan(prose);
        assert!(p3.actions.is_empty());
        assert_eq!(p3.reply, prose);
    }

    #[test]
    fn detect_quota_and_membership_signals_accurately() {
        assert_eq!(detect_quota_or_membership_signal("error: resource_exhausted"), (true, false));
        assert_eq!(detect_quota_or_membership_signal("error: quota exceeded for model"), (true, false));
        assert_eq!(detect_quota_or_membership_signal("your subscription expired today"), (false, true));
        assert_eq!(detect_quota_or_membership_signal("额度不足且会员已过期"), (true, true));
        assert_eq!(detect_quota_or_membership_signal("all good"), (false, false));
        // Benign mentions of "quota" in normal replies or JSON schemas must NOT false-trigger
        assert_eq!(detect_quota_or_membership_signal("{\"quota_limited\": false, \"reply\": \"what is quota?\"}"), (false, false));
    }
}
