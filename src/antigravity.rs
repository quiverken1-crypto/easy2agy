use crate::mihomo::{set_progress, stream_download_to_file, ProgressState};
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::Serialize;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

#[derive(Debug, Clone, Serialize, Default)]
pub struct AntigravityLocalInfo {
    pub installed: bool,
    pub exe_path: Option<String>,
    pub version: Option<String>,
    pub needs_proxy_upgrade: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgyQuotaStatus {
    pub limit_reached: bool,
    pub kind: Option<String>, // "quota" | "membership"
    pub source: Option<String>, // "antigravity" | "gemini" | "notebooklm"
    pub message: Option<String>,
    pub reset_hint: Option<String>,
    pub detected_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AntigravityReleaseInfo {
    pub version: String,
    pub download_url: String,
    pub arch: String,
}

/// Locate installed Google Antigravity App on Windows (x64/ARM64) or macOS (arm64/x64).
/// Strictly prioritizes `<install_dir>/antigravity` FIRST so the user's chosen drive is always preferred over C:\AppData.
pub fn detect_local_antigravity(
    preferred_dir: Option<&Path>,
    install_dir: Option<&Path>,
) -> AntigravityLocalInfo {
    #[cfg(target_os = "windows")]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(root) = install_dir {
            candidates.push(root.join("antigravity").join("Antigravity.exe"));
        }
        if let Some(d) = preferred_dir {
            candidates.push(d.join("Antigravity.exe"));
        }
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join("Programs").join("antigravity").join("Antigravity.exe"));
            candidates.push(local.join("antigravity").join("Antigravity.exe"));
        }
        if let Some(proto_exe) = find_antigravity_in_protocol_registry() {
            candidates.push(proto_exe);
        }
        candidates.push(PathBuf::from(r"C:\Program Files\Antigravity\Antigravity.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\Antigravity\Antigravity.exe"));

        let (reg_path, reg_ver) = find_antigravity_in_registry();
        if let Some(rp) = reg_path {
            candidates.push(rp);
        }

        for exe in candidates {
            if exe.exists() {
                let version = read_exe_file_version(&exe).or_else(|| reg_ver.clone());
                let needs_proxy_upgrade = version
                    .as_deref()
                    .map(|v| compare_semver(v, "2.39.0") < 0)
                    .unwrap_or(false);
                return AntigravityLocalInfo {
                    installed: true,
                    exe_path: Some(exe.display().to_string()),
                    version,
                    needs_proxy_upgrade,
                };
            }
        }
        AntigravityLocalInfo::default()
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(d) = preferred_dir {
            candidates.push(d.join("Antigravity.app"));
        }
        if let Some(root) = install_dir {
            candidates.push(root.join("antigravity").join("Antigravity.app"));
        }
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("Applications").join("Antigravity.app"));
        }
        candidates.push(PathBuf::from("/Applications/Antigravity.app"));

        for app in candidates {
            if app.exists() {
                let version = read_macos_app_version(&app);
                let needs_proxy_upgrade = version
                    .as_deref()
                    .map(|v| compare_semver(v, "2.39.0") < 0)
                    .unwrap_or(false);
                return AntigravityLocalInfo {
                    installed: true,
                    exe_path: Some(app.display().to_string()),
                    version,
                    needs_proxy_upgrade,
                };
            }
        }
        AntigravityLocalInfo::default()
    }
}

#[cfg(target_os = "windows")]
fn find_antigravity_in_protocol_registry() -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;
    let subkey = r"Software\Classes\antigravity\shell\open\command";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let hive = RegKey::predef(root);
        if let Ok(k) = hive.open_subkey_with_flags(subkey, KEY_READ) {
            if let Ok(cmd) = k.get_value::<String, _>("") {
                if let Some(exe) = parse_command_exe_path(&cmd) {
                    if exe.exists() {
                        return Some(exe);
                    }
                }
            }
        }
    }
    None
}

pub fn parse_command_exe_path(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path_str = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        let low = trimmed.to_ascii_lowercase();
        if let Some(pos) = low.find(".exe") {
            &trimmed[..pos + 4]
        } else {
            trimmed.split_whitespace().next()?
        }
    };
    let clean = path_str.trim();
    if clean.is_empty() {
        None
    } else {
        Some(PathBuf::from(clean))
    }
}

#[cfg(target_os = "windows")]
fn find_antigravity_in_registry() -> (Option<PathBuf>, Option<String>) {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;
    let subkey = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let hive = RegKey::predef(root);
        let Ok(uninst) = hive.open_subkey_with_flags(subkey, KEY_READ) else {
            continue;
        };
        for name in uninst.enum_keys().flatten() {
            let Ok(k) = uninst.open_subkey_with_flags(&name, KEY_READ) else {
                continue;
            };
            let display: String = k.get_value("DisplayName").unwrap_or_default();
            let dl = display.to_ascii_lowercase();
            if dl.starts_with("antigravity") && !dl.contains("tools") {
                let ver: Option<String> = k.get_value("DisplayVersion").ok();
                let mut found_exe: Option<PathBuf> = None;
                if let Ok(loc) = k.get_value::<String, _>("InstallLocation") {
                    let p = PathBuf::from(loc.trim()).join("Antigravity.exe");
                    if p.exists() {
                        found_exe = Some(p);
                    }
                }
                if found_exe.is_none() {
                    if let Ok(ustr) = k.get_value::<String, _>("UninstallString") {
                        let cleaned = ustr
                            .trim()
                            .trim_start_matches('"')
                            .split('"')
                            .next()
                            .unwrap_or("")
                            .trim();
                        if let Some(dir) = Path::new(cleaned).parent() {
                            let p = dir.join("Antigravity.exe");
                            if p.exists() {
                                found_exe = Some(p);
                            }
                        }
                    }
                }
                if found_exe.is_some() || ver.is_some() {
                    return (found_exe, ver);
                }
            }
        }
    }
    (None, None)
}

