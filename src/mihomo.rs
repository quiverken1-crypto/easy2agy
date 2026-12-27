use crate::bundle;
use crate::config::{
    PresetConfig, RoutingMode, SubscriptionUserInfo, DEFAULT_EXCLUDE_REGIONS_REGEX,
    INFO_NODE_EXCLUDE_REGEX,
};
#[cfg(target_os = "windows")]
use crate::win_sys::{ProcessJob, CREATE_NO_WINDOW};
#[cfg(not(target_os = "windows"))]
use crate::win_sys::ProcessJob;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use futures_util::StreamExt;
use rand::Rng;
use serde::Serialize;
use std::collections::HashMap;
use std::net::TcpListener;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const FALLBACK_MIHOMO_VERSION: &str = "v1.19.35";
const GITHUB_MIRRORS: &[&str] = &[
    "",
    "https://ghfast.top/",
    "https://gh-proxy.com/",
    "https://mirror.ghproxy.com/",
];

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProgressState {
    pub active: bool,
    pub stage: String,
    pub detail: String,
    pub percent: u8,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProxyNodeInfo {
    pub name: String,
    pub node_type: String,
    pub delay_ms: Option<u64>,
    pub region_supported: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct MihomoRuntimeStatus {
    pub running: bool,
    pub mihomo_version: Option<String>,
    pub mixed_port: u16,
    pub api_port: u16,
    pub current_group_mode: String,
    pub active_node: Option<String>,
    pub active_delay_ms: Option<u64>,
    pub eligible_node_count: usize,
    pub total_node_count: usize,
    pub only_blocked_regions: bool,
    pub nodes: Vec<ProxyNodeInfo>,
    pub last_error: Option<String>,
}

pub struct MihomoManager {
    pub install_dir: PathBuf,
    pub mixed_port: u16,
    pub api_port: u16,
    pub api_secret: String,
    child: Option<Child>,
    job: Option<ProcessJob>,
    ctrl_client: reqwest::Client,
    pub mihomo_version: Option<String>,
    last_delays: HashMap<String, u64>,
}

impl MihomoManager {
    pub fn new(install_dir: PathBuf) -> Self {
        let mixed_port = pick_free_port(17890, 17940).unwrap_or(17890);
        let api_port = pick_free_port(mixed_port + 1, 17990).unwrap_or(17899);
        let api_secret: String = rand::thread_rng()
            .sample_iter(&rand::distributions::Alphanumeric)
            .take(24)
            .map(char::from)
            .collect();
        let ctrl_client = reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(2)
            .timeout(Duration::from_secs(6))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            install_dir,
            mixed_port,
            api_port,
            api_secret,
            child: None,
            job: None,
            ctrl_client,
            mihomo_version: None,
            last_delays: HashMap::new(),
        }
    }

    pub fn core_exe_path(&self) -> PathBuf {
        let bin_name = if cfg!(target_os = "windows") {
            "mihomo.exe"
        } else {
            "mihomo"
        };
        self.install_dir.join("core").join(bin_name)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.install_dir.join("data")
    }

    pub fn provider_path(&self) -> PathBuf {
        self.data_dir().join("provider.yaml")
    }

    pub fn config_path(&self) -> PathBuf {
        self.data_dir().join("config.yaml")
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.job = None;
    }

    /// Ensure `mihomo.exe` exists in `<install_dir>\core\mihomo.exe`:
    /// 1) Existing file
    /// 2) Embedded in EXE trailer or sidecar `mihomo.zip` / `mihomo.exe`
    /// 3) Download official `MetaCubeX/mihomo` release (compatible amd64/arm64) via direct + mirrors
    pub async fn ensure_binary(
        &self,
        current_exe: &Path,
        progress: Arc<RwLock<ProgressState>>,
    ) -> Result<PathBuf> {
        let target = self.core_exe_path();
        if target.exists() && verify_mihomo_exe(&target).is_ok() {
            return Ok(target);
        }

        let core_dir = target.parent().unwrap();
        std::fs::create_dir_all(core_dir)?;

        // Tier 2a: Sidecar mihomo.exe next to launcher
        if let Some(exe_dir) = current_exe.parent() {
            let sidecar_exe = exe_dir.join("mihomo.exe");
            if sidecar_exe.exists() {
                set_progress(&progress, true, "正在准备加速内核", "复制随包附带的加速内核...", 35).await;
                std::fs::copy(&sidecar_exe, &target)?;
                if verify_mihomo_exe(&target).is_ok() {
                    return Ok(target);
                }
            }
            let sidecar_zip = exe_dir.join("mihomo.zip");
            if sidecar_zip.exists() {
                set_progress(&progress, true, "正在准备加速内核", "解压随包附带的加速内核...", 35).await;
                extract_mihomo_from_zip(&sidecar_zip, &target)?;
                if verify_mihomo_exe(&target).is_ok() {
                    return Ok(target);
                }
            }
        }

        // Tier 2b: Embedded mihomo zip inside the EXE trailer!
        let tmp_zip = core_dir.join("mihomo_embedded.zip");
        if bundle::extract_embedded_mihomo_zip(current_exe, &tmp_zip).unwrap_or(false) {
            set_progress(&progress, true, "正在准备加速内核", "正在释放内置离线加速内核（无需联网）...", 40).await;
            let res = extract_mihomo_from_zip(&tmp_zip, &target);
            let _ = std::fs::remove_file(&tmp_zip);
            if res.is_ok() && verify_mihomo_exe(&target).is_ok() {
                return Ok(target);
            }
        }

        // Tier 3: Online download from official MetaCubeX/mihomo release (with China mirror fallback)
        download_mihomo_release(&target, None, progress).await?;
        Ok(target)
    }

    /// Generate smart zero-GeoDB `config.yaml` tailored for Antigravity + family use.
    pub fn write_config(&self, preset: &PresetConfig, routing_mode: RoutingMode) -> Result<PathBuf> {
        std::fs::create_dir_all(self.data_dir())?;
        let yaml = render_mihomo_config(
            self.mixed_port,
            self.api_port,
            &self.api_secret,
            preset,
            routing_mode,
        );
        let path = self.config_path();
        std::fs::write(&path, yaml)?;
        Ok(path)
    }

    /// Start Mihomo child process attached to Windows Job Object and wait until controller API responds.
    pub async fn start(&mut self, preset: &PresetConfig, routing_mode: RoutingMode) -> Result<()> {
        self.stop();

        let exe = self.core_exe_path();
        if !exe.exists() {
            bail!("未找到加速内核 mihomo.exe，请先执行初始化或点击一键修复。");
        }
        if !self.provider_path().exists() {
            bail!("未找到 Clash 订阅节点缓存，请先更新订阅。");
        }

        // Refresh ports if currently occupied
        if TcpListener::bind(("127.0.0.1", self.mixed_port)).is_err() {
            self.mixed_port = pick_free_port(17890, 17940).context("没有可用的本地代理端口")?;
        }
        if TcpListener::bind(("127.0.0.1", self.api_port)).is_err() {
            self.api_port = pick_free_port(self.mixed_port + 1, 17990).context("没有可用的本地控制端口")?;
        }

        self.write_config(preset, routing_mode)?;

        let log_path = self.data_dir().join("mihomo.log");
        let log_file = std::fs::File::create(&log_path)?;
        let log_err = log_file.try_clone()?;

        let mut cmd = Command::new(&exe);
        cmd.args([
            "-d",
            &self.data_dir().display().to_string(),
            "-f",
            &self.config_path().display().to_string(),
        ])
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));
        #[cfg(target_os = "windows")]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd
            .spawn()
            .with_context(|| {
                "无法启动加速内核（可能被系统安全软件拦截，请将本程序目录加入信任区）。"
            })?;

        let job = ProcessJob::new().ok();
        if let Some(ref j) = job {
            let _ = j.assign_child(&child);
        }
        self.child = Some(child);
        self.job = job;

        // Wait up to 10s for Mihomo External Controller API to become ready
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        let url = format!("http://127.0.0.1:{}/version", self.api_port);
        for _ in 0..80 {
            if !self.is_running() {
                let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
                let short_tail: String = tail.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
                bail!("加速内核启动后意外退出（可能是订阅格式异常）：{}", short_tail);
            }
            if let Ok(resp) = client
                .get(&url)
                .header("Authorization", format!("Bearer {}", self.api_secret))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        self.mihomo_version = v.get("version").and_then(|x| x.as_str()).map(String::from);
                    }
                    return Ok(());
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        bail!("加速内核启动超时，请点击「一键体检与修复」查看详情。");
    }

    fn controller_client(&self) -> Result<reqwest::Client> {
        Ok(self.ctrl_client.clone())
    }

    /// Hot-reload Mihomo config after updating subscription or routing mode.
    pub async fn reload(&self, preset: &PresetConfig, routing_mode: RoutingMode) -> Result<()> {
        let cfg = self.write_config(preset, routing_mode)?;
        let client = self.controller_client()?;
        let url = format!("http://127.0.0.1:{}/configs?force=true", self.api_port);
        let resp = client
            .put(&url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .json(&serde_json::json!({ "path": cfg.display().to_string() }))
            .send()
            .await
            .context("热重载代理配置失败")?;
        if !resp.status().is_success() {
            bail!("代理内核重载返回错误: {}", resp.status());
        }
        Ok(())
    }

    /// Query live proxy groups, active node, delays, and detect if all nodes are in blocked regions.
    pub async fn query_status(&mut self) -> MihomoRuntimeStatus {
        let running = self.is_running();
        let mut status = MihomoRuntimeStatus {
            running,
            mihomo_version: self.mihomo_version.clone(),
            mixed_port: self.mixed_port,
            api_port: self.api_port,
            ..Default::default()
        };
        if !running {
            return status;
        }

        let Ok(client) = self.controller_client() else {
            return status;
        };
        let url = format!("http://127.0.0.1:{}/proxies", self.api_port);
        let resp = match client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                status.last_error = Some(format!("无法连接加速内核控制接口: {}", e));
                return status;
            }
        };
        let Ok(body) = resp.json::<serde_json::Value>().await else {
            status.last_error = Some("解析节点状态失败".to_string());
            return status;
        };
        let Some(proxies) = body.get("proxies").and_then(|p| p.as_object()) else {
            return status;
        };

        // In Mihomo (Clash Meta), individual nodes loaded via `proxy-providers` are returned
        // by `/providers/proxies`, NOT as top-level keys of `/proxies`!
        let mut provider_nodes: HashMap<String, serde_json::Value> = HashMap::new();
        let prov_url = format!("http://127.0.0.1:{}/providers/proxies", self.api_port);
        if let Ok(pr) = client
            .get(&prov_url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .send()
            .await
        {
            if let Ok(pbody) = pr.json::<serde_json::Value>().await {
                if let Some(provs) = pbody.get("providers").and_then(|v| v.as_object()) {
                    for (_pname, pval) in provs {
                        if let Some(arr) = pval.get("proxies").and_then(|v| v.as_array()) {
                            for item in arr {
                                if let Some(n) = item.get("name").and_then(|v| v.as_str()) {
                                    provider_nodes.insert(n.to_string(), item.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        let ai_select = proxies.get("AI-Select");
        let ai_auto = proxies.get("AI-Auto");
        let ai_all = proxies.get("AI-All");

        let eligible_names: Vec<String> = ai_auto
            .and_then(|g| g.get("all"))
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .filter(|n| n != "DIRECT" && n != "REJECT" && n != "COMPATIBLE")
                    .collect()
            })
            .unwrap_or_default();

        let all_names: Vec<String> = ai_all
            .and_then(|g| g.get("all"))
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .filter(|n| n != "DIRECT" && n != "REJECT" && n != "COMPATIBLE")
                    .collect()
            })
            .unwrap_or_default();

        status.eligible_node_count = eligible_names.len();
        status.total_node_count = all_names.len();
        status.only_blocked_regions = eligible_names.is_empty() && !all_names.is_empty();

        // Auto-fallback AI-Select to AI-All if airport literally has 0 non-HK nodes so user isn't dead offline
        let mut selected = ai_select
            .and_then(|g| g.get("now"))
            .and_then(|v| v.as_str())
            .unwrap_or("AI-Auto")
            .to_string();

        if status.only_blocked_regions && selected == "AI-Auto" {
            let _ = self.select_proxy("AI-Select", "AI-All").await;
            selected = "AI-All".to_string();
        }
        status.current_group_mode = selected.clone();

        // Resolve leaf node recursively (AI-Select -> AI-Auto -> actual node name)
        let mut leaf = selected;
        for _ in 0..4 {
            if let Some(entry) = proxies.get(&leaf) {
                if let Some(now) = entry.get("now").and_then(|v| v.as_str()) {
                    if !now.is_empty() && now != leaf {
                        leaf = now.to_string();
                        continue;
                    }
                }
            }
            break;
        }

        if leaf != "DIRECT" && leaf != "REJECT" && leaf != "COMPATIBLE" && !leaf.is_empty() {
            status.active_node = Some(leaf.clone());
            let entry = provider_nodes.get(&leaf).or_else(|| proxies.get(&leaf));
            status.active_delay_ms = extract_latest_delay(entry)
                .or_else(|| self.last_delays.get(&leaf).copied());
        }

        let eligible_set: std::collections::HashSet<String> =
            eligible_names.iter().cloned().collect();
        // Return ALL non-info nodes (eligible non-HK first, then region-restricted nodes clearly tagged!)
        // so the Clash-style Proxy Panel can show filter tabs and let family inspect everything transparently.
        let mut display_names = eligible_names.clone();
        for n in &all_names {
            if !eligible_set.contains(n) {
                display_names.push(n.clone());
            }
        }

        for name in display_names.into_iter().take(160) {
            let entry = provider_nodes.get(&name).or_else(|| proxies.get(&name));
            let node_type = entry
                .and_then(|e| e.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("Proxy")
                .to_string();
            let delay_ms = extract_latest_delay(entry)
                .or_else(|| self.last_delays.get(&name).copied());
            status.nodes.push(ProxyNodeInfo {
                region_supported: eligible_set.contains(&name),
                name,
                node_type,
                delay_ms,
            });
        }

        status
    }

    /// Run live latency test across ALL nodes in `AI-All` and return updated status with real delays.
    pub async fn test_all_nodes_latency(&mut self) -> Result<MihomoRuntimeStatus> {
        let dummy = Arc::new(RwLock::new(ProgressState::default()));
        self.test_all_nodes_latency_with_progress(dummy).await
    }

    pub async fn test_all_nodes_latency_with_progress(
        &mut self,
        progress: Arc<RwLock<ProgressState>>,
    ) -> Result<MihomoRuntimeStatus> {
        if !self.is_running() {
            bail!("加速引擎尚未启动，请先开启加速。");
        }
        set_progress(&progress, true, "正在测速所有线路节点", "读取节点列表...", 6).await;
        let snapshot = self.query_status().await;
        let node_names: Vec<String> = snapshot.nodes.iter().map(|n| n.name.clone()).collect();
        let total = node_names.len();

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()?;

        self.last_delays.clear();

        if total > 0 {
            let api_port = self.api_port;
            let secret = self.api_secret.clone();
            let mut done = 0usize;
            let mut alive = 0usize;

            for chunk in node_names.chunks(5) {
                let mut futs = Vec::with_capacity(chunk.len());
                for name in chunk {
                    let c = client.clone();
                    let sec = secret.clone();
                    let n = name.clone();
                    futs.push(async move {
                        let url = format!(
                            "http://127.0.0.1:{}/proxies/{}/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=3500",
                            api_port,
                            urlencoding_simple(&n)
                        );
                        let ms = match c
                            .get(&url)
                            .header("Authorization", format!("Bearer {}", sec))
                            .send()
                            .await
                        {
                            Ok(resp) if resp.status().is_success() => resp
                                .json::<serde_json::Value>()
                                .await
                                .ok()
                                .and_then(|v| v["delay"].as_u64())
                                .filter(|d| *d > 0),
                            _ => None,
                        };
                        (n, ms)
                    });
                }

                let results = futures_util::future::join_all(futs).await;
                let mut last_hit = String::new();
                for (name, ms) in results {
                    done += 1;
                    if let Some(d) = ms {
                        alive += 1;
                        self.last_delays.insert(name.clone(), d);
                        last_hit = format!("{} ({}ms)", name, d);
                    }
                }
                let pct = (10 + (done * 80 / total.max(1))).min(90) as u8;
                let detail = if last_hit.is_empty() {
                    format!("已完成 {}/{} 个节点（{} 个可用）", done, total, alive)
                } else {
                    format!("已完成 {}/{} · {}", done, total, last_hit)
                };
                set_progress(&progress, true, "正在测速所有线路节点", &detail, pct).await;
            }
        }

        // Also refresh Mihomo AI-Auto group delay table so automatic selection picks the freshest fastest node
        set_progress(&progress, true, "正在同步自动优选延迟", "更新 AI-Auto 优选组...", 94).await;
        let group_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()?;
        let group_url = format!(
            "http://127.0.0.1:{}/group/AI-Auto/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=4000",
            self.api_port
        );
        if let Ok(resp) = group_client
            .get(&group_url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .send()
            .await
        {
            if let Ok(map) = resp.json::<HashMap<String, u64>>().await {
                for (k, d) in map {
                    if d > 0 {
                        self.last_delays.insert(k, d);
                    }
                }
            }
        }

        let res = self.query_status().await;
        set_progress(&progress, false, "测速完成", "", 100).await;
        Ok(res)
    }

    pub async fn select_proxy(&self, group: &str, target: &str) -> Result<()> {
        let client = self.controller_client()?;
        let url = format!(
            "http://127.0.0.1:{}/proxies/{}",
            self.api_port,
            urlencoding_simple(group)
        );
        let resp = client
            .put(&url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .json(&serde_json::json!({ "name": target }))
            .send()
            .await
            .context("切换节点失败")?;
        if !resp.status().is_success() {
            bail!("切换节点被拒绝: HTTP {}", resp.status());
        }
        Ok(())
    }

    /// Test all eligible non-HK nodes and switch to the fastest available node (preferring a different one than current).
    pub async fn switch_to_next_fast_node(&mut self) -> Result<(String, u64)> {
        let before = self.query_status().await;
        if !before.running {
            bail!("加速服务未运行，请先启动加速。");
        }

        let group = if before.eligible_node_count > 0 {
            "AI-Auto"
        } else if before.total_node_count > 0 {
            "AI-All"
        } else {
            bail!("当前订阅中没有可用节点，请点击更新订阅或检查订阅链接。");
        };

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(12))
            .build()?;

        // Trigger group delay test in Mihomo
        let test_url = format!(
            "http://127.0.0.1:{}/group/{}/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=4500",
            self.api_port, group
        );
        let delays: HashMap<String, u64> = client
            .get(&test_url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .send()
            .await
            .context("测速请求失败")?
            .json()
            .await
            .unwrap_or_default();

        for (k, d) in &delays {
            if *d > 0 {
                self.last_delays.insert(k.clone(), *d);
            }
        }

        let mut ranked: Vec<(String, u64)> = delays
            .into_iter()
            .filter(|(k, d)| *d > 0 && k != "DIRECT" && k != "REJECT" && k != "COMPATIBLE")
            .collect();
        ranked.sort_by_key(|(_, d)| *d);

        if ranked.is_empty() {
            bail!("所有节点测速均超时，可能是本地网络断开或机场节点暂时不可用。");
        }

        // Pick fastest node that isn't the exact current node (if there are >=2 healthy nodes)
        let current_name = before.active_node.as_deref().unwrap_or("");
        let chosen = ranked
            .iter()
            .find(|(name, _)| name != current_name)
            .or_else(|| ranked.first())
            .cloned()
            .unwrap();

        self.select_proxy("AI-Select", &chosen.0).await?;
        Ok(chosen)
    }

    /// Quietly warm up `AI-Auto` node delays right after startup so the Home pill and Proxy panel
    /// immediately show real millisecond latencies without waiting for a manual speedtest.
    pub async fn warm_up_ai_auto_delays(&mut self) -> usize {
        if !self.is_running() {
            return 0;
        }
        let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(7))
            .build()
        else {
            return 0;
        };
        let group_url = format!(
            "http://127.0.0.1:{}/group/AI-Auto/delay?url=https%3A%2F%2Fwww.gstatic.com%2Fgenerate_204&timeout=3500",
            self.api_port
        );
        let mut alive = 0usize;
        if let Ok(resp) = client
            .get(&group_url)
            .header("Authorization", format!("Bearer {}", self.api_secret))
            .send()
            .await
        {
            if let Ok(map) = resp.json::<HashMap<String, u64>>().await {
                for (k, d) in map {
                    if d > 0 {
                        self.last_delays.insert(k, d);
                        alive += 1;
                    }
                }
            }
        }
        alive
    }

    /// Reset selection back to automatic fastest non-HK mode (`AI-Auto`).
    pub async fn reset_to_auto(&self) -> Result<()> {
        self.select_proxy("AI-Select", "AI-Auto").await
    }
}

fn extract_latest_delay(entry: Option<&serde_json::Value>) -> Option<u64> {
    let e = entry?;
    if let Some(d) = e
        .get("history")
        .and_then(|h| h.as_array())
        .and_then(|arr| arr.last())
        .and_then(|x| x.get("delay"))
        .and_then(|v| v.as_u64())
        .filter(|d| *d > 0)
    {
        return Some(d);
    }
    if let Some(extra) = e.get("extra").and_then(|v| v.as_object()) {
        for (_url, info) in extra {
            if let Some(d) = info
                .get("history")
                .and_then(|h| h.as_array())
                .and_then(|arr| arr.last())
                .and_then(|x| x.get("delay"))
                .and_then(|v| v.as_u64())
                .filter(|d| *d > 0)
            {
                return Some(d);
            }
        }
    }
    None
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub fn pick_free_port(start: u16, end: u16) -> Option<u16> {
    for p in start..=end {
        if TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return Some(p);
        }
    }
    None
}

pub fn verify_mihomo_exe(exe: &Path) -> Result<String> {
    let mut cmd = Command::new(exe);
    cmd.arg("-v");
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().context("无法运行 mihomo 内核")?;
    if !out.status.success() {
        bail!("mihomo 内核校验失败");
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(text.lines().next().unwrap_or("Mihomo").to_string())
}

pub fn extract_mihomo_from_zip(zip_path: &Path, dest_exe: &Path) -> Result<()> {
    let file = std::fs::File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(file).context("Mihomo 压缩包损坏")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let low = entry.name().to_ascii_lowercase();
        let matches_bin = if cfg!(target_os = "windows") {
            low.ends_with(".exe")
        } else {
            !entry.is_dir() && (low.contains("mihomo") || !low.contains('.'))
        };
        if matches_bin {
            if let Some(parent) = dest_exe.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let tmp = dest_exe.with_extension("bin.tmp");
            {
                let mut out = std::fs::File::create(&tmp)?;
                std::io::copy(&mut entry, &mut out)?;
            }
            if dest_exe.exists() {
                let _ = std::fs::remove_file(dest_exe);
            }
            std::fs::rename(&tmp, dest_exe)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dest_exe, std::fs::Permissions::from_mode(0o755));
            }
            return Ok(());
        }
    }
    bail!("压缩包中未找到 mihomo 可执行内核");
}

/// Download official `MetaCubeX/mihomo` binary for Windows (x64 compatible / ARM64) or macOS (arm64 / x64).
pub async fn download_mihomo_release(
    dest_exe: &Path,
    proxy_port: Option<u16>,
    progress: Arc<RwLock<ProgressState>>,
) -> Result<String> {
    let (arch_prefix, is_gz) = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            ("mihomo-darwin-arm64", true)
        } else {
            ("mihomo-darwin-amd64-compatible", true)
        }
    } else if cfg!(target_arch = "aarch64") {
        ("mihomo-windows-arm64", false)
    } else {
        ("mihomo-windows-amd64-compatible", false)
    };

    set_progress(&progress, true, "正在下载加速内核", "正在获取官方最新版 Mihomo 地址...", 10).await;

    let mut client_builder = reqwest::Client::builder()
        .user_agent("Easy2AGY/2.0")
        .timeout(Duration::from_secs(60));
    if let Some(port) = proxy_port {
        client_builder = client_builder.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", port))?);
    }
    let client = client_builder.build()?;

    let version = match client
        .get("https://api.github.com/repos/MetaCubeX/mihomo/releases/latest")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()).map(String::from))
            .unwrap_or_else(|| FALLBACK_MIHOMO_VERSION.to_string()),
        _ => FALLBACK_MIHOMO_VERSION.to_string(),
    };

    let ext = if is_gz { "gz" } else { "zip" };
    let raw_url = format!(
        "https://github.com/MetaCubeX/mihomo/releases/download/{}/{}-{}.{}",
        version, arch_prefix, version, ext
    );

    let core_dir = dest_exe.parent().unwrap();
    std::fs::create_dir_all(core_dir)?;
    let tmp_pkg = core_dir.join(format!("mihomo_download.{}.part", ext));

    let mut last_err = anyhow!("未知下载错误");
    let mirrors: Vec<&str> = if proxy_port.is_some() {
        vec![""]
    } else {
        GITHUB_MIRRORS.to_vec()
    };

    for (idx, mirror) in mirrors.iter().enumerate() {
        let url = format!("{}{}", mirror, raw_url);
        let label = if mirror.is_empty() { "官方线路" } else { "国内加速镜像" };
        set_progress(
            &progress,
            true,
            "正在下载加速内核",
            &format!("正在通过{}下载 Mihomo {}（尝试 {}/{}）...", label, version, idx + 1, mirrors.len()),
            15,
        )
        .await;

        match stream_download_to_file(&client, &url, &tmp_pkg, &progress, "正在下载加速内核", 15, 85).await {
            Ok(_) => {
                set_progress(&progress, true, "正在解压加速内核", "校验并解压 Mihomo 内核...", 90).await;
                let ex_res = if is_gz {
                    extract_mihomo_from_gz(&tmp_pkg, dest_exe)
                } else {
                    extract_mihomo_from_zip(&tmp_pkg, dest_exe)
                };
                let _ = std::fs::remove_file(&tmp_pkg);
                if let Err(e) = ex_res {
                    last_err = e;
                    continue;
                }
                verify_mihomo_exe(dest_exe)?;
                set_progress(&progress, false, "加速内核就绪", &format!("Mihomo {} 已安装", version), 100).await;
                return Ok(version);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_pkg);
                last_err = e;
            }
        }
    }

    set_progress(&progress, false, "下载失败", &last_err.to_string(), 0).await;
    Err(anyhow!(
        "下载加速内核失败（网络可能无法访问 GitHub）。建议家人在打包时勾选「内嵌离线加速内核」。详情: {}",
        last_err
    ))
}

fn extract_mihomo_from_gz(gz_path: &Path, dest_exe: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let status = Command::new("gzip")
            .args(["-dc", &gz_path.display().to_string()])
            .stdout(Stdio::from(std::fs::File::create(dest_exe)?))
            .status()?;
        if !status.success() {
            bail!("解压 .gz 内核失败");
        }
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dest_exe, std::fs::Permissions::from_mode(0o755));
        return Ok(());
    }
    #[cfg(not(unix))]
    {
        let _ = (gz_path, dest_exe);
        bail!("Windows 不使用 .gz 内核包")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SubscriptionFetchResult {
    pub node_count_estimate: usize,
    pub non_hk_estimate: usize,
    pub userinfo: Option<SubscriptionUserInfo>,
    pub used_backup: bool,
    pub format_label: String,
}

/// Fetch, validate, and atomically store a Clash subscription to `<install_dir>/data/provider.yaml`.
pub async fn fetch_and_save_subscription(
    primary_url: &str,
    backup_url: Option<&str>,
    dest_path: &Path,
    proxy_port: Option<u16>,
) -> Result<SubscriptionFetchResult> {
    let mut urls: Vec<(&str, bool)> = Vec::new();
    if !primary_url.trim().is_empty() {
        urls.push((primary_url.trim(), false));
    }
    if let Some(b) = backup_url {
        if !b.trim().is_empty() {
            urls.push((b.trim(), true));
        }
    }
    if urls.is_empty() {
        bail!("尚未配置 Clash 订阅链接，请先在设置中填入订阅链接或联系家人提供专属安装包。");
    }

    let mut errors = Vec::new();
    for (url, is_backup) in urls {
        // Try direct first (most airports allow domestic direct fetch), then via proxy if available
        let mut attempts: Vec<Option<u16>> = vec![None];
        if let Some(p) = proxy_port {
            attempts.push(Some(p));
        }
        for p_opt in attempts {
            match fetch_single_subscription(url, p_opt).await {
                Ok((raw_bytes, info, stats)) => {
                    if let Some(parent) = dest_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    // Keep backup of last working provider
                    if dest_path.exists() {
                        let _ = std::fs::copy(dest_path, dest_path.with_extension("yaml.bak"));
                    }
                    let tmp = dest_path.with_extension("yaml.tmp");
                    std::fs::write(&tmp, &raw_bytes)?;
                    std::fs::rename(&tmp, dest_path)?;

                    return Ok(SubscriptionFetchResult {
                        node_count_estimate: stats.0,
                        non_hk_estimate: stats.1,
                        userinfo: info,
                        used_backup: is_backup,
                        format_label: stats.2,
                    });
                }
                Err(e) => {
                    errors.push(e.to_string());
                }
            }
        }
    }

    bail!(
        "获取 Clash 订阅失败（{}）。请检查网络是否连通，或联系家人确认订阅链接是否仍然有效。",
        errors.last().cloned().unwrap_or_else(|| "未知错误".to_string())
    )
}

/// Test a subscription URL live without overwriting local cache (used by Packer UI!).
pub async fn test_subscription_url(url: &str) -> Result<SubscriptionFetchResult> {
    let (_, info, stats) = fetch_single_subscription(url.trim(), None).await?;
    Ok(SubscriptionFetchResult {
        node_count_estimate: stats.0,
        non_hk_estimate: stats.1,
        userinfo: info,
        used_backup: false,
        format_label: stats.2,
    })
}

async fn fetch_single_subscription(
    url: &str,
    proxy_port: Option<u16>,
) -> Result<(Vec<u8>, Option<SubscriptionUserInfo>, (usize, usize, String))> {
    let mut builder = reqwest::Client::builder()
        .user_agent("clash.meta/v1.19.35")
        .timeout(Duration::from_secs(22))
        .redirect(reqwest::redirect::Policy::limited(6));
    if let Some(p) = proxy_port {
        builder = builder.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", p))?);
    } else {
        builder = builder.no_proxy();
    }
    let client = builder.build()?;

    let resp = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            anyhow!("连接订阅服务器超时")
        } else if e.is_connect() {
            anyhow!("无法连接到订阅服务器（可能域名已变更或被拦截）")
        } else {
            anyhow!("网络请求异常: {}", e)
        }
    })?;

    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        bail!("订阅链接被拒绝访问（HTTP {}，可能已过期或密钥失效）", status.as_u16());
    }
    if status.as_u16() == 404 {
        bail!("订阅链接不存在（HTTP 404，可能机场已重置订阅地址）");
    }
    if !status.is_success() {
        bail!("订阅服务器返回异常状态码 HTTP {}", status.as_u16());
    }

    let userinfo = resp
        .headers()
        .get("subscription-userinfo")
        .and_then(|h| h.to_str().ok())
        .and_then(SubscriptionUserInfo::parse_header);

    let bytes = resp.bytes().await.context("读取订阅内容失败")?;
    let stats = validate_subscription_payload(&bytes)?;
    Ok((bytes.to_vec(), userinfo, stats))
}