#[cfg(target_os = "windows")]
fn read_exe_file_version(exe: &Path) -> Option<String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
    };

    let wide: Vec<u16> = OsStr::new(exe)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut handle: u32 = 0;
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let ok = unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, buf.as_mut_ptr() as *mut _) };
    if ok == 0 {
        return None;
    }
    let root: [u16; 2] = [b'\\' as u16, 0];
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut len: u32 = 0;
    let qok = unsafe { VerQueryValueW(buf.as_ptr() as *const _, root.as_ptr(), &mut ptr, &mut len) };
    if qok == 0 || ptr.is_null() || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let info = unsafe { &*(ptr as *const VS_FIXEDFILEINFO) };
    let major = (info.dwFileVersionMS >> 16) & 0xFFFF;
    let minor = info.dwFileVersionMS & 0xFFFF;
    let patch = (info.dwFileVersionLS >> 16) & 0xFFFF;
    let build = info.dwFileVersionLS & 0xFFFF;
    if major == 0 && minor == 0 && patch == 0 && build == 0 {
        return None;
    }
    if build > 0 {
        Some(format!("{}.{}.{}.{}", major, minor, patch, build))
    } else {
        Some(format!("{}.{}.{}", major, minor, patch))
    }
}

#[cfg(not(target_os = "windows"))]
fn read_macos_app_version(app_bundle: &Path) -> Option<String> {
    let plist = app_bundle.join("Contents").join("Info.plist");
    let out = Command::new("defaults")
        .args(["read", &plist.display().to_string(), "CFBundleShortVersionString"])
        .output()
        .ok()?;
    let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if ver.is_empty() { None } else { Some(ver) }
}

/// Compare two dotted version strings like `"2.42.0"` vs `"2.39.0"`.
pub fn compare_semver(a: &str, b: &str) -> i32 {
    let pa: Vec<u32> = a
        .trim_start_matches('v')
        .split('.')
        .take(3)
        .map(|s| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0))
        .collect();
    let pb: Vec<u32> = b
        .trim_start_matches('v')
        .split('.')
        .take(3)
        .map(|s| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0))
        .collect();
    for i in 0..3 {
        let va = *pa.get(i).unwrap_or(&0);
        let vb = *pb.get(i).unwrap_or(&0);
        if va < vb {
            return -1;
        }
        if va > vb {
            return 1;
        }
    }
    0
}

/// Fetch the latest official Antigravity installer URL for Windows (x64/ARM64) or macOS (arm64/x64).
pub async fn fetch_latest_official_release(proxy_port: Option<u16>) -> Result<AntigravityReleaseInfo> {
    let is_arm = cfg!(target_arch = "aarch64");
    let is_mac = cfg!(target_os = "macos");

    let mut builder = reqwest::Client::builder()
        .user_agent("Easy2AGY/2.1")
        .timeout(Duration::from_secs(20));
    if let Some(p) = proxy_port {
        builder = builder.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", p))?);
    }
    let client = builder.build()?;

    let pages = [
        "https://antigravity.google/download",
        "https://antigravity.google/docs/getting-started.md",
    ];
    let (pattern, arch_label) = match (is_mac, is_arm) {
        (true, true) => (
            r#"https://storage\.googleapis\.com/antigravity-public/antigravity-hub/([0-9]+\.[0-9]+\.[0-9]+)[^"'\s<>)]*/darwin-arm/Antigravity\.dmg"#,
            "macos-arm64",
        ),
        (true, false) => (
            r#"https://storage\.googleapis\.com/antigravity-public/antigravity-hub/([0-9]+\.[0-9]+\.[0-9]+)[^"'\s<>)]*/darwin-x64/Antigravity\.dmg"#,
            "macos-x64",
        ),
        (false, true) => (
            r#"https://storage\.googleapis\.com/antigravity-public/antigravity-hub/([0-9]+\.[0-9]+\.[0-9]+)[^"'\s<>)]*/windows-arm/Antigravity-arm64\.exe"#,
            "windows-arm64",
        ),
        (false, false) => (
            r#"https://storage\.googleapis\.com/antigravity-public/antigravity-hub/([0-9]+\.[0-9]+\.[0-9]+)[^"'\s<>)]*/windows-x64/Antigravity-x64\.exe"#,
            "windows-x64",
        ),
    };
    let re = Regex::new(pattern).unwrap();

    let mut last_err = anyhow!("无法访问官方下载页");
    for page in pages {
        match client.get(page).send().await {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.unwrap_or_default();
                if let Some(caps) = re.captures(&text) {
                    return Ok(AntigravityReleaseInfo {
                        version: caps[1].to_string(),
                        download_url: caps[0].to_string(),
                        arch: arch_label.to_string(),
                    });
                }
            }
            Ok(resp) => last_err = anyhow!("官方页面返回 HTTP {}", resp.status()),
            Err(e) => last_err = anyhow!("连接官方服务器失败: {}", e),
        }
    }

    Err(anyhow!(
        "获取 Antigravity 官方最新版本失败（请先确保加速线路已连接）: {}",
        last_err
    ))
}