/// Validate subscription payload is Clash YAML or Base64/plain proxy URI list (not an HTML error page!).
pub fn validate_subscription_payload(bytes: &[u8]) -> Result<(usize, usize, String)> {
    if bytes.len() < 16 {
        bail!("订阅内容为空，可能套餐已过期或流量耗尽");
    }
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let lower_head: String = trimmed.chars().take(200).collect::<String>().to_ascii_lowercase();
    if lower_head.contains("<!doctype") || lower_head.contains("<html") {
        bail!("订阅链接返回了网页而不是节点配置（常见于订阅已过期、需重新登录或机场维护中）");
    }

    let exclude_re = regex::Regex::new(DEFAULT_EXCLUDE_REGIONS_REGEX).unwrap();
    let info_re = regex::Regex::new(INFO_NODE_EXCLUDE_REGEX).unwrap();

    // Case 1: Clash YAML with `proxies:`
    if let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(trimmed) {
        if let Some(proxies) = doc.get("proxies").and_then(|p| p.as_sequence()) {
            let mut total = 0usize;
            let mut non_hk = 0usize;
            for item in proxies {
                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !info_re.is_match(name) {
                    total += 1;
                    if !exclude_re.is_match(name) {
                        non_hk += 1;
                    }
                }
            }
            if total == 0 && !proxies.is_empty() {
                total = proxies.len();
            }
            if total == 0 {
                bail!("订阅配置中没有任何可用节点（可能套餐已到期）");
            }
            return Ok((total, non_hk, "Clash YAML".to_string()));
        }
    }

    // Case 2: Base64-encoded URI list or plain URI list (supported natively by Mihomo proxy-providers!)
    let decoded = decode_base64_relaxed(trimmed).unwrap_or_else(|| trimmed.to_string());
    let mut total = 0usize;
    let mut non_hk = 0usize;
    for line in decoded.lines() {
        let l = line.trim();
        if l.starts_with("ss://")
            || l.starts_with("ssr://")
            || l.starts_with("vmess://")
            || l.starts_with("vless://")
            || l.starts_with("trojan://")
            || l.starts_with("hysteria://")
            || l.starts_with("hysteria2://")
            || l.starts_with("hy2://")
            || l.starts_with("tuic://")
            || l.starts_with("anytls://")
            || l.starts_with("wireguard://")
        {
            let tag = l.split('#').nth(1).unwrap_or("");
            let decoded_tag = percent_decode_lossy(tag);
            if !info_re.is_match(&decoded_tag) {
                total += 1;
                if !exclude_re.is_match(&decoded_tag) {
                    non_hk += 1;
                }
            }
        }
    }
    if total > 0 {
        return Ok((total, non_hk, "通用节点订阅".to_string()));
    }

    bail!("无法识别该订阅格式（既不是标准 Clash 配置，也不是节点列表）")
}