/// Download and install official Antigravity App into `<install_dir>/antigravity`.
pub async fn download_and_install_antigravity(
    install_dir: &Path,
    current_exe: &Path,
    proxy_port: u16,
    progress: Arc<RwLock<ProgressState>>,
) -> Result<AntigravityLocalInfo> {
    let target_dir = install_dir.join("antigravity");
    let cache_dir = install_dir.join("cache");
    std::fs::create_dir_all(&cache_dir)?;

    let ext = if cfg!(target_os = "macos") { "dmg" } else { "exe" };
    let mut installer_path: Option<PathBuf> = None;

    if let Some(exe_dir) = current_exe.parent() {
        for name in [
            "Antigravity-x64.exe",
            "Antigravity-arm64.exe",
            "Antigravity.dmg",
            "AntigravitySetup.exe",
        ] {
            let p = exe_dir.join(name);
            if p.exists() && std::fs::metadata(&p).map(|m| m.len() > 20 * 1024 * 1024).unwrap_or(false) {
                installer_path = Some(p);
                break;
            }
        }
    }

    if installer_path.is_none() {
        set_progress(&progress, true, "正在检查 Antigravity 官方最新版", "连接 Google 官方发布源...", 5).await;
        let proxy_opt = (proxy_port > 0).then_some(proxy_port);
        let release = fetch_latest_official_release(proxy_opt).await?;
        let cached = cache_dir.join(format!("Antigravity-{}-{}.{}", release.arch, release.version, ext));

        if cached.exists() && std::fs::metadata(&cached).map(|m| m.len() > 20 * 1024 * 1024).unwrap_or(false) {
            set_progress(&progress, true, "发现已缓存的安装包", &format!("直接使用 Antigravity v{}", release.version), 75).await;
            installer_path = Some(cached);
        } else {
            let part = cached.with_extension(format!("{}.part", ext));
            let mut cb = reqwest::Client::builder()
                .user_agent("Easy2AGY/2.1")
                .timeout(Duration::from_secs(600));
            if let Some(p) = proxy_opt {
                cb = cb.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", p))?);
            }
            let client = cb.build()?;

            set_progress(
                &progress,
                true,
                &format!("正在下载 Antigravity v{}", release.version),
                "正在通过高速线路从 Google 官方下载...",
                10,
            )
            .await;

            stream_download_to_file(
                &client,
                &release.download_url,
                &part,
                &progress,
                &format!("正在下载 Antigravity v{}", release.version),
                10,
                80,
            )
            .await
            .context("下载 Antigravity 官方安装包失败，请切换一条线路后重试")?;

            if cached.exists() {
                let _ = std::fs::remove_file(&cached);
            }
            std::fs::rename(&part, &cached)?;
            installer_path = Some(cached);
        }
    }

    let installer = installer_path.unwrap();
    set_progress(
        &progress,
        true,
        "正在自动安装 Antigravity",
        &format!("安装位置：{}（约需 15~40 秒，请稍候）", target_dir.display()),
        86,
    )
    .await;

    #[cfg(target_os = "windows")]
    {
        let dir_esc = target_dir.display().to_string().replace('\'', "''");
        let stop_ps = format!(
            r#"$r = '{dir}'; Get-CimInstance Win32_Process -Filter "Name='Antigravity.exe'" | Where-Object {{ $_.ExecutablePath -and $_.ExecutablePath.StartsWith($r, [System.StringComparison]::OrdinalIgnoreCase) }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"#,
            dir = dir_esc
        );
        let _ = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &stop_ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        tokio::time::sleep(Duration::from_millis(600)).await;

        let raw_args = format!("/S /D={}", target_dir.display());
        let status = tokio::task::spawn_blocking(move || {
            Command::new(&installer)
                .raw_arg(&raw_args)
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        })
        .await??;

        if !status.success() {
            bail!(
                "Antigravity 安装程序返回异常退出码（{:?}），可能被杀毒软件拦截或磁盘空间不足。",
                status.code()
            );
        }

        // electron-builder NSIS oneClick installers sometimes ignore `/D=` and install into
        // `%LOCALAPPDATA%\Programs\antigravity`. If so, relocate/mirror into `<install_dir>\antigravity`
        // so the user's chosen drive truly holds the Antigravity binary instead of C:!
        if !target_dir.join("Antigravity.exe").exists() {
            if let Some(local) = dirs::data_local_dir() {
                let default_c_dir = local.join("Programs").join("antigravity");
                if default_c_dir.join("Antigravity.exe").exists() {
                    set_progress(
                        &progress,
                        true,
                        "正在迁移 Antigravity 到您指定的安装位置",
                        &format!("目标位置：{}", target_dir.display()),
                        94,
                    )
                    .await;
                    let src_c = default_c_dir.clone();
                    let dst_c = target_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || relocate_dir_cross_volume(&src_c, &dst_c))
                        .await;
                }
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        std::fs::create_dir_all(&target_dir)?;
        let mount_point = cache_dir.join(format!("dmg_mnt_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&mount_point)?;
        let inst_c = installer.clone();
        let mp_c = mount_point.clone();
        let td_c = target_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let attach = Command::new("hdiutil")
                .args([
                    "attach",
                    &inst_c.display().to_string(),
                    "-nobrowse",
                    "-quiet",
                    "-mountpoint",
                    &mp_c.display().to_string(),
                ])
                .status()?;
            if !attach.success() {
                bail!("挂载 Antigravity.dmg 失败");
            }
            let src_app = mp_c.join("Antigravity.app");
            let dst_app = td_c.join("Antigravity.app");
            if dst_app.exists() {
                let _ = std::fs::remove_dir_all(&dst_app);
            }
            let cp = Command::new("ditto")
                .args([&src_app.display().to_string(), &dst_app.display().to_string()])
                .status()?;
            let _ = Command::new("hdiutil")
                .args(["detach", &mp_c.display().to_string(), "-quiet"])
                .status();
            let _ = std::fs::remove_dir_all(&mp_c);
            if !cp.success() {
                bail!("复制 Antigravity.app 失败");
            }
            Ok(())
        })
        .await??;
    }

    tokio::time::sleep(Duration::from_millis(1000)).await;
    let info = detect_local_antigravity(Some(&target_dir), Some(install_dir));
    if !info.installed {
        bail!("安装程序已结束，但未找到 Antigravity 客户端，请检查安全软件拦截或重试。");
    }

    set_progress(
        &progress,
        false,
        "Antigravity 安装完成",
        &format!("已就绪（版本 {}）", info.version.as_deref().unwrap_or("最新")),
        100,
    )
    .await;
    Ok(info)
}

pub fn ensure_family_workspace(install_dir: &Path, folder_name: &str) -> PathBuf {
    ensure_family_workspace_with_options(install_dir, folder_name, true, false)
}

pub fn ensure_family_workspace_isolated(install_dir: &Path, folder_name: &str) -> PathBuf {
    ensure_family_workspace_with_options(install_dir, folder_name, false, false)
}

pub fn ensure_family_workspace_with_options(
    install_dir: &Path,
    folder_name: &str,
    register_project: bool,
    select_as_active: bool,
) -> PathBuf {
    let clean: String = folder_name
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let name = if clean.trim().is_empty() {
        "我的AI工作区"
    } else {
        clean.trim()
    };
    let ws = install_dir.join(name);
    let _ = std::fs::create_dir_all(&ws);
    let _ = std::fs::create_dir_all(ws.join("待处理文件"));

    let guide = ws.join("首次使用小贴士.txt");
    if !guide.exists() {
        let content = "欢迎使用 Google Antigravity AI 助手！\r\n\r\n1. 每次使用只需点击桌面的「Antigravity AI 助手」，网络加速会自动保持在线。\r\n2. 第一次打开时请用自己的 Google 家庭组账号登录，之后会自动记住。\r\n3. 把文件拖进助手主界面，会自动复制到本工作区的「待处理文件」并直接送到 Antigravity 聊天框。\r\n4. 右下角「帮我操作」悬浮窗可直接语音或文字吩咐 AI 操控软件或协助操作桌面。\r\n";
        let _ = std::fs::write(guide, content);
    }

    // Non-invasive external workspace instructions for Antigravity (survives official AGY updates!)
    let agents_md = ws.join("AGENTS.md");
    let bridge_path = install_dir.join("data").join("bridge.json");
    let agents_content = format!(
        r#"# Easy2AGY 家庭工作区协同指引

你正在帮助一位非技术背景的家庭成员使用 Google Antigravity 与 Easy2AGY 助手。请始终遵守：

1. **简洁亲切中文**：用通俗、耐心的简体中文沟通，避免技术黑话、长篇大论和复杂命令行提示。
2. **文件位置**：家人拖入主界面的待处理文件都会放在本目录的 `待处理文件/` 文件夹中。
3. **统一工程控制接口 & 桌面视觉/元素操控**：
   本机控制桥凭证实时保存在 `{bridge}`（包含 `url` 和 `token`，请求头需带 `X-Easy2AGY-Token`）：
   - `GET  /api/engineering/schema` — 获取全部内部工程接口与 Computer-Use 能力清单
   - `POST /api/engineering/invoke` `{{ "op": "...", "params": {{...}} }}`（或批量 `calls`）— 调用软件内任意功能
   - `GET  /api/cu/windows` — 枚举桌面可见窗口（含 hwnd / pid / rect）
   - `POST /api/cu/inspect` — 基于 UIA 定位窗口控件树（含 BoundingRect 与支持模式）
   - `POST /api/cu/screenshot` — 截取窗口 PNG（支持 SoM 编号标注与坐标网格）
   - `POST /api/cu/act` — 零光标侵扰虚拟点击 / 文本注入 / 快捷键 / 元素操作
   - `POST /api/agent/gemini/open` / `POST /api/agent/translate/open` / `POST /api/agent/notebooklm/open`
   - `GET  /api/agent/windows` / `POST /api/agent/windows/action`
   - `POST /api/agent/ui/control` / `POST /api/agent/proxy/heal` / `GET /api/agent/logs`
"#,
        bridge = bridge_path.display()
    );
    let _ = std::fs::write(agents_md, agents_content);

    // Pre-register `<install_dir>/<workspace>` in Antigravity's official projects registry
    // ONLY for real (non-smoke) installs so isolated smoke tests never touch user profile!
    if register_project {
        let _ = register_family_workspace_project_with_options(&ws, name, select_as_active);
    }

    ws
}

pub const EASY2AGY_PROJECT_ID: &str = "e2a90000-fa11-4000-a000-e2a900000001";
const LEGACY_INVALID_PROJECT_ID: &str = "e2a90000-fa11-4000-a000-easy2agy0001";

pub fn family_project_json_exists() -> bool {
    let Some(home) = dirs::home_dir() else {
        return false;
    };
    home.join(".gemini")
        .join("config")
        .join("projects")
        .join(format!("{}.json", EASY2AGY_PROJECT_ID))
        .exists()
}

pub fn family_project_cli_arg() -> Option<&'static str> {
    if family_project_json_exists() {
        Some(EASY2AGY_PROJECT_ID)
    } else {
        None
    }
}

fn has_other_user_projects(projects_dir: &Path, project_id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(projects_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem == project_id
            || stem == LEGACY_INVALID_PROJECT_ID
            || stem == "outside-of-project"
            || stem == "default-cli-project"
        {
            continue;
        }
        let content = std::fs::read_to_string(&p).unwrap_or_default();
        if content.contains("\"sidecar\"") {
            continue;
        }
        return true;
    }
    false
}

/// Non-invasively register the family workspace folder in `~/.gemini/config/projects/`
/// using a strictly valid RFC-4122 hex UUID and synchronize Antigravity's `app_storage.json`
/// (`projectsOrder`, `new-convo-last-selected-project`, `lastCreatedProjectId`, `new-convo-magic-workspace-selected`).
pub fn register_family_workspace_project(workspace_dir: &Path, display_name: &str) -> Result<()> {
    let _ = register_family_workspace_project_with_options(workspace_dir, display_name, false)?;
    Ok(())
}

pub fn register_family_workspace_project_with_options(
    workspace_dir: &Path,
    display_name: &str,
    select_as_active: bool,
) -> Result<String> {
    let Some(home) = dirs::home_dir() else {
        return Ok(EASY2AGY_PROJECT_ID.to_string());
    };
    let projects_dir = home.join(".gemini").join("config").join("projects");
    std::fs::create_dir_all(&projects_dir)?;

    // Clean up legacy invalid non-hex UUID file written by earlier builds
    let legacy_file = projects_dir.join(format!("{}.json", LEGACY_INVALID_PROJECT_ID));
    if legacy_file.exists() {
        let _ = std::fs::remove_file(&legacy_file);
    }

    let uri = path_to_antigravity_file_uri(workspace_dir);
    let project_json = serde_json::json!({
        "id": EASY2AGY_PROJECT_ID,
        "name": display_name,
        "projectResources": {
            "resources": [
                { "folderUri": uri }
            ]
        },
        "permissionGrants": {
            "v2Migrated": true
        },
        "settings": {},
        "isWorkspaceOnly": false
    });
    let proj_file = projects_dir.join(format!("{}.json", EASY2AGY_PROJECT_ID));
    std::fs::write(&proj_file, serde_json::to_string_pretty(&project_json)?)?;

    if let Some(cfg_dir) = dirs::config_dir() {
        let app_storage_path = cfg_dir.join("Antigravity").join("app_storage.json");
        let _ = update_app_storage_json_for_project(
            &app_storage_path,
            &projects_dir,
            EASY2AGY_PROJECT_ID,
            select_as_active,
        );
    }

    Ok(EASY2AGY_PROJECT_ID.to_string())
}