fn decode_base64_relaxed(input: &str) -> Option<String> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.len() < 16 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&cleaned)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&cleaned))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&cleaned))
        .ok()?;
    String::from_utf8(decoded).ok()
}

fn percent_decode_lossy(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn render_mihomo_config(
    mixed_port: u16,
    api_port: u16,
    api_secret: &str,
    preset: &PresetConfig,
    routing_mode: RoutingMode,
) -> String {
    let exclude_filter = if preset.exclude_regions_regex.trim().is_empty() {
        DEFAULT_EXCLUDE_REGIONS_REGEX
    } else {
        preset.exclude_regions_regex.trim()
    };

    let mut rules = vec![
        // Private / LAN always DIRECT
        "  - IP-CIDR,127.0.0.0/8,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR,10.0.0.0/8,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR,172.16.0.0/12,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR,169.254.0.0/16,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR6,::1/128,DIRECT,no-resolve".to_string(),
        "  - IP-CIDR6,fc00::/7,DIRECT,no-resolve".to_string(),
        "  - DOMAIN-SUFFIX,local,DIRECT".to_string(),
        // Antigravity, Google, Gemini, NotebookLM, AI services, GitHub, and key developer/research domains
        "  - DOMAIN-SUFFIX,antigravity.google,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,gemini.google,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,notebooklm.google,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,labs.google,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,deepmind.google,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,ai.google.dev,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,ai.studio,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,google.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,googleapis.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,gstatic.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,googleusercontent.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,googlevideo.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,google.dev,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,gvt1.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,gvt2.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,ggpht.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,1e100.net,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,withgoogle.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,deepmind.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,gmail.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,youtube.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,youtu.be,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,ytimg.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,google-analytics.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,g.co,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,g.page,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,goo.gl,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,goog,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,android.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,chromium.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,recaptcha.net,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,pki.goog,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,firebaseio.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,firebaseapp.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,cloudflare-dns.com,AI-Select".to_string(),
        // AI & Dev ecosystems
        "  - DOMAIN-SUFFIX,anthropic.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,claude.ai,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,openai.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,chatgpt.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,oaistatic.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,github.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,githubusercontent.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,githubassets.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,github.io,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,cloudflare.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,wikipedia.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,wikimedia.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,stackoverflow.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,huggingface.co,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,pypi.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,pythonhosted.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,npmjs.org,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,crates.io,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,docker.io,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,x.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,twitter.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,reddit.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,medium.com,AI-Select".to_string(),
        "  - DOMAIN-SUFFIX,notion.so,AI-Select".to_string(),
    ];

    for d in &preset.extra_proxy_domains {
        let clean = d.trim().trim_start_matches('.');
        if !clean.is_empty() && !clean.contains(',') && !clean.contains('\n') {
            rules.push(format!("  - DOMAIN-SUFFIX,{},AI-Select", clean));
        }
    }

    match routing_mode {
        RoutingMode::SmartAiOnly => {
            rules.push("  - MATCH,DIRECT".to_string());
        }
        RoutingMode::RuleSocial => {
            // Overseas social media, video, music, messaging, and knowledge platforms -> AI-Select
            for social in [
                "instagram.com",
                "cdninstagram.com",
                "facebook.com",
                "fbcdn.net",
                "messenger.com",
                "threads.net",
                "whatsapp.com",
                "whatsapp.net",
                "tiktok.com",
                "tiktokv.com",
                "tiktokcdn.com",
                "twimg.com",
                "t.co",
                "telegram.org",
                "t.me",
                "telegra.ph",
                "discord.com",
                "discordapp.com",
                "discord.gg",
                "pinterest.com",
                "pinimg.com",
                "netflix.com",
                "nflxvideo.net",
                "nflximg.net",
                "spotify.com",
                "scdn.co",
                "twitch.tv",
                "vimeo.com",
                "line.me",
                "quora.com",
                "tumblr.com",
                "flickr.com",
                "bbc.com",
                "nytimes.com",
                "reuters.com",
                "bloomberg.com",
                "pixiv.net",
                "pximg.net",
                "archiveofourown.org",
                "canva.com",
                "figma.com",
                "dropbox.com",
                "onedrive.live.com",
            ] {
                rules.push(format!("  - DOMAIN-SUFFIX,{},AI-Select", social));
            }
            // All domestic Chinese sites & apps remain 100% DIRECT at full local speed!
            rules.push("  - MATCH,DIRECT".to_string());
        }
        RoutingMode::GlobalOverseas => {
            for cn in [
                "cn",
                "qq.com",
                "weixin.qq.com",
                "wechat.com",
                "baidu.com",
                "bdstatic.com",
                "taobao.com",
                "tmall.com",
                "alibaba.com",
                "alicdn.com",
                "alipay.com",
                "jd.com",
                "360buyimg.com",
                "bilibili.com",
                "hdslb.com",
                "douyin.com",
                "bytedance.com",
                "zhihu.com",
                "weibo.com",
                "sina.com.cn",
                "163.com",
                "126.com",
                "netease.com",
                "xiaomi.com",
                "mi.com",
                "miui.com",
                "huawei.com",
                "meituan.com",
                "pinduoduo.com",
                "iqiyi.com",
                "youku.com",
                "wps.cn",
                "dingtalk.com",
                "feishu.cn",
                "kuaishou.com",
                "xiaohongshu.com",
                "ctrip.com",
                "12306.cn",
                "icbc.com.cn",
                "cmbchina.com",
                "ccb.com",
                "boc.cn",
                "abchina.com",
            ] {
                rules.push(format!("  - DOMAIN-SUFFIX,{},DIRECT", cn));
            }
            rules.push("  - MATCH,AI-Select".to_string());
        }
    }

    format!(
        r#"mixed-port: {mixed_port}
allow-lan: false
bind-address: 127.0.0.1
mode: rule
log-level: warning
ipv6: false
external-controller: 127.0.0.1:{api_port}
secret: "{api_secret}"
unified-delay: true
tcp-concurrent: true
find-process-mode: off
geo-auto-update: false
profile:
  store-selected: false
  store-fake-ip: false

dns:
  enable: true
  ipv6: false
  enhanced-mode: redir-host
  use-hosts: false
  use-system-hosts: false
  default-nameserver:
    - 223.5.5.5
    - 119.29.29.29
  nameserver:
    - 223.5.5.5
    - 119.29.29.29
  fallback-filter:
    geoip: false

proxy-providers:
  main_sub:
    type: file
    path: ./provider.yaml
    health-check:
      enable: true
      url: https://www.gstatic.com/generate_204
      interval: 300

proxy-groups:
  - name: AI-Select
    type: select
    proxies:
      - AI-Auto
      - AI-Fallback
      - AI-All
      - DIRECT
    use:
      - main_sub

  - name: AI-Auto
    type: url-test
    use:
      - main_sub
    exclude-filter: '{exclude_filter}'
    url: https://www.gstatic.com/generate_204
    interval: 180
    tolerance: 50
    lazy: false

  - name: AI-Fallback
    type: fallback
    use:
      - main_sub
    exclude-filter: '{exclude_filter}'
    url: https://www.gstatic.com/generate_204
    interval: 300
    lazy: true

  - name: AI-All
    type: url-test
    use:
      - main_sub
    exclude-filter: '{info_exclude}'
    url: https://www.gstatic.com/generate_204
    interval: 600
    tolerance: 80
    lazy: true

rules:
{rules}
"#,
        mixed_port = mixed_port,
        api_port = api_port,
        api_secret = api_secret,
        exclude_filter = exclude_filter.replace('\'', "''"),
        info_exclude = INFO_NODE_EXCLUDE_REGEX.replace('\'', "''"),
        rules = rules.join("\n"),
    )
}

pub async fn set_progress(
    progress: &Arc<RwLock<ProgressState>>,
    active: bool,
    stage: &str,
    detail: &str,
    percent: u8,
) {
    let mut g = progress.write().await;
    g.active = active;
    g.stage = stage.to_string();
    g.detail = detail.to_string();
    g.percent = percent;
}

pub async fn stream_download_to_file(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    progress: &Arc<RwLock<ProgressState>>,
    stage: &str,
    pct_start: u8,
    pct_end: u8,
) -> Result<u64> {
    let resp = client.get(url).send().await?.error_for_status()?;
    let total = resp.content_length();
    let mut file = tokio::fs::File::create(dest).await?;
    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;
    let started = std::time::Instant::now();
    let mut last_ui = std::time::Instant::now();

    while let Some(chunk) = stream.next().await {
        let data = chunk?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &data).await?;
        downloaded += data.len() as u64;

        if last_ui.elapsed() >= Duration::from_millis(200) {
            last_ui = std::time::Instant::now();
            let elapsed = started.elapsed().as_secs_f64().max(0.1);
            let mb = downloaded as f64 / (1024.0 * 1024.0);
            let speed = mb / elapsed;
            let (pct, detail) = if let Some(tot) = total.filter(|t| *t > 0) {
                let ratio = (downloaded as f64 / tot as f64).min(1.0);
                let p = pct_start as f64 + ratio * (pct_end.saturating_sub(pct_start)) as f64;
                let tot_mb = tot as f64 / (1024.0 * 1024.0);
                (
                    p as u8,
                    format!("{:.1} MB / {:.1} MB（{:.1} MB/s）", mb, tot_mb, speed),
                )
            } else {
                (pct_start, format!("已下载 {:.1} MB（{:.1} MB/s）", mb, speed))
            };
            set_progress(progress, true, stage, &detail, pct).await;
        }
    }
    tokio::io::AsyncWriteExt::flush(&mut file).await?;
    Ok(downloaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_clash_yaml_and_filter_hk() {
        let sample = r#"
proxies:
  - { name: "剩余流量：85 GB", type: ss, server: 1.1.1.1, port: 443, cipher: aes-128-gcm, password: x }
  - { name: "🇭🇰 香港 01", type: ss, server: 1.1.1.2, port: 443, cipher: aes-128-gcm, password: x }
  - { name: "🇯🇵 日本 东京 01", type: ss, server: 1.1.1.3, port: 443, cipher: aes-128-gcm, password: x }
  - { name: "🇺🇸 美国 洛杉矶 02", type: ss, server: 1.1.1.4, port: 443, cipher: aes-128-gcm, password: x }
"#;
        let (total, non_hk, fmt) = validate_subscription_payload(sample.as_bytes()).unwrap();
        assert_eq!(fmt, "Clash YAML");
        assert_eq!(total, 3);
        assert_eq!(non_hk, 2);
    }

    #[test]
    fn validate_base64_uri_subscription() {
        let uris = "ss://YWVzLTEyOC1nY206dGVzdA@1.1.1.1:443#%E9%A6%99%E6%B8%AF01\nvless://uuid@2.2.2.2:443#US-01\n";
        let b64 = base64::engine::general_purpose::STANDARD.encode(uris);
        let (total, non_hk, _) = validate_subscription_payload(b64.as_bytes()).unwrap();
        assert_eq!(total, 2);
        assert_eq!(non_hk, 1);
    }

    #[test]
    fn reject_html_error_page() {
        let html = b"<!DOCTYPE html><html><body>Expired subscription</body></html>";
        assert!(validate_subscription_payload(html).is_err());
    }

    #[test]
    fn render_config_is_valid_yaml() {
        let preset = PresetConfig::default();
        for mode in [RoutingMode::SmartAiOnly, RoutingMode::RuleSocial, RoutingMode::GlobalOverseas] {
            let yaml = render_mihomo_config(17890, 17899, "secret", &preset, mode);
            let parsed: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("valid yaml");
            assert_eq!(parsed["mixed-port"].as_u64(), Some(17890));
            assert_eq!(parsed["dns"]["use-hosts"].as_bool(), Some(false));
            assert_eq!(parsed["dns"]["fallback-filter"]["geoip"].as_bool(), Some(false));
        }
        let social_yaml = render_mihomo_config(17890, 17899, "secret", &preset, RoutingMode::RuleSocial);
        assert!(social_yaml.contains("instagram.com,AI-Select"));
        assert!(social_yaml.contains("youtube.com,AI-Select"));
        assert!(social_yaml.contains("notebooklm.google,AI-Select"));
        assert!(social_yaml.contains("lazy: false"));
        assert!(social_yaml.contains("MATCH,DIRECT"));
    }

    #[test]
    fn extract_delay_from_history_and_extra() {
        let v1 = serde_json::json!({
            "history": [{ "delay": 0 }, { "delay": 88 }]
        });
        assert_eq!(extract_latest_delay(Some(&v1)), Some(88));

        let v2 = serde_json::json!({
            "history": [{ "delay": 0 }],
            "extra": {
                "https://www.gstatic.com/generate_204": {
                    "history": [{ "delay": 142 }]
                }
            }
        });
        assert_eq!(extract_latest_delay(Some(&v2)), Some(142));
    }
}