pub fn update_app_storage_json_for_project(
    app_storage_path: &Path,
    projects_dir: &Path,
    project_id: &str,
    select_as_active: bool,
) -> Result<()> {
    if let Some(parent) = app_storage_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut map: serde_json::Map<String, serde_json::Value> = if app_storage_path.exists() {
        std::fs::read_to_string(app_storage_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    } else {
        serde_json::Map::new()
    };

    // Update `projectsOrder` (JSON-encoded string array inside app_storage.json)
    let mut order: Vec<String> = map
        .get("projectsOrder")
        .and_then(|v| {
            if let Some(s) = v.as_str() {
                serde_json::from_str::<Vec<String>>(s).ok()
            } else {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
            }
        })
        .unwrap_or_default();
    order.retain(|id| id != LEGACY_INVALID_PROJECT_ID && !id.trim().is_empty());
    if !order.iter().any(|id| id == project_id) {
        order.insert(0, project_id.to_string());
    }
    map.insert(
        "projectsOrder".to_string(),
        serde_json::Value::String(serde_json::to_string(&order).unwrap_or_else(|_| "[]".into())),
    );

    let current_selected = map
        .get("new-convo-last-selected-project")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let cur_sel_missing_or_invalid = current_selected.is_empty()
        || current_selected == LEGACY_INVALID_PROJECT_ID
        || current_selected == "outside-of-project"
        || current_selected == "default-cli-project"
        || !projects_dir.join(format!("{}.json", current_selected)).exists();

    let magic_ws_selected = match map.get("new-convo-magic-workspace-selected") {
        None => true,
        Some(serde_json::Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        Some(serde_json::Value::Bool(b)) => *b,
        _ => false,
    };

    let no_other_projects = !has_other_user_projects(projects_dir, project_id);

    let current_last_created = map
        .get("lastCreatedProjectId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let last_created_missing_or_invalid = current_last_created.is_empty()
        || current_last_created == LEGACY_INVALID_PROJECT_ID
        || !projects_dir.join(format!("{}.json", current_last_created)).exists();

    if select_as_active || no_other_projects || cur_sel_missing_or_invalid || magic_ws_selected {
        map.insert(
            "new-convo-last-selected-project".to_string(),
            serde_json::Value::String(project_id.to_string()),
        );
        map.insert(
            "new-convo-magic-workspace-selected".to_string(),
            serde_json::Value::String("false".to_string()),
        );
    }
    if select_as_active || no_other_projects || last_created_missing_or_invalid {
        map.insert(
            "lastCreatedProjectId".to_string(),
            serde_json::Value::String(project_id.to_string()),
        );
    }

    std::fs::write(app_storage_path, serde_json::to_string_pretty(&map)?)?;
    Ok(())
}

pub fn build_antigravity_open_deeplink(prompt: &str) -> String {
    let trimmed = prompt.trim();
    let max_chars = 450usize;
    let safe_prompt = if trimmed.chars().count() > max_chars {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push_str("...");
        s
    } else {
        trimmed.to_string()
    };
    let encoded: String = url::form_urlencoded::byte_serialize(safe_prompt.as_bytes()).collect();
    format!("antigravity://open?prompt={}", encoded)
}

pub fn open_antigravity_deeplink(
    exe_path: Option<&Path>,
    proxy_port: Option<u16>,
    deeplink_url: &str,
) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        if let Some(exe) = exe_path.filter(|p| p.exists()) {
            let mut cmd = Command::new(exe);
            cmd.arg("--force-renderer-accessibility").arg(deeplink_url);
            if let Some(port) = proxy_port {
                let proxy_url = format!("http://127.0.0.1:{}", port);
                cmd.env("HTTP_PROXY", &proxy_url)
                    .env("HTTPS_PROXY", &proxy_url)
                    .env("ALL_PROXY", &proxy_url)
                    .env("http_proxy", &proxy_url)
                    .env("https_proxy", &proxy_url)
                    .env("NO_PROXY", "localhost,127.0.0.1,::1,*.local");
            }
            cmd.spawn()
                .with_context(|| format!("无法通过 Antigravity 打开链接：{}", exe.display()))?;
            return Ok(());
        }
        crate::win_sys::open_url_in_browser(deeplink_url);
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (exe_path, proxy_port);
        Command::new("open")
            .arg(deeplink_url)
            .spawn()
            .context("无法打开 Antigravity 深度链接")?;
        Ok(())
    }
}

/// Build a self-contained prompt listing staged files + inline excerpts for text-like documents
/// so Antigravity immediately sees the content inside its chat canvas.
pub fn build_staged_files_prompt(
    staged_dir: &Path,
    staged_file_paths: &[PathBuf],
    instruction: Option<&str>,
) -> String {
    let instr = instruction
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("请帮我查看并协助处理这些文件。");

    let mut out = format!("{}\n\n已放入目录：{}\n文件清单：\n", instr, staged_dir.display());
    for p in staged_file_paths {
        out.push_str(&format!("- {}\n", p.display()));
    }

    let mut excerpts_added = 0usize;
    let mut total_chars = 0usize;
    for p in staged_file_paths {
        if excerpts_added >= 3 || total_chars >= 3500 {
            break;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "log" | "yaml" | "yml"
        ) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(p) {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let budget = (3500 - total_chars).min(1500);
            let clipped: String = trimmed.chars().take(budget).collect();
            let more = trimmed.chars().count() > clipped.chars().count();
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("文件");
            out.push_str(&format!(
                "\n【{} 内容预览】\n{}{}\n",
                fname,
                clipped,
                if more { "\n...（更多内容请直接读取上方路径）" } else { "" }
            ));
            total_chars += clipped.chars().count();
            excerpts_added += 1;
        }
    }
    out
}

pub fn path_to_antigravity_file_uri(path: &Path) -> String {
    let norm = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();
    let stripped = norm.strip_prefix(r"\\?\").unwrap_or(&norm).replace('\\', "/");
    let mut out = String::from("file:///");
    let mut chars = stripped.chars().peekable();
    // Drive letter like `D:/...` -> `d%3A/...`
    if let Some(first) = chars.next() {
        if chars.peek() == Some(&':') {
            out.push(first.to_ascii_lowercase());
            out.push_str("%3A");
            chars.next();
        } else if first != '/' {
            encode_uri_char(first, &mut out);
        }
    }
    for ch in chars {
        encode_uri_char(ch, &mut out);
    }
    out
}

fn encode_uri_char(ch: char, out: &mut String) {
    if ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.' | '~') {
        out.push(ch);
    } else {
        let mut buf = [0u8; 4];
        for b in ch.encode_utf8(&mut buf).as_bytes() {
            out.push_str(&format!("%{:02X}", b));
        }
    }
}

#[cfg(target_os = "windows")]
fn relocate_dir_cross_volume(src: &Path, dst: &Path) -> Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    copy_dir_all(src, dst)?;
    if dst.join("Antigravity.exe").exists() {
        // Best-effort cleanup of C-drive copy so user's C drive stays clean
        let _ = std::fs::remove_dir_all(src);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Write live local control bridge discovery file (`<install_dir>/data/bridge.json`) so internal Antigravity
/// and duplicate launches can authenticate and invoke Easy2AGY's local control APIs cleanly.
pub fn write_local_bridge_manifest(
    install_dir: &Path,
    port: u16,
    token: &str,
    workspace_dir: &Path,
) {
    let data_dir = install_dir.join("data");
    let _ = std::fs::create_dir_all(&data_dir);
    let payload = serde_json::json!({
        "schema": "easy2agy.bridge.v3",
        "version": crate::APP_VERSION,
        "pid": std::process::id(),
        "url": format!("http://127.0.0.1:{}", port),
        "token": token,
        "header": "X-Easy2AGY-Token",
        "workspace": workspace_dir.display().to_string(),
        "endpoints": [
            "POST /api/app/show",
            "GET  /api/engineering/schema",
            "POST /api/engineering/invoke",
            "GET  /api/cu/windows",
            "POST /api/cu/inspect",
            "POST /api/cu/screenshot",
            "POST /api/cu/act",
            "POST /api/agent/gemini/open",
            "POST /api/agent/translate/open",
            "POST /api/agent/notebooklm/open",
            "POST /api/agent/ui/control",
            "GET  /api/agent/windows",
            "POST /api/agent/windows/action",
            "POST /api/agent/proxy/heal",
            "GET  /api/agent/logs",
            "POST /api/agent/quota"
        ]
    });
    let json_text = serde_json::to_string_pretty(&payload).unwrap_or_default();
    let _ = std::fs::write(data_dir.join("bridge.json"), &json_text);
    if let Some(local_data) = dirs::data_local_dir() {
        let dir = local_data.join("Easy2AGY");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("active_bridge.json"), &json_text);
    }
}

/// Inspect a single log line for quota exhaustion OR membership/subscription expiry signals.
pub fn classify_quota_or_membership_line(line: &str) -> Option<(String, String, Option<String>)> {
    use std::sync::OnceLock;
    static RE_MEMBERSHIP: OnceLock<Regex> = OnceLock::new();
    static RE_QUOTA: OnceLock<Regex> = OnceLock::new();
    static RE_RESET: OnceLock<Regex> = OnceLock::new();

    let re_membership = RE_MEMBERSHIP.get_or_init(|| {
        Regex::new(
            r"(?i)(subscription\s*(expired|ended|inactive|required|not\s+found|cancelled|canceled)|membership\s*(expired|ended|inactive|cancelled|canceled)|google\s*one.*(expired|ended|inactive|not\s+active)|ai\s*(pro|ultra).*(expired|ended|inactive)|no\s+active\s+(subscription|plan|membership)|plan\s*(expired|downgraded|inactive)|entitlement\s*(expired|missing|revoked)|会员.*(过期|失效|到期|结束)|权益.*(失效|过期|到期|不足))"
        ).unwrap()
    });
    let re_quota = RE_QUOTA.get_or_init(|| {
        Regex::new(
            r"(?i)(quota\s*(limit|exceeded|exhausted)|RESOURCE_EXHAUSTED|usage\s+limit\s+reached|rate_limit_exceeded|out\s+of\s+quota|insufficient\s*(quota|credits?)|credits?\s*(exhausted|depleted|insufficient)|额度.*(不足|上限|用完|耗尽))"
        ).unwrap()
    });
    let re_reset = RE_RESET.get_or_init(|| {
        Regex::new(r"(?i)(reset\s+in\s+[0-9a-zA-Z\s:]+|try\s+again\s+in\s+[0-9a-zA-Z\s:]+)").unwrap()
    });

    if re_membership.is_match(line) {
        return Some((
            "membership".to_string(),
            "检测到当前账号会员权益已失效或过期".to_string(),
            Some("可用当前账号直接发邮件给 quiverken1@gmail.com 反馈处理".to_string()),
        ));
    }
    if re_quota.is_match(line) {
        let reset_hint = re_reset
            .find(line)
            .map(|m| m.as_str().to_string())
            .or_else(|| Some("稍后将自动恢复 · 可先用 Gemini 或发邮件反馈".to_string()));
        return Some((
            "quota".to_string(),
            "Antigravity 当前周期额度已达上限".to_string(),
            reset_hint,
        ));
    }
    None
}

/// Passively inspect recent official Antigravity local log files (read-only) for quota/membership signals.
pub fn detect_agy_quota_from_logs() -> AgyQuotaStatus {
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    if let Some(roaming) = dirs::config_dir() {
        candidate_dirs.push(roaming.join("Antigravity").join("logs"));
    }
    if let Some(home) = dirs::home_dir() {
        candidate_dirs.push(home.join(".gemini").join("antigravity").join("logs"));
    }

    let cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(3 * 3600))
        .unwrap_or(std::time::UNIX_EPOCH);

    for dir in candidate_dirs {
        if !dir.exists() {
            continue;
        }
        if let Some(hit) = scan_dir_for_quota(&dir, cutoff, 0) {
            return hit;
        }
    }
    AgyQuotaStatus::default()
}

fn scan_dir_for_quota(
    dir: &Path,
    cutoff: std::time::SystemTime,
    depth: usize,
) -> Option<AgyQuotaStatus> {
    if depth > 2 {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(hit) = scan_dir_for_quota(&p, cutoff, depth + 1) {
                return Some(hit);
            }
        } else if let Ok(meta) = p.metadata() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "log" | "txt" | "jsonl") {
                if let Ok(mtime) = meta.modified() {
                    if mtime >= cutoff {
                        files.push((mtime, p));
                    }
                }
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().take(4) {
        if let Ok(bytes) = read_file_tail(&path, 24 * 1024) {
            let text = String::from_utf8_lossy(&bytes);
            if let Some((kind, message, reset_hint)) =
                text.lines().rev().find_map(classify_quota_or_membership_line)
            {
                return Some(AgyQuotaStatus {
                    limit_reached: true,
                    kind: Some(kind),
                    source: Some("antigravity".to_string()),
                    message: Some(message),
                    reset_hint,
                    detected_at: Some(chrono::Local::now().format("%H:%M").to_string()),
                });
            }
        }
    }
    None
}

fn read_file_tail(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len > max_bytes {
        f.seek(SeekFrom::End(-(max_bytes as i64)))?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    Ok(buf)
}

pub fn launch_antigravity(exe_path: &Path, proxy_port: Option<u16>, workspace_dir: Option<&Path>) -> Result<()> {
    if !exe_path.exists() {
        bail!("未找到 Antigravity 客户端，请先点击安装或一键体检修复。");
    }

    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new(exe_path);
        // Enable Chromium accessibility tree so UI Automation / Computer-Use can locate elements inside Antigravity
        cmd.arg("--force-renderer-accessibility");
        if let Some(port) = proxy_port {
            let proxy_url = format!("http://127.0.0.1:{}", port);
            cmd.env("HTTP_PROXY", &proxy_url)
                .env("HTTPS_PROXY", &proxy_url)
                .env("ALL_PROXY", &proxy_url)
                .env("http_proxy", &proxy_url)
                .env("https_proxy", &proxy_url)
                .env("NO_PROXY", "localhost,127.0.0.1,::1,*.local");
        }
        if let Some(ws) = workspace_dir {
            if ws.exists() {
                // Set working directory to family workspace without passing a positional folder arg
                // (Google Antigravity 2.x loads projects from ~/.gemini/config/projects & app_storage.json;
                // passing a positional directory path is unnecessary and can confuse Electron cold start).
                cmd.current_dir(ws);
            }
        }
        cmd.spawn()
            .with_context(|| format!("无法启动 Antigravity：{}", exe_path.display()))?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let mut cmd = Command::new("open");
        cmd.args(["-a", &exe_path.display().to_string()]);
        if let Some(ws) = workspace_dir {
            if ws.exists() {
                cmd.arg(ws);
            }
        }
        if let Some(port) = proxy_port {
            let proxy_url = format!("http://127.0.0.1:{}", port);
            cmd.env("HTTP_PROXY", &proxy_url)
                .env("HTTPS_PROXY", &proxy_url)
                .env("ALL_PROXY", &proxy_url)
                .env("NO_PROXY", "localhost,127.0.0.1,::1,*.local");
        }
        cmd.spawn()
            .with_context(|| format!("无法启动 Antigravity：{}", exe_path.display()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert_eq!(compare_semver("2.42.0", "2.39.0"), 1);
        assert_eq!(compare_semver("2.39.0", "2.39.0"), 0);
        assert_eq!(compare_semver("2.38.5", "2.39.0"), -1);
        assert_eq!(compare_semver("v2.42.0.0", "2.42.0"), 0);
    }

    #[test]
    fn file_uri_encodes_drive_and_unicode() {
        let u = path_to_antigravity_file_uri(Path::new(r"D:\Easy2AGY_App\我的AI工作区"));
        assert!(u.starts_with("file:///d%3A/Easy2AGY_App/"));
        assert!(!u.contains('\\'));
    }

    #[test]
    fn project_id_is_valid_hex_uuid() {
        let re = Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap();
        assert!(re.is_match(EASY2AGY_PROJECT_ID));
        assert!(!re.is_match(LEGACY_INVALID_PROJECT_ID));
    }

    #[test]
    fn update_app_storage_handles_fresh_and_legacy_entries() {
        let tmp = std::env::temp_dir().join(format!("e2agy_storage_test_{}", rand::random::<u32>()));
        let projects_dir = tmp.join("projects");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::write(projects_dir.join(format!("{}.json", EASY2AGY_PROJECT_ID)), "{}").unwrap();

        let storage = tmp.join("Antigravity").join("app_storage.json");
        // Fresh file doesn't exist yet
        update_app_storage_json_for_project(&storage, &projects_dir, EASY2AGY_PROJECT_ID, false).unwrap();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        assert_eq!(v["new-convo-last-selected-project"].as_str(), Some(EASY2AGY_PROJECT_ID));
        assert_eq!(v["lastCreatedProjectId"].as_str(), Some(EASY2AGY_PROJECT_ID));
        assert_eq!(v["new-convo-magic-workspace-selected"].as_str(), Some("false"));

        // Existing file with legacy invalid ID gets cleaned up
        let legacy_json = serde_json::json!({
            "projectsOrder": serde_json::to_string(&vec![LEGACY_INVALID_PROJECT_ID, "keep-me"]).unwrap(),
            "new-convo-last-selected-project": LEGACY_INVALID_PROJECT_ID,
            "lastCreatedProjectId": LEGACY_INVALID_PROJECT_ID
        });
        std::fs::write(&storage, serde_json::to_string(&legacy_json).unwrap()).unwrap();
        update_app_storage_json_for_project(&storage, &projects_dir, EASY2AGY_PROJECT_ID, true).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        let order: Vec<String> = serde_json::from_str(v2["projectsOrder"].as_str().unwrap()).unwrap();
        assert!(!order.contains(&LEGACY_INVALID_PROJECT_ID.to_string()));
        assert_eq!(order[0], EASY2AGY_PROJECT_ID);
        assert_eq!(v2["new-convo-last-selected-project"].as_str(), Some(EASY2AGY_PROJECT_ID));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deeplink_encodes_chinese_prompt() {
        let dl = build_antigravity_open_deeplink("帮我总结报告");
        assert!(dl.starts_with("antigravity://open?prompt="));
        assert!(!dl.contains(' '));
        assert!(dl.contains('%'));
    }

    #[test]
    fn parse_command_exe_path_handles_quoted_and_unquoted() {
        let quoted = r#""C:\Users\ken\AppData\Local\Programs\antigravity\Antigravity.exe" "%1""#;
        assert_eq!(
            parse_command_exe_path(quoted),
            Some(PathBuf::from(r"C:\Users\ken\AppData\Local\Programs\antigravity\Antigravity.exe"))
        );
        let unquoted = r"C:\Program Files\Antigravity\Antigravity.exe %1";
        assert_eq!(
            parse_command_exe_path(unquoted),
            Some(PathBuf::from(r"C:\Program Files\Antigravity\Antigravity.exe"))
        );
        assert_eq!(parse_command_exe_path("   "), None);
    }

    #[test]
    fn deeplink_caps_long_chinese_prompts() {
        let long_prompt: String = "帮".repeat(1200);
        let dl = build_antigravity_open_deeplink(&long_prompt);
        assert!(dl.starts_with("antigravity://open?prompt="));
        assert!(dl.ends_with("..."));
        // 450 Chinese chars * 9 bytes percent-encoded + prefix + "..." < 4200
        assert!(dl.len() < 4200, "Expected capped deeplink len < 4200, got {}", dl.len());
    }

    #[test]
    fn app_storage_locks_family_project_on_fresh_or_magic_or_cli_default() {
        let tmp = std::env::temp_dir().join(format!("e2agy_lock_proj_{}", rand::random::<u32>()));
        let projects_dir = tmp.join("projects");
        std::fs::create_dir_all(&projects_dir).unwrap();
        std::fs::write(projects_dir.join(format!("{}.json", EASY2AGY_PROJECT_ID)), "{}").unwrap();
        // Sidecar, outside-of-project, and default-cli-project do NOT count as user projects
        std::fs::write(projects_dir.join("outside-of-project.json"), "{}").unwrap();
        std::fs::write(projects_dir.join("default-cli-project.json"), "{}").unwrap();
        std::fs::write(
            projects_dir.join("sidecar-1.json"),
            r#"{"id":"sidecar-1","sidecar":{"sidecarId":"foo"}}"#,
        )
        .unwrap();

        let storage = tmp.join("Antigravity").join("app_storage.json");
        // Fresh PC with magic workspace enabled -> locks to EASY2AGY_PROJECT_ID even with select_as_active = false
        std::fs::create_dir_all(storage.parent().unwrap()).unwrap();
        std::fs::write(
            &storage,
            serde_json::json!({
                "new-convo-last-selected-project": "default-cli-project",
                "new-convo-magic-workspace-selected": "true"
            })
            .to_string(),
        )
        .unwrap();
        update_app_storage_json_for_project(&storage, &projects_dir, EASY2AGY_PROJECT_ID, false).unwrap();
        let v1: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        assert_eq!(v1["new-convo-last-selected-project"].as_str(), Some(EASY2AGY_PROJECT_ID));
        assert_eq!(v1["new-convo-magic-workspace-selected"].as_str(), Some("false"));
        assert_eq!(v1["lastCreatedProjectId"].as_str(), Some(EASY2AGY_PROJECT_ID));

        // Dev PC with another real user project and magic=false -> preserves dev's selected project when select_as_active=false
        let dev_id = "c605b9dc-6741-4095-850b-14385e3a3ddb";
        std::fs::write(
            projects_dir.join(format!("{}.json", dev_id)),
            r#"{"id":"c605b9dc-6741-4095-850b-14385e3a3ddb","name":"DevProject"}"#,
        )
        .unwrap();
        std::fs::write(
            &storage,
            serde_json::json!({
                "new-convo-last-selected-project": dev_id,
                "new-convo-magic-workspace-selected": "false",
                "lastCreatedProjectId": dev_id
            })
            .to_string(),
        )
        .unwrap();
        update_app_storage_json_for_project(&storage, &projects_dir, EASY2AGY_PROJECT_ID, false).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        assert_eq!(v2["new-convo-last-selected-project"].as_str(), Some(dev_id));

        // Magic workspace true overrides even on multi-project machine
        std::fs::write(
            &storage,
            serde_json::json!({
                "new-convo-last-selected-project": dev_id,
                "new-convo-magic-workspace-selected": "true",
                "lastCreatedProjectId": dev_id
            })
            .to_string(),
        )
        .unwrap();
        update_app_storage_json_for_project(&storage, &projects_dir, EASY2AGY_PROJECT_ID, false).unwrap();
        let v3: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&storage).unwrap()).unwrap();
        assert_eq!(v3["new-convo-last-selected-project"].as_str(), Some(EASY2AGY_PROJECT_ID));
        assert_eq!(v3["new-convo-magic-workspace-selected"].as_str(), Some("false"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn classify_quota_and_membership_lines() {
        let q = classify_quota_or_membership_line("ERROR: RESOURCE_EXHAUSTED quota exceeded, reset in 2h").unwrap();
        assert_eq!(q.0, "quota");
        assert!(q.2.as_deref().unwrap_or("").contains("reset in 2h"));

        let m = classify_quota_or_membership_line("WARN: Google One AI Pro membership expired for account").unwrap();
        assert_eq!(m.0, "membership");
        assert!(m.1.contains("会员权益"));

        let m2 = classify_quota_or_membership_line("status: no active subscription found").unwrap();
        assert_eq!(m2.0, "membership");

        assert!(classify_quota_or_membership_line("INFO: connected smoothly to workspace").is_none());
    }
}
