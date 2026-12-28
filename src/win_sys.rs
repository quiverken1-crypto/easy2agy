use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static ACTIVE_PROXY_BACKUP: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub fn register_active_proxy_backup(backup_path: &Path) {
    let lock = ACTIVE_PROXY_BACKUP.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = lock.lock() {
        *g = Some(backup_path.to_path_buf());
    }
}

pub fn emergency_restore_registered_proxy() {
    let backup = ACTIVE_PROXY_BACKUP
        .get()
        .and_then(|m| m.lock().ok().and_then(|g| g.clone()));
    if let Some(path) = backup {
        if path.exists() {
            let _ = restore_system_proxy(&path);
            return;
        }
        // Even if backup file wasn't created yet or already removed, verify proxy isn't stuck on dead Easy2AGY port
        recover_stale_proxy_if_needed(&path);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveInfo {
    pub letter: String,
    pub suggested_path: String,
    pub free_gb: f64,
    pub total_gb: f64,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyBackup {
    pub proxy_enable: u32,
    pub proxy_server: Option<String>,
    pub proxy_override: Option<String>,
    pub active_easy2agy_port: u16,
    #[serde(default)]
    pub mac_services: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrentSystemProxy {
    pub enabled: bool,
    pub server: String,
    pub override_list: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorWorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdaptiveWindowSpec {
    pub logical_w: f64,
    pub logical_h: f64,
    pub min_w: f64,
    pub min_h: f64,
    pub pos_x: i32,
    pub pos_y: i32,
    pub sidecar_w: f64,
    pub notebook_w: f64,
    pub notebook_h: f64,
    pub browser_w: f64,
    pub browser_h: f64,
}

pub const MAIN_WINDOW_ASPECT_RATIO: f64 = 16.0 / 9.0;

/// Constrain a Win32 `WM_SIZING` rectangle `(left, top, right, bottom)` to an exact 16:9 aspect
/// ratio while anchoring the opposite edge/corner fixed.
pub fn constrain_rect_to_16_9(
    edge: u32,
    rect: (i32, i32, i32, i32),
    min_w: i32,
    min_h: i32,
) -> (i32, i32, i32, i32) {
    let min_w = min_w.max(320);
    let min_h = ((min_w as f64) / MAIN_WINDOW_ASPECT_RATIO)
        .round()
        .max(min_h.max(180) as f64) as i32;
    let (mut left, mut top, mut right, mut bottom) = rect;
    let w = (right - left).max(min_w);
    let h = (bottom - top).max(min_h);

    match edge {
        // WMSZ_LEFT (1) / WMSZ_RIGHT (2): width drives height
        1 => {
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            left = right - new_w;
            bottom = top + new_h;
        }
        2 => {
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            right = left + new_w;
            bottom = top + new_h;
        }
        // WMSZ_TOP (3) / WMSZ_BOTTOM (6): height drives width
        3 => {
            let new_h = h.max(min_h);
            let new_w = ((new_h as f64) * MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            top = bottom - new_h;
            right = left + new_w;
        }
        6 => {
            let new_h = h.max(min_h);
            let new_w = ((new_h as f64) * MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            bottom = top + new_h;
            right = left + new_w;
        }
        // Corners: width drives height, opposite corner stays anchored
        4 => {
            // WMSZ_TOPLEFT
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            left = right - new_w;
            top = bottom - new_h;
        }
        5 => {
            // WMSZ_TOPRIGHT
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            right = left + new_w;
            top = bottom - new_h;
        }
        7 => {
            // WMSZ_BOTTOMLEFT
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            left = right - new_w;
            bottom = top + new_h;
        }
        _ => {
            // WMSZ_BOTTOMRIGHT (8) or fallback
            let new_w = w.max(min_w);
            let new_h = ((new_w as f64) / MAIN_WINDOW_ASPECT_RATIO).round() as i32;
            right = left + new_w;
            bottom = top + new_h;
        }
    }
    (left, top, right, bottom)
}

/// Compute harmonious, resolution- & DPI-adaptive window dimensions locked to exact **16:9**
/// aspect ratio (`16*k × 9*k`) and centered position from the physical monitor work area.
pub fn compute_adaptive_window_geometry(area: MonitorWorkArea) -> AdaptiveWindowSpec {
    let sf = area.scale_factor.clamp(1.0, 4.0);
    let work_w = (area.width as f64 / sf).max(640.0);
    let work_h = (area.height as f64 / sf).max(400.0);

    // Sleek adaptive fill ratios across 720p, 1080p, 2.8K@200%, 2K, 4K, and ultrawide
    // while strictly honoring exact 16:9 widescreen proportions.
    let height_fill = if work_h <= 760.0 {
        0.72
    } else if work_h <= 960.0 {
        0.64
    } else if work_h <= 1160.0 {
        0.60
    } else if work_h <= 1500.0 {
        0.54
    } else {
        0.46
    };
    let width_fill = if work_w <= 1366.0 {
        0.66
    } else if work_w <= 1600.0 {
        0.61
    } else if work_w <= 2000.0 {
        0.55
    } else if work_w <= 2800.0 {
        0.48
    } else {
        0.38
    };

    let margin_w = if work_w <= 1100.0 { 24.0 } else { 48.0 };
    let margin_h = if work_h <= 720.0 { 20.0 } else { 44.0 };
    let max_w = (work_w - margin_w).max(640.0);
    let max_h = (work_h - margin_h).max(360.0);
    let max_16_9_w = max_w.min(max_h * MAIN_WINDOW_ASPECT_RATIO);

    let desired_w = (work_w * width_fill)
        .min(work_h * height_fill * MAIN_WINDOW_ASPECT_RATIO)
        .clamp(720.0, 1440.0)
        .min(max_16_9_w);

    // Snap to exact integer multiple of 16x9 so logical_w / logical_h == 16 / 9 identically
    let max_k = (max_16_9_w / 16.0).floor().max(40.0);
    let k = (desired_w / 16.0).round().clamp(40.0, max_k);
    let logical_w = k * 16.0;
    let logical_h = k * 9.0;

    let min_k = 45.0_f64.min(k);
    let min_w = min_k * 16.0;
    let min_h = min_k * 9.0;

    let phys_w = (logical_w * sf).round() as i32;
    let phys_h = (logical_h * sf).round() as i32;
    let pos_x = area.x + ((area.width as i32 - phys_w) / 2).max(0);
    let pos_y = area.y + ((area.height as i32 - phys_h) / 2).max(0);

    let sidecar_w = (work_w * 0.27)
        .clamp(370.0, 500.0)
        .min((work_w - logical_w + 180.0).max(360.0))
        .round();
    let notebook_w = (work_w * 0.64).clamp(760.0, 1320.0).min(max_w).round();
    let notebook_h = (work_h * 0.76).clamp(540.0, 960.0).min(max_h).round();
    let browser_w = (work_w * 0.70).clamp(820.0, 1440.0).min(max_w).round();
    let browser_h = (work_h * 0.80).clamp(560.0, 1000.0).min(max_h).round();

    AdaptiveWindowSpec {
        logical_w,
        logical_h,
        min_w,
        min_h,
        pos_x,
        pos_y,
        sidecar_w,
        notebook_w,
        notebook_h,
        browser_w,
        browser_h,
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct RunningProcesses {
    pub antigravity_running: bool,
    pub other_proxies: Vec<String>,
}

pub fn pick_folder_dialog(initial: Option<&Path>) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new().set_title("请选择 Easy2AGY 和 Antigravity 的存放位置");
    if let Some(dir) = initial {
        if dir.exists() {
            dlg = dlg.set_directory(dir);
        } else if let Some(parent) = dir.parent() {
            if parent.exists() {
                dlg = dlg.set_directory(parent);
            }
        }
    }
    dlg.pick_folder()
}

pub fn pick_save_exe_dialog(default_name: &str) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new()
        .set_title("选择家人专属安装包的保存位置")
        .set_file_name(default_name);
    #[cfg(target_os = "windows")]
    {
        dlg = dlg.add_filter("Windows 应用程序 (*.exe)", &["exe"]);
    }
    dlg.save_file()
}

pub fn pick_mihomo_file_dialog() -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new().set_title("选择 Mihomo 内核文件");
    #[cfg(target_os = "windows")]
    {
        dlg = dlg.add_filter("Mihomo 内核 (*.exe, *.zip)", &["exe", "zip"]);
    }
    dlg.pick_file()
}

pub fn pick_files_dialog(title: &str) -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .pick_files()
        .unwrap_or_default()
}

pub fn pick_folder_with_title(title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

/// Validate chosen installation directory (creatable, writable, enough free space).
pub fn validate_install_dir(path: &Path) -> Result<f64> {
    if path.as_os_str().is_empty() {
        bail!("请先选择一个安装文件夹。");
    }
    std::fs::create_dir_all(path).with_context(|| {
        format!(
            "无法在「{}」创建文件夹，可能缺少写入权限，建议换到用户目录或非系统盘。",
            path.display()
        )
    })?;
    let probe = path.join(".easy2agy_write_probe");
    std::fs::write(&probe, b"ok").with_context(|| {
        format!(
            "文件夹「{}」没有写入权限，请换一个个人文件夹。",
            path.display()
        )
    })?;
    let _ = std::fs::remove_file(&probe);

    let free_gb = get_free_space_gb(path).unwrap_or(10.0);
    if free_gb < 1.5 {
        bail!(
            "该磁盘剩余空间不足（仅剩 {:.1} GB），安装 Antigravity 至少需要 1.5 GB 以上空间，请换一个空间更大的位置。",
            free_gb
        );
    }
    Ok(free_gb)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalProxyInfo {
    pub app_name: String,
    pub server: String,
    pub port: Option<u16>,
    pub reachable: bool,
}

/// Parse a local loopback proxy port from a Windows/macOS system proxy server string
/// (supports `"127.0.0.1:7897"`, `"http=127.0.0.1:7897;https=127.0.0.1:7897"`, `"localhost:7890"`).
pub fn parse_local_proxy_port(server: &str) -> Option<u16> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    for segment in trimmed.split(';') {
        let seg = segment.trim();
        let addr = seg.split_once('=').map(|(_, v)| v.trim()).unwrap_or(seg);
        let addr = addr
            .strip_prefix("http://")
            .or_else(|| addr.strip_prefix("https://"))
            .or_else(|| addr.strip_prefix("socks5://"))
            .unwrap_or(addr);
        if let Some((host, port_s)) = addr.rsplit_once(':') {
            let h = host.trim().to_ascii_lowercase();
            if matches!(h.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
                if let Ok(port) = port_s.trim().parse::<u16>() {
                    if port > 0 {
                        return Some(port);
                    }
                }
            }
        }
    }
    None
}

/// Parse `verge_mixed_port:` from a Clash Verge Rev `verge.yaml` snippet (if configured).
pub fn parse_verge_mixed_port(yaml_text: &str) -> Option<u16> {
    for line in yaml_text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("verge_mixed_port:") {
            let val = rest.split('#').next().unwrap_or("").trim().trim_matches('"').trim_matches('\'');
            if let Ok(p) = val.parse::<u16>() {
                if p > 0 {
                    return Some(p);
                }
            }
        }
    }
    None
}

fn detect_clash_verge_configured_port() -> Option<u16> {
    let mut candidates = Vec::new();
    if let Some(cfg) = dirs::config_dir() {
        candidates.push(cfg.join("io.github.clash-verge-rev.clash-verge-rev").join("verge.yaml"));
        candidates.push(cfg.join("clash-verge").join("verge.yaml"));
    }
    for p in candidates {
        if let Ok(txt) = std::fs::read_to_string(&p) {
            if let Some(port) = parse_verge_mixed_port(&txt) {
                return Some(port);
            }
        }
    }
    None
}

/// True when the OS system proxy is currently owned by a non-Easy2AGY proxy client (e.g. Clash Verge),
/// meaning `restore_system_proxy` MUST NOT overwrite or disable it.
pub fn should_preserve_external_system_proxy(cur: &CurrentSystemProxy) -> bool {
    cur.enabled && !cur.server.trim().is_empty() && !looks_like_easy2agy_proxy(&cur.server)
}

/// Detect whether another local proxy client (Clash Verge, Clash for Windows, FlClash, Mihomo Party,
/// v2rayN, etc.) is already actively running and serving a healthy proxy or TUN interface.
/// Returns `Some(ExternalProxyInfo)` when Easy2AGY should coexist peacefully instead of hijacking
/// system proxy or starting a duplicate Mihomo core.
pub fn detect_active_external_proxy() -> Option<ExternalProxyInfo> {
    let procs = detect_running_processes();
    let sys = read_current_system_proxy().ok();

    // Case 1: System proxy is already enabled and points to a non-Easy2AGY proxy server
    if let Some(ref cur) = sys {
        if should_preserve_external_system_proxy(cur) {
            let port_opt = parse_local_proxy_port(&cur.server);
            let reachable = port_opt
                .map(|p| {
                    std::net::TcpStream::connect_timeout(
                        &std::net::SocketAddr::from(([127, 0, 0, 1], p)),
                        std::time::Duration::from_millis(250),
                    )
                    .is_ok()
                })
                .unwrap_or(true);
            if reachable || !procs.other_proxies.is_empty() {
                let app_name = procs
                    .other_proxies
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "本机代理软件".to_string());
                return Some(ExternalProxyInfo {
                    app_name,
                    server: cur.server.clone(),
                    port: port_opt,
                    reachable,
                });
            }
        }
    }

    // Case 2: External Clash/proxy process is running (e.g. TUN mode or non-system-proxy mode)
    if !procs.other_proxies.is_empty() {
        let app_name = procs.other_proxies.join(" / ");
        // Probe Clash Verge configured port (if any) + common Clash / v2rayN local mixed ports
        let mut candidate_ports: Vec<u16> = Vec::with_capacity(8);
        if let Some(vp) = detect_clash_verge_configured_port() {
            candidate_ports.push(vp);
        }
        for &p in &[7897u16, 7890, 7891, 10808, 10809, 2080, 20171] {
            if !candidate_ports.contains(&p) {
                candidate_ports.push(p);
            }
        }
        let mut found_port = None;
        for p in candidate_ports {
            if std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], p)),
                std::time::Duration::from_millis(120),
            )
            .is_ok()
            {
                found_port = Some(p);
                break;
            }
        }
        return Some(ExternalProxyInfo {
            app_name,
            server: found_port
                .map(|p| format!("127.0.0.1:{}", p))
                .unwrap_or_else(|| "TUN / 系统路由".to_string()),
            port: found_port,
            reachable: true,
        });
    }

    None
}

pub fn looks_like_easy2agy_proxy(server: &str) -> bool {
    let s = server.trim().to_ascii_lowercase();
    if let Some(port_str) = s.strip_prefix("127.0.0.1:") {
        if let Ok(p) = port_str.parse::<u16>() {
            return (17890..=17940).contains(&p);
        }
    }
    false
}

pub fn recover_stale_proxy_if_needed(backup_path: &Path) -> bool {
    if backup_path.exists() {
        return restore_system_proxy(backup_path).is_ok();
    }
    if let Ok(cur) = read_current_system_proxy() {
        if cur.enabled && looks_like_easy2agy_proxy(&cur.server) {
            let port_listening = std::net::TcpStream::connect(&cur.server).is_ok();
            if !port_listening {
                return restore_system_proxy(backup_path).is_ok();
            }
        }
    }
    false
}

// ============================================================================
// WINDOWS 10 / 11 (x64 & ARM64) IMPLEMENTATION
// ============================================================================
#[cfg(target_os = "windows")]
mod platform_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    const INTERNET_SETTINGS_PATH: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    const RUN_ONCE_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
    const RUN_ONCE_VALUE: &str = "Easy2AGY_ProxyRecover";
    const PROXY_OVERRIDE_LIST: &str = "localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;*.local;*.cn;<local>";

    fn strip_verbatim(p: &Path) -> PathBuf {
        let s = p.display().to_string();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{}", rest))
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            PathBuf::from(rest)
        } else {
            p.to_path_buf()
        }
    }

    fn set_proxy_recovery_runonce(backup_path: &Path) {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let exe_clean = strip_verbatim(&exe);
        let bak_clean = strip_verbatim(backup_path);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok((key, _)) = hkcu.create_subkey(RUN_ONCE_PATH) {
            let cmd = format!(
                "\"{}\" --recover-proxy \"{}\"",
                exe_clean.display(),
                bak_clean.display()
            );
            let _ = key.set_value(RUN_ONCE_VALUE, &cmd);
        }
    }

    fn clear_proxy_recovery_runonce() {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) = hkcu.open_subkey_with_flags(RUN_ONCE_PATH, KEY_WRITE) {
            let _ = key.delete_value(RUN_ONCE_VALUE);
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn list_candidate_drives() -> Vec<DriveInfo> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
        };
        const DRIVE_FIXED: u32 = 3;

        let mask = unsafe { GetLogicalDrives() };
        let mut drives = Vec::new();
        for i in 0..26u32 {
            if (mask & (1 << i)) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{}:\\", letter);
            let root_w = to_wide(&root);
            let dtype = unsafe { GetDriveTypeW(root_w.as_ptr()) };
            if dtype != DRIVE_FIXED {
                continue;
            }
            let mut free_avail: u64 = 0;
            let mut total_bytes: u64 = 0;
            let mut total_free: u64 = 0;
            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    root_w.as_ptr(),
                    &mut free_avail,
                    &mut total_bytes,
                    &mut total_free,
                )
            };
            if ok == 0 {
                continue;
            }
            let free_gb = free_avail as f64 / (1024.0 * 1024.0 * 1024.0);
            let total_gb = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            let suggested_path = if letter == 'C' {
                dirs::data_local_dir()
                    .map(|d| d.join("Easy2AGY_App").display().to_string())
                    .unwrap_or_else(|| r"C:\Easy2AGY_App".to_string())
            } else {
                format!(r"{}:\Easy2AGY_App", letter)
            };
            drives.push(DriveInfo {
                letter: format!("{}:", letter),
                suggested_path,
                free_gb: (free_gb * 10.0).round() / 10.0,
                total_gb: (total_gb * 10.0).round() / 10.0,
                recommended: false,
            });
        }

        let best_non_c = drives
            .iter()
            .enumerate()
            .filter(|(_, d)| !d.letter.eq_ignore_ascii_case("C:") && d.free_gb >= 3.0)
            .max_by(|(_, a), (_, b)| {
                a.free_gb
                    .partial_cmp(&b.free_gb)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(idx, _)| idx);

        if let Some(idx) = best_non_c {
            drives[idx].recommended = true;
        } else if let Some(first) = drives.first_mut() {
            first.recommended = true;
        }
        drives
    }

    pub fn get_free_space_gb(path: &Path) -> Option<f64> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut target = path.to_path_buf();
        while !target.exists() {
            if let Some(parent) = target.parent() {
                target = parent.to_path_buf();
            } else {
                break;
            }
        }
        let w = to_wide(&target.display().to_string());
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                w.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        };
        if ok == 0 {
            return None;
        }
        Some((free_avail as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0)
    }

    fn notify_system_proxy_changed() {
        use windows_sys::Win32::Networking::WinInet::{
            InternetSetOptionW, INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED,
        };
        unsafe {
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_SETTINGS_CHANGED,
                std::ptr::null_mut(),
                0,
            );
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_REFRESH,
                std::ptr::null_mut(),
                0,
            );
        }
    }

    pub fn read_current_system_proxy() -> Result<CurrentSystemProxy> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(INTERNET_SETTINGS_PATH, KEY_READ)
            .context("无法读取 Windows 代理设置")?;
        let enable: u32 = key.get_value("ProxyEnable").unwrap_or(0);
        let server: String = key.get_value("ProxyServer").unwrap_or_default();
        let override_list: String = key.get_value("ProxyOverride").unwrap_or_default();
        Ok(CurrentSystemProxy {
            enabled: enable != 0,
            server,
            override_list,
        })
    }

    pub fn enable_system_proxy(port: u16, backup_path: &Path) -> Result<()> {
        let current = read_current_system_proxy()?;
        if !backup_path.exists() {
            let backup = if looks_like_easy2agy_proxy(&current.server) {
                ProxyBackup {
                    proxy_enable: 0,
                    proxy_server: None,
                    proxy_override: None,
                    active_easy2agy_port: port,
                    mac_services: Vec::new(),
                }
            } else {
                ProxyBackup {
                    proxy_enable: if current.enabled { 1 } else { 0 },
                    proxy_server: if current.server.is_empty() {
                        None
                    } else {
                        Some(current.server.clone())
                    },
                    proxy_override: if current.override_list.is_empty() {
                        None
                    } else {
                        Some(current.override_list.clone())
                    },
                    active_easy2agy_port: port,
                    mac_services: Vec::new(),
                }
            };
            if let Some(parent) = backup_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(backup_path, serde_json::to_string_pretty(&backup)?)?;
        }

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(INTERNET_SETTINGS_PATH, KEY_WRITE)
            .context("无法写入 Windows 系统代理设置")?;
        key.set_value("ProxyEnable", &1u32)?;
        key.set_value("ProxyServer", &format!("127.0.0.1:{}", port))?;
        key.set_value("ProxyOverride", &PROXY_OVERRIDE_LIST)?;
        notify_system_proxy_changed();
        register_active_proxy_backup(backup_path);
        set_proxy_recovery_runonce(backup_path);
        Ok(())
    }

    pub fn restore_system_proxy(backup_path: &Path) -> Result<()> {
        clear_proxy_recovery_runonce();
        // NEVER overwrite or disable another proxy client's active system proxy (e.g., user started Clash Verge
        // while Easy2AGY was running and Clash Verge took over system proxy).
        if let Ok(cur) = read_current_system_proxy() {
            if should_preserve_external_system_proxy(&cur) {
                let _ = std::fs::remove_file(backup_path);
                return Ok(());
            }
        }
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(INTERNET_SETTINGS_PATH, KEY_WRITE)
            .context("无法恢复 Windows 系统代理设置")?;

        if let Ok(text) = std::fs::read_to_string(backup_path) {
            if let Ok(backup) = serde_json::from_str::<ProxyBackup>(&text) {
                key.set_value("ProxyEnable", &backup.proxy_enable)?;
                match backup.proxy_server {
                    Some(s) if !s.is_empty() => {
                        let _ = key.set_value("ProxyServer", &s);
                    }
                    _ => {
                        let _ = key.delete_value("ProxyServer");
                    }
                }
                match backup.proxy_override {
                    Some(s) if !s.is_empty() => {
                        let _ = key.set_value("ProxyOverride", &s);
                    }
                    _ => {
                        let _ = key.delete_value("ProxyOverride");
                    }
                }
                let _ = std::fs::remove_file(backup_path);
                notify_system_proxy_changed();
                return Ok(());
            }
        }

        if let Ok(cur) = read_current_system_proxy() {
            if cur.enabled && looks_like_easy2agy_proxy(&cur.server) {
                key.set_value("ProxyEnable", &0u32)?;
                let _ = key.delete_value("ProxyServer");
                notify_system_proxy_changed();
            }
        }
        let _ = std::fs::remove_file(backup_path);
        Ok(())
    }

    pub struct ProcessJob {
        handle: windows_sys::Win32::Foundation::HANDLE,
    }
    unsafe impl Send for ProcessJob {}
    unsafe impl Sync for ProcessJob {}

    impl ProcessJob {
        pub fn new() -> Result<Self> {
            use windows_sys::Win32::System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            };
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                bail!("CreateJobObjectW 失败");
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
                bail!("SetInformationJobObject 失败");
            }
            Ok(Self { handle })
        }

        pub fn assign_child(&self, child: &std::process::Child) -> Result<()> {
            use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
            let proc_handle = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
            let ok = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
            if ok == 0 {
                bail!("AssignProcessToJobObject 失败");
            }
            Ok(())
        }
    }

    impl Drop for ProcessJob {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
            }
        }
    }

    pub struct SingleInstanceGuard {
        handle: windows_sys::Win32::Foundation::HANDLE,
    }
    unsafe impl Send for SingleInstanceGuard {}
    unsafe impl Sync for SingleInstanceGuard {}

    impl SingleInstanceGuard {
        pub fn acquire(name: &str) -> Option<Self> {
            use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
            use windows_sys::Win32::System::Threading::CreateMutexW;
            let wide = to_wide(name);
            let handle = unsafe { CreateMutexW(std::ptr::null(), 1, wide.as_ptr()) };
            if handle.is_null() {
                return None;
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(handle) };
                return None;
            }
            Some(Self { handle })
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
            }
        }
    }

    pub fn is_system_dark_mode() -> bool {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) = hkcu
            .open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        {
            if let Ok(val) = key.get_value::<u32, _>("AppsUseLightTheme") {
                return val == 0;
            }
        }
        true
    }

    pub fn allow_foreground_wakeup(pid: Option<u32>) {
        extern "system" {
            fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
        }
        unsafe {
            let _ = AllowSetForegroundWindow(pid.unwrap_or(0xFFFF_FFFF));
        }
    }

    pub fn force_bring_window_to_front(hwnd: isize) {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, IsIconic, SetForegroundWindow, SetWindowPos, ShowWindow,
            HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
            SW_SHOW,
        };
        if hwnd == 0 {
            return;
        }
        let h = hwnd as HWND;
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            } else {
                ShowWindow(h, SW_SHOW);
            }
            SetWindowPos(
                h,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            SetWindowPos(
                h,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            BringWindowToTop(h);
            SetForegroundWindow(h);
        }
    }

    static ASPECT_LOCK_STATE: OnceLock<Mutex<(isize, isize, i32, i32)>> = OnceLock::new();

    unsafe extern "system" fn min_track_wndproc(
        hwnd: windows_sys::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, DefWindowProcW, MINMAXINFO, WM_GETMINMAXINFO, WNDPROC,
        };
        let state = ASPECT_LOCK_STATE
            .get()
            .and_then(|m| m.lock().ok().map(|g| *g));
        let Some((locked_hwnd, orig_proc, min_w, min_h)) = state else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        if hwnd as isize == locked_hwnd && lparam != 0 && msg == WM_GETMINMAXINFO {
            let res = if orig_proc != 0 {
                let proc_fn: WNDPROC = std::mem::transmute(orig_proc);
                CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            };
            let mmi = &mut *(lparam as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = min_w;
            mmi.ptMinTrackSize.y = min_h;
            return res;
        }
        if orig_proc != 0 {
            let proc_fn: WNDPROC = std::mem::transmute(orig_proc);
            CallWindowProcW(proc_fn, hwnd, msg, wparam, lparam)
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    /// Enforce exact physical minimum track size on a frameless Windows HWND while allowing free
    /// user resizing to any proportion after opening at 16:9.
    pub fn install_min_track_guard(hwnd: isize, min_phys_w: i32, min_phys_h: i32) {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowLongPtrW, GWLP_WNDPROC};
        if hwnd == 0 {
            return;
        }
        let lock = ASPECT_LOCK_STATE.get_or_init(|| Mutex::new((0, 0, 720, 405)));
        if let Ok(mut g) = lock.lock() {
            if g.0 == hwnd && g.1 != 0 {
                g.2 = min_phys_w.max(320);
                g.3 = min_phys_h.max(180);
                return;
            }
            let orig = unsafe {
                SetWindowLongPtrW(
                    hwnd as HWND,
                    GWLP_WNDPROC,
                    min_track_wndproc as *const () as isize,
                )
            };
            if orig != 0 {
                *g = (hwnd, orig, min_phys_w.max(320), min_phys_h.max(180));
            }
        }
    }

    /// Directly set the exact physical outer/visible rectangle of a frameless Windows HWND
    /// bypassing tao's AdjustWindowRectEx phantom-caption inflation.
    pub fn set_exact_window_rect(hwnd: isize, x: i32, y: i32, width: i32, height: i32) {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        if hwnd == 0 || width <= 0 || height <= 0 {
            return;
        }
        unsafe {
            SetWindowPos(
                hwnd as HWND,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    pub fn show_info_messagebox(title: &str, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK,
        };
        let t = to_wide(title);
        let m = to_wide(text);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                m.as_ptr(),
                t.as_ptr(),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }

    pub fn show_error_messagebox(title: &str, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let t = to_wide(title);
        let m = to_wide(text);
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                m.as_ptr(),
                t.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows_sys::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };
        const CF_UNICODETEXT: u32 = 13;

        let wide = to_wide(text);
        let byte_len = wide.len() * std::mem::size_of::<u16>();

        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                bail!("无法打开系统剪贴板");
            }
            EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem.is_null() {
                CloseClipboard();
                bail!("剪贴板内存分配失败");
            }
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                CloseClipboard();
                bail!("剪贴板内存锁定失败");
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT, hmem as _).is_null() {
                CloseClipboard();
                bail!("写入剪贴板失败");
            }
            CloseClipboard();
        }
        Ok(())
    }

    pub fn read_text_from_clipboard() -> Result<String> {
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;

        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Ok(String::new());
            }
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                bail!("无法读取系统剪贴板");
            }
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                CloseClipboard();
                return Ok(String::new());
            }
            let ptr = GlobalLock(handle as _) as *const u16;
            if ptr.is_null() {
                CloseClipboard();
                return Ok(String::new());
            }
            let mut len = 0usize;
            while len < 32_768 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            GlobalUnlock(handle as _);
            CloseClipboard();
            Ok(text)
        }
    }

    pub fn create_shortcuts_and_rescue(
        install_dir: &Path,
        exe_path: &Path,
        title: &str,
    ) -> Result<()> {
        let safe_title: String = title
            .chars()
            .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        let link_name = if safe_title.trim().is_empty() {
            "Antigravity AI 助手".to_string()
        } else {
            safe_title.trim().to_string()
        };

        let exe_str = exe_path.display().to_string().replace('\'', "''");
        let work_str = install_dir.display().to_string().replace('\'', "''");
        let link_esc = link_name.replace('\'', "''");

        let ps = format!(
            r#"$ws = New-Object -ComObject WScript.Shell;
$desktop = [Environment]::GetFolderPath('Desktop');
$s1 = $ws.CreateShortcut((Join-Path $desktop '{link}.lnk'));
$s1.TargetPath = '{exe}';
$s1.WorkingDirectory = '{work}';
$s1.IconLocation = '{exe},0';
$s1.Description = '一键启动网络加速与 Antigravity AI 助手';
$s1.Save();
$startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Easy2AGY';
New-Item -ItemType Directory -Force -Path $startMenu | Out-Null;
$s2 = $ws.CreateShortcut((Join-Path $startMenu '{link}.lnk'));
$s2.TargetPath = '{exe}';
$s2.WorkingDirectory = '{work}';
$s2.IconLocation = '{exe},0';
$s2.Save();
$s3 = $ws.CreateShortcut((Join-Path $startMenu '卸载 {link}.lnk'));
$s3.TargetPath = '{exe}';
$s3.Arguments = '--uninstall';
$s3.WorkingDirectory = '{work}';
$s3.IconLocation = '{exe},0';
$s3.Description = '安全卸载 Antigravity AI 助手';
$s3.Save();"#,
            link = link_esc,
            exe = exe_str,
            work = work_str,
        );

        let _ = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok((key, _)) =
            hkcu.create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Easy2AGY")
        {
            let _ = key.set_value("DisplayName", &link_name);
            let _ = key.set_value("DisplayVersion", &crate::APP_VERSION);
            let _ = key.set_value("Publisher", &"Easy2AGY");
            let _ = key.set_value("InstallLocation", &install_dir.display().to_string());
            let _ = key.set_value("DisplayIcon", &format!("{},0", exe_path.display()));
            let _ = key.set_value(
                "UninstallString",
                &format!("\"{}\" --uninstall", exe_path.display()),
            );
            let _ = key.set_value("NoModify", &1u32);
            let _ = key.set_value("NoRepair", &1u32);
        }

        let rescue_bat = "@echo off\r\nchcp 65001 >nul\r\necho 正在为您恢复 Windows 正常网络代理设置...\r\nreg add \"HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\" /v ProxyEnable /t REG_DWORD /d 0 /f >nul\r\nreg delete \"HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\" /v ProxyServer /f >nul 2>&1\r\npowershell -NoProfile -Command \"Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class P { [DllImport(\\\"wininet.dll\\\")] public static extern bool InternetSetOption(IntPtr h, int o, IntPtr b, int l); }'; [P]::InternetSetOption([IntPtr]::Zero, 39, [IntPtr]::Zero, 0) | Out-Null; [P]::InternetSetOption([IntPtr]::Zero, 37, [IntPtr]::Zero, 0) | Out-Null\" >nul 2>&1\r\necho.\r\necho 已恢复正常网络！现在可以关闭此窗口。\r\npause\r\n";
        let _ = std::fs::write(install_dir.join("网络一键恢复.bat"), rescue_bat);
        Ok(())
    }

    pub fn remove_shortcuts_and_uninstall_registry(title: &str) -> Result<()> {
        let safe_title: String = title
            .chars()
            .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        let link_name = if safe_title.trim().is_empty() {
            "Antigravity AI 助手".to_string()
        } else {
            safe_title.trim().to_string()
        };

        if let Some(desktop) = dirs::desktop_dir() {
            let _ = std::fs::remove_file(desktop.join(format!("{}.lnk", link_name)));
            let _ = std::fs::remove_file(desktop.join("Antigravity AI 助手.lnk"));
        }

        let ps = r#"$startMenu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Easy2AGY'; if (Test-Path $startMenu) { Remove-Item -Recurse -Force $startMenu }"#;
        let _ = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let _ = hkcu.delete_subkey_all(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Easy2AGY");
        if let Ok(run_key) = hkcu.open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            KEY_WRITE,
        ) {
            let _ = run_key.delete_value("Easy2AGY");
        }
        clear_proxy_recovery_runonce();
        Ok(())
    }

    pub fn set_login_autostart(enabled: bool, exe_path: &Path) -> Result<()> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (run_key, _) = hkcu
            .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .context("无法打开 Windows 开机自启注册表")?;
        if enabled {
            let cmd = format!("\"{}\" --autostart", exe_path.display());
            run_key.set_value("Easy2AGY", &cmd)?;
        } else {
            let _ = run_key.delete_value("Easy2AGY");
        }
        Ok(())
    }

    pub fn is_login_autostart_enabled() -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(run_key) = hkcu.open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            KEY_READ,
        ) else {
            return false;
        };
        run_key
            .get_value::<String, _>("Easy2AGY")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    }

    /// Native zero-subprocess process scan via Win32 ToolHelp32 (< 0.3ms, 0 extra processes).
    pub fn detect_running_processes() -> RunningProcesses {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };

        let mut res = RunningProcesses::default();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return res;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            if name == "antigravity.exe" {
                res.antigravity_running = true;
            }
            // NOTE: Intentionally exclude `clash-verge-service.exe` because it runs 24/7 as an
            // Automatic Windows Service even when the user has completely closed Clash Verge!
            for (proc_name, label) in [
                ("clash-verge.exe", "Clash Verge"),
                ("verge-mihomo.exe", "Clash Verge"),
                ("clash for windows.exe", "Clash for Windows"),
                ("clash-nyanpasu.exe", "Clash Nyanpasu"),
                ("mihomo party.exe", "Mihomo Party"),
                ("sparkle.exe", "Sparkle"),
                ("flclash.exe", "FlClash"),
                ("flclashcore.exe", "FlClash"),
                ("hiddify.exe", "Hiddify"),
                ("v2rayn.exe", "v2rayN"),
                ("nekoray.exe", "NekoRay"),
                ("shadowsocks.exe", "Shadowsocks"),
            ] {
                if name == proc_name && !res.other_proxies.iter().any(|x| x == label) {
                    res.other_proxies.push(label.to_string());
                }
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        res
    }

    /// Block in the Windows kernel (0% CPU) until `pid` terminates.
    pub fn wait_for_process_exit_blocking(pid: u32) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
        };
        if pid == 0 {
            return;
        }
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return;
        }
        unsafe {
            WaitForSingleObject(handle, INFINITE);
            CloseHandle(handle);
        }
    }

    /// Spawn a tiny detached kernel-wait guard process (NOT in Mihomo's JobObject)
    /// that restores Windows system proxy within milliseconds if Easy2AGY is force-killed or crashes.
    pub fn spawn_proxy_guard(
        current_exe: &Path,
        backup_path: &Path,
        install_dir: &Path,
    ) -> Option<std::process::Child> {
        use std::process::Stdio;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let my_pid = std::process::id().to_string();
        let mut cmd = Command::new(strip_verbatim(current_exe));
        cmd.args([
            "--proxy-guard",
            &my_pid,
            &strip_verbatim(backup_path).display().to_string(),
            &strip_verbatim(install_dir).display().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS | BELOW_NORMAL_PRIORITY_CLASS);
        cmd.spawn().ok()
    }

    /// Terminate any orphaned `mihomo.exe` running from `<install_dir>\core\mihomo.exe`.
    pub fn stop_orphaned_mihomo_in_dir(install_dir: &Path) -> usize {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        };

        let expected = strip_verbatim(&install_dir.join("core").join("mihomo.exe"))
            .display()
            .to_string()
            .to_ascii_lowercase();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut killed = 0usize;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            if name == "mihomo.exe" {
                let h = unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                        0,
                        entry.th32ProcessID,
                    )
                };
                if !h.is_null() {
                    let mut buf = vec![0u16; 1024];
                    let mut size = buf.len() as u32;
                    let qok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size) };
                    if qok != 0 && size > 0 {
                        let path_s = String::from_utf16_lossy(&buf[..size as usize])
                            .to_ascii_lowercase();
                        if path_s == expected {
                            unsafe {
                                TerminateProcess(h, 0);
                            }
                            killed += 1;
                        }
                    }
                    unsafe { CloseHandle(h) };
                }
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        killed
    }

    /// Release unused working-set pages of the current process back to Windows.
    pub fn trim_current_process_memory() {
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        unsafe {
            SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
        }
    }

    /// Trim working-set memory of Easy2AGY AND all its descendant processes
    /// (WebView2 browser/renderer/GPU children & mihomo) when hidden to the tray.
    pub fn trim_process_tree_memory() -> usize {
        use std::collections::{HashMap, VecDeque};
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
        };

        trim_current_process_memory();
        let my_pid = unsafe { GetCurrentProcessId() };
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return 1;
        }
        let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            if entry.th32ProcessID != my_pid {
                children_map
                    .entry(entry.th32ParentProcessID)
                    .or_default()
                    .push(entry.th32ProcessID);
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };

        let mut queue = VecDeque::new();
        queue.push_back(my_pid);
        let mut trimmed = 1usize;
        while let Some(pid) = queue.pop_front() {
            if let Some(kids) = children_map.get(&pid) {
                for &kid in kids {
                    queue.push_back(kid);
                    let h = unsafe {
                        OpenProcess(
                            PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                            0,
                            kid,
                        )
                    };
                    if !h.is_null() {
                        unsafe {
                            if SetProcessWorkingSetSizeEx(h, usize::MAX, usize::MAX, 0) != 0 {
                                trimmed += 1;
                            }
                            CloseHandle(h);
                        }
                    }
                }
            }
        }
        trimmed
    }

    /// Install Windows logoff / shutdown (`WM_QUERYENDSESSION` / `WM_ENDSESSION`) and console-ctrl
    /// hooks so OS restart, shutdown, or Ctrl+C cleanly restores system proxy before termination.
    pub fn install_shutdown_proxy_listener() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::Console::{
            SetConsoleCtrlHandler, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
            CTRL_SHUTDOWN_EVENT,
        };
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
            TranslateMessage, MSG, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
        };

        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }

        unsafe extern "system" fn console_handler(ctrl_type: u32) -> i32 {
            if matches!(
                ctrl_type,
                CTRL_C_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
            ) {
                emergency_restore_registered_proxy();
            }
            0
        }
        unsafe {
            SetConsoleCtrlHandler(Some(console_handler), 1);
        }

        unsafe extern "system" fn shutdown_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_QUERYENDSESSION {
                return 1;
            }
            if msg == WM_ENDSESSION {
                if wparam != 0 {
                    emergency_restore_registered_proxy();
                }
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }

        let _ = std::thread::Builder::new()
            .name("e2a-shutdown-guard".into())
            .spawn(|| unsafe {
                let hinst = GetModuleHandleW(std::ptr::null());
                let cls_name = to_wide("Easy2AGY_ShutdownGuard_V3");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(shutdown_wnd_proc),
                    hInstance: hinst,
                    lpszClassName: cls_name.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    0,
                    cls_name.as_ptr(),
                    cls_name.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            });
    }

    pub fn open_folder_in_explorer(path: &Path) {
        let _ = Command::new("explorer.exe")
            .arg(path)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    /// Open a folder in Windows Explorer, or open the parent folder with the exact file highlighted (`/select,`).
    pub fn reveal_path_in_explorer(path: &Path) {
        if path.is_file() {
            let clean = path.display().to_string().replace('"', "");
            let _ = Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{}\"", clean))
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        } else {
            open_folder_in_explorer(path);
        }
    }

    pub fn open_url_in_browser(url: &str) {
        let _ = Command::new("explorer.exe")
            .arg(url)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    pub fn detect_local_mihomo_candidates() -> Vec<String> {
        let mut found = Vec::new();
        for c in [
            r"C:\Program Files\Clash Verge\verge-mihomo.exe",
            r"C:\Program Files\Clash Verge\mihomo.exe",
            r"C:\Program Files\Clash Nyanpasu\mihomo.exe",
        ] {
            if Path::new(c).exists() {
                found.push(c.to_string());
            }
        }
        if let Some(local) = dirs::data_local_dir() {
            let p = local.join("Easy2AGY_App").join("core").join("mihomo.exe");
            if p.exists() {
                found.push(p.display().to_string());
            }
        }
        found
    }

    pub fn get_primary_monitor_work_area(scale_factor: f64) -> Option<MonitorWorkArea> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
        };
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            if hmon.is_null() {
                return None;
            }
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) == 0 {
                return None;
            }
            let w = (mi.rcWork.right - mi.rcWork.left).max(0) as u32;
            let h = (mi.rcWork.bottom - mi.rcWork.top).max(0) as u32;
            if w == 0 || h == 0 {
                return None;
            }
            Some(MonitorWorkArea {
                x: mi.rcWork.left,
                y: mi.rcWork.top,
                width: w,
                height: h,
                scale_factor: scale_factor.max(1.0),
            })
        }
    }

    pub fn get_window_monitor_work_area(hwnd: isize, scale_factor: f64) -> Option<MonitorWorkArea> {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        if hwnd == 0 {
            return get_primary_monitor_work_area(scale_factor);
        }
        unsafe {
            let hmon = MonitorFromWindow(hwnd as HWND, MONITOR_DEFAULTTONEAREST);
            if hmon.is_null() {
                return get_primary_monitor_work_area(scale_factor);
            }
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(hmon, &mut mi) == 0 {
                return get_primary_monitor_work_area(scale_factor);
            }
            let w = (mi.rcWork.right - mi.rcWork.left).max(0) as u32;
            let h = (mi.rcWork.bottom - mi.rcWork.top).max(0) as u32;
            if w == 0 || h == 0 {
                return None;
            }
            Some(MonitorWorkArea {
                x: mi.rcWork.left,
                y: mi.rcWork.top,
                width: w,
                height: h,
                scale_factor: scale_factor.max(1.0),
            })
        }
    }

    /// Query current physical screen cursor position via Win32 `GetCursorPos` (DPI-accurate).
    pub fn get_cursor_physical_pos() -> Option<(i32, i32)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) != 0 {
                Some((pt.x, pt.y))
            } else {
                None
            }
        }
    }

    /// Query the exact visible window frame rectangle (excluding Windows 10/11 DWM invisible
    /// resize shadow borders) as `(left, top, right, bottom)` in physical screen pixels.
    pub fn get_dwm_visible_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        use windows_sys::Win32::Foundation::{HWND, RECT};
        use windows_sys::Win32::Graphics::Dwm::{
            DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
        if hwnd == 0 {
            return None;
        }
        let mut rc: RECT = unsafe { std::mem::zeroed() };
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd as HWND,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                &mut rc as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
        };
        if hr == 0 && rc.right > rc.left && rc.bottom > rc.top {
            return Some((rc.left, rc.top, rc.right, rc.bottom));
        }
        let ok = unsafe { GetWindowRect(hwnd as HWND, &mut rc) };
        if ok != 0 && rc.right > rc.left && rc.bottom > rc.top {
            Some((rc.left, rc.top, rc.right, rc.bottom))
        } else {
            None
        }
    }

    /// Apply Windows 10/11 DWM immersive dark/light titlebar and Windows 11 rounded corners.
    /// Safely ignored on older Windows builds that don't support an attribute.
    pub fn apply_dwm_window_styling(hwnd: isize, dark_mode: bool, rounded_corners: bool) {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        };
        if hwnd == 0 {
            return;
        }
        let dark: i32 = if dark_mode { 1 } else { 0 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                &dark as *const i32 as *const _,
                std::mem::size_of::<i32>() as u32,
            );
            if rounded_corners {
                // DWMWCP_ROUND = 2 (Windows 11+)
                let pref: u32 = 2;
                let _ = DwmSetWindowAttribute(
                    hwnd as HWND,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &pref as *const u32 as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}

// ============================================================================
// macOS (Apple Silicon arm64 & Intel x64, macOS 13+) IMPLEMENTATION
// ============================================================================
#[cfg(not(target_os = "windows"))]
mod platform_impl {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn list_candidate_drives() -> Vec<DriveInfo> {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/Users/Shared"));
        let free_gb = get_free_space_gb(&home).unwrap_or(50.0);
        let apps_path = home.join("Applications").join("Easy2AGY_App");
        let docs_path = home.join("Documents").join("Easy2AGY_App");
        vec![
            DriveInfo {
                letter: "应用程序".into(),
                suggested_path: apps_path.display().to_string(),
                free_gb,
                total_gb: free_gb,
                recommended: true,
            },
            DriveInfo {
                letter: "文稿".into(),
                suggested_path: docs_path.display().to_string(),
                free_gb,
                total_gb: free_gb,
                recommended: false,
            },
        ]
    }

    pub fn get_free_space_gb(path: &Path) -> Option<f64> {
        let mut target = path.to_path_buf();
        while !target.exists() {
            if let Some(p) = target.parent() {
                target = p.to_path_buf();
            } else {
                break;
            }
        }
        let out = Command::new("df")
            .args(["-k", &target.display().to_string()])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().nth(1)?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        let avail_kb: f64 = cols.get(3)?.parse().ok()?;
        Some(((avail_kb / (1024.0 * 1024.0)) * 10.0).round() / 10.0)
    }

    fn list_mac_network_services() -> Vec<String> {
        let out = Command::new("networksetup")
            .arg("-listallnetworkservices")
            .output();
        let Ok(o) = out else { return vec!["Wi-Fi".into()]; };
        let services: Vec<String> = String::from_utf8_lossy(&o.stdout)
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('*'))
            .map(String::from)
            .collect();
        if services.is_empty() {
            vec!["Wi-Fi".into()]
        } else {
            services
        }
    }

    pub fn read_current_system_proxy() -> Result<CurrentSystemProxy> {
        let services = list_mac_network_services();
        let primary = services.first().map(|s| s.as_str()).unwrap_or("Wi-Fi");
        let out = Command::new("networksetup")
            .args(["-getwebproxy", primary])
            .output()
            .context("无法读取 macOS 网络代理")?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut enabled = false;
        let mut server = String::new();
        let mut port = String::new();
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("Enabled:") {
                enabled = v.trim().eq_ignore_ascii_case("yes");
            } else if let Some(v) = line.strip_prefix("Server:") {
                server = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("Port:") {
                port = v.trim().to_string();
            }
        }
        let full = if !server.is_empty() && !port.is_empty() && port != "0" {
            format!("{}:{}", server, port)
        } else {
            String::new()
        };
        Ok(CurrentSystemProxy {
            enabled,
            server: full,
            override_list: "127.0.0.1,localhost,*.local,*.cn".into(),
        })
    }

    pub fn enable_system_proxy(port: u16, backup_path: &Path) -> Result<()> {
        let services = list_mac_network_services();
        if !backup_path.exists() {
            let backup = ProxyBackup {
                proxy_enable: 0,
                proxy_server: None,
                proxy_override: None,
                active_easy2agy_port: port,
                mac_services: services.clone(),
            };
            if let Some(parent) = backup_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(backup_path, serde_json::to_string_pretty(&backup)?)?;
        }
        let port_str = port.to_string();
        for svc in &services {
            let _ = Command::new("networksetup")
                .args(["-setwebproxy", svc, "127.0.0.1", &port_str])
                .output();
            let _ = Command::new("networksetup")
                .args(["-setsecurewebproxy", svc, "127.0.0.1", &port_str])
                .output();
            let _ = Command::new("networksetup")
                .args(["-setsocksfirewallproxy", svc, "127.0.0.1", &port_str])
                .output();
            let _ = Command::new("networksetup")
                .args([
                    "-setproxybypassdomains",
                    svc,
                    "127.0.0.1",
                    "localhost",
                    "*.local",
                    "*.cn",
                    "192.168.0.0/16",
                    "10.0.0.0/8",
                ])
                .output();
        }
        register_active_proxy_backup(backup_path);
        Ok(())
    }

    pub fn restore_system_proxy(backup_path: &Path) -> Result<()> {
        if let Ok(cur) = read_current_system_proxy() {
            if should_preserve_external_system_proxy(&cur) {
                let _ = std::fs::remove_file(backup_path);
                return Ok(());
            }
        }
        let services = std::fs::read_to_string(backup_path)
            .ok()
            .and_then(|t| serde_json::from_str::<ProxyBackup>(&t).ok())
            .map(|b| b.mac_services)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(list_mac_network_services);
        for svc in &services {
            let _ = Command::new("networksetup")
                .args(["-setwebproxystate", svc, "off"])
                .output();
            let _ = Command::new("networksetup")
                .args(["-setsecurewebproxystate", svc, "off"])
                .output();
            let _ = Command::new("networksetup")
                .args(["-setsocksfirewallproxystate", svc, "off"])
                .output();
        }
        let _ = std::fs::remove_file(backup_path);
        Ok(())
    }

    pub struct ProcessJob;
    impl ProcessJob {
        pub fn new() -> Result<Self> {
            Ok(Self)
        }
        pub fn assign_child(&self, _child: &std::process::Child) -> Result<()> {
            Ok(())
        }
    }

    pub struct SingleInstanceGuard {
        lock_path: PathBuf,
    }
    impl SingleInstanceGuard {
        pub fn acquire(name: &str) -> Option<Self> {
            let safe: String = name.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect();
            let lock_path = std::env::temp_dir().join(format!("{}.lock", safe));
            let _ = std::fs::write(&lock_path, std::process::id().to_string());
            Some(Self { lock_path })
        }
    }
    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }

    pub fn is_system_dark_mode() -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Ok(out) = Command::new("defaults")
                .args(["read", "-g", "AppleInterfaceStyle"])
                .output()
            {
                return out.status.success()
                    && String::from_utf8_lossy(&out.stdout)
                        .trim()
                        .eq_ignore_ascii_case("dark");
            }
            return false;
        }
        #[cfg(not(target_os = "macos"))]
        {
            true
        }
    }

    pub fn allow_foreground_wakeup(_pid: Option<u32>) {}

    pub fn force_bring_window_to_front(_hwnd: isize) {}

    pub fn show_info_messagebox(title: &str, text: &str) {
        let script = format!(
            "display dialog \"{}\" with title \"{}\" buttons {{\"好的\"}} default button 1",
            text.replace('"', "\\\""),
            title.replace('"', "\\\"")
        );
        let _ = Command::new("osascript").args(["-e", &script]).output();
    }

    pub fn show_error_messagebox(title: &str, text: &str) {
        show_info_messagebox(title, text);
    }

    pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
        let mut child = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .spawn()
            .context("无法调用 pbcopy")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let _ = child.wait();
        Ok(())
    }

    pub fn read_text_from_clipboard() -> Result<String> {
        let out = Command::new("pbpaste")
            .output()
            .context("无法调用 pbpaste")?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    pub fn create_shortcuts_and_rescue(
        install_dir: &Path,
        exe_path: &Path,
        title: &str,
    ) -> Result<()> {
        let safe_title: String = title
            .chars()
            .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        let name = if safe_title.trim().is_empty() {
            "Antigravity AI 助手"
        } else {
            safe_title.trim()
        };
        if let Some(desktop) = dirs::desktop_dir() {
            let launcher = desktop.join(format!("{}.command", name));
            let body = format!("#!/bin/bash\n\"{}\" >/dev/null 2>&1 &\n", exe_path.display());
            let _ = std::fs::write(&launcher, body);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755));
            }
        }
        let rescue = install_dir.join("网络一键恢复.command");
        let body = "#!/bin/bash\nfor s in $(networksetup -listallnetworkservices | tail -n +2 | grep -v '^\\*'); do\n  networksetup -setwebproxystate \"$s\" off 2>/dev/null\n  networksetup -setsecurewebproxystate \"$s\" off 2>/dev/null\n  networksetup -setsocksfirewallproxystate \"$s\" off 2>/dev/null\ndone\necho '已恢复 macOS 正常网络设置！'\n";
        let _ = std::fs::write(&rescue, body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&rescue, std::fs::Permissions::from_mode(0o755));
        }
        Ok(())
    }

    pub fn remove_shortcuts_and_uninstall_registry(title: &str) -> Result<()> {
        if let Some(desktop) = dirs::desktop_dir() {
            let _ = std::fs::remove_file(desktop.join(format!("{}.command", title.trim())));
            let _ = std::fs::remove_file(desktop.join("Antigravity AI 助手.command"));
        }
        if let Some(home) = dirs::home_dir() {
            let _ = std::fs::remove_file(
                home.join("Library")
                    .join("LaunchAgents")
                    .join("com.easy2agy.assistant.plist"),
            );
        }
        Ok(())
    }

    pub fn set_login_autostart(enabled: bool, exe_path: &Path) -> Result<()> {
        let Some(home) = dirs::home_dir() else {
            return Ok(());
        };
        let agents_dir = home.join("Library").join("LaunchAgents");
        let plist = agents_dir.join("com.easy2agy.assistant.plist");
        if enabled {
            std::fs::create_dir_all(&agents_dir)?;
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.easy2agy.assistant</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>--autostart</string>
  </array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
                exe = exe_path.display()
            );
            std::fs::write(&plist, xml)?;
        } else {
            let _ = std::fs::remove_file(&plist);
        }
        Ok(())
    }

    pub fn is_login_autostart_enabled() -> bool {
        dirs::home_dir()
            .map(|h| {
                h.join("Library")
                    .join("LaunchAgents")
                    .join("com.easy2agy.assistant.plist")
                    .exists()
            })
            .unwrap_or(false)
    }

    pub fn detect_running_processes() -> RunningProcesses {
        let mut res = RunningProcesses::default();
        if let Ok(o) = Command::new("ps").args(["-A", "-o", "comm="]).output() {
            let text = String::from_utf8_lossy(&o.stdout).to_ascii_lowercase();
            if text
                .lines()
                .any(|l| l.trim().ends_with("antigravity") && !l.contains("antigravity-tools"))
            {
                res.antigravity_running = true;
            }
            for (k, label) in [
                ("clash-verge", "Clash Verge"),
                ("verge-mihomo", "Clash Verge"),
                ("clashx", "ClashX"),
                ("clash-nyanpasu", "Clash Nyanpasu"),
                ("mihomo party", "Mihomo Party"),
                ("flclash", "FlClash"),
                ("hiddify", "Hiddify"),
                ("surge", "Surge"),
                ("sing-box", "sing-box"),
            ] {
                if text.contains(k) {
                    res.other_proxies.push(label.to_string());
                }
            }
        }
        res
    }

    pub fn open_folder_in_explorer(path: &Path) {
        let _ = Command::new("open").arg(path).spawn();
    }

    pub fn reveal_path_in_explorer(path: &Path) {
        if path.is_file() {
            let _ = Command::new("open").arg("-R").arg(path).spawn();
        } else {
            open_folder_in_explorer(path);
        }
    }

    pub fn open_url_in_browser(url: &str) {
        let _ = Command::new("open").arg(url).spawn();
    }

    pub fn detect_local_mihomo_candidates() -> Vec<String> {
        let mut found = Vec::new();
        for c in [
            "/Applications/Clash Verge.app/Contents/MacOS/verge-mihomo",
            "/usr/local/bin/mihomo",
            "/opt/homebrew/bin/mihomo",
        ] {
            if Path::new(c).exists() {
                found.push(c.to_string());
            }
        }
        found
    }

    pub fn wait_for_process_exit_blocking(pid: u32) {
        if pid == 0 {
            return;
        }
        let pid_s = pid.to_string();
        loop {
            let alive = Command::new("kill")
                .args(["-0", &pid_s])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
    }

    pub fn spawn_proxy_guard(
        current_exe: &Path,
        backup_path: &Path,
        install_dir: &Path,
    ) -> Option<std::process::Child> {
        let my_pid = std::process::id().to_string();
        Command::new(current_exe)
            .args([
                "--proxy-guard",
                &my_pid,
                &backup_path.display().to_string(),
                &install_dir.display().to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()
    }

    pub fn stop_orphaned_mihomo_in_dir(install_dir: &Path) -> usize {
        let target = install_dir.join("core").join("mihomo").display().to_string();
        let ok = Command::new("pkill")
            .args(["-f", &target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok { 1 } else { 0 }
    }

    pub fn trim_current_process_memory() {}

    pub fn trim_process_tree_memory() -> usize {
        0
    }

    pub fn install_shutdown_proxy_listener() {}

    pub fn get_primary_monitor_work_area(_scale_factor: f64) -> Option<MonitorWorkArea> {
        None
    }

    pub fn get_window_monitor_work_area(_hwnd: isize, _scale_factor: f64) -> Option<MonitorWorkArea> {
        None
    }

    pub fn get_cursor_physical_pos() -> Option<(i32, i32)> {
        None
    }

    pub fn get_dwm_visible_rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
        None
    }

    pub fn apply_dwm_window_styling(_hwnd: isize, _dark_mode: bool, _rounded_corners: bool) {}

    pub fn install_min_track_guard(_hwnd: isize, _min_phys_w: i32, _min_phys_h: i32) {}

    pub fn set_exact_window_rect(_hwnd: isize, _x: i32, _y: i32, _width: i32, _height: i32) {}
}

pub use platform_impl::*;

/// Writable WebView2 user-data directory stored inside `<install_dir>/data/webview/<subdir>`
/// when an install directory is provided (so ALL cookies/cache stay inside the user's chosen drive
/// instead of polluting C:\Users\...\AppData\Local!). Automatically migrates any legacy C-drive
/// WebView2 profile on first run so existing logins are never lost.
pub fn webview_data_dir_in(install_dir: Option<&Path>, subdir: &str) -> PathBuf {
    let legacy = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Easy2AGY_WebView2")
        .join(subdir);

    if let Some(root) = install_dir {
        let dir = root.join("data").join("webview").join(subdir);
        if std::fs::create_dir_all(&dir).is_ok() {
            // One-time silent migration from old C:\AppData\Local\Easy2AGY_WebView2\<subdir>
            let target_empty = std::fs::read_dir(&dir)
                .map(|mut rd| rd.next().is_none())
                .unwrap_or(true);
            if target_empty && legacy.exists() {
                if std::fs::rename(&legacy, &dir).is_err() {
                    let _ = copy_dir_recursive_best_effort(&legacy, &dir);
                }
            }
            return dir;
        }
    }

    let _ = std::fs::create_dir_all(&legacy);
    legacy
}

pub fn webview_data_dir(subdir: &str) -> PathBuf {
    webview_data_dir_in(None, subdir)
}

fn copy_dir_recursive_best_effort(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let Ok(entry) = entry else { continue; };
        let ty = match entry.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            let _ = copy_dir_recursive_best_effort(&entry.path(), &dst_path);
        } else if ty.is_file() {
            let _ = std::fs::copy(entry.path(), &dst_path);
        }
    }
    Ok(())
}

/// Install a visible panic hook so GUI builds never fail silently AND always restore system proxy first.
pub fn install_panic_hook(app_name: &'static str) {
    std::panic::set_hook(Box::new(move |info| {
        emergency_restore_registered_proxy();
        let msg = format!("{} 启动或运行遇到异常：\n\n{}", app_name, info);
        let log_path = std::env::temp_dir().join("easy2agy_error.log");
        let _ = std::fs::write(&log_path, &msg);
        show_error_messagebox(
            app_name,
            &format!("{}\n\n错误日志已保存到：{}", msg, log_path.display()),
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easy2agy_proxy_port_detection() {
        assert!(looks_like_easy2agy_proxy("127.0.0.1:17890"));
        assert!(looks_like_easy2agy_proxy("127.0.0.1:17940"));
        assert!(!looks_like_easy2agy_proxy("127.0.0.1:7890"));
        assert!(!looks_like_easy2agy_proxy("127.0.0.1:7897"));
        assert!(!looks_like_easy2agy_proxy("proxy.corp.local:8080"));
        assert_eq!(parse_local_proxy_port("127.0.0.1:7897"), Some(7897));
        assert_eq!(parse_local_proxy_port("http=127.0.0.1:7890;https=127.0.0.1:7890"), Some(7890));
        assert_eq!(parse_local_proxy_port("localhost:10809"), Some(10809));
        assert_eq!(parse_local_proxy_port("proxy.corp.local:8080"), None);
        assert_eq!(parse_verge_mixed_port("verge_mixed_port: 7899\n"), Some(7899));
        assert_eq!(parse_verge_mixed_port("# comment\nverge_mixed_port: 7897 # default"), Some(7897));
        assert!(should_preserve_external_system_proxy(&CurrentSystemProxy {
            enabled: true,
            server: "127.0.0.1:7897".into(),
            override_list: String::new(),
        }));
        assert!(!should_preserve_external_system_proxy(&CurrentSystemProxy {
            enabled: true,
            server: "127.0.0.1:17890".into(),
            override_list: String::new(),
        }));
        assert!(!should_preserve_external_system_proxy(&CurrentSystemProxy {
            enabled: false,
            server: "127.0.0.1:7897".into(),
            override_list: String::new(),
        }));
    }

    #[test]
    fn native_process_scan_and_memory_trim_succeed() {
        let _procs = detect_running_processes();
        trim_current_process_memory();
    }

    #[test]
    fn adaptive_window_geometry_scales_cleanly_across_resolutions() {
        let cases = [
            // 1280x720 laptop (work height 680)
            MonitorWorkArea { x: 0, y: 0, width: 1280, height: 680, scale_factor: 1.0 },
            // 1366x768 laptop (work height 728)
            MonitorWorkArea { x: 0, y: 0, width: 1366, height: 728, scale_factor: 1.0 },
            // 1920x1080 @ 100%
            MonitorWorkArea { x: 0, y: 0, width: 1920, height: 1040, scale_factor: 1.0 },
            // 1920x1080 @ 150% (logical 1280x693)
            MonitorWorkArea { x: 0, y: 0, width: 1920, height: 1040, scale_factor: 1.5 },
            // 2880x1800 16:10 retina @ 200% (logical 1440x852)
            MonitorWorkArea { x: 0, y: 0, width: 2880, height: 1704, scale_factor: 2.0 },
            // 2560x1440 @ 100%
            MonitorWorkArea { x: 0, y: 0, width: 2560, height: 1400, scale_factor: 1.0 },
            // 3440x1440 ultrawide @ 100%
            MonitorWorkArea { x: 0, y: 0, width: 3440, height: 1400, scale_factor: 1.0 },
            // 3840x2160 4K @ 100%
            MonitorWorkArea { x: 0, y: 0, width: 3840, height: 2120, scale_factor: 1.0 },
            // 3840x2160 4K @ 150%
            MonitorWorkArea { x: 0, y: 0, width: 3840, height: 2120, scale_factor: 1.5 },
        ];
        let mut specs = Vec::new();
        for area in cases {
            let s = compute_adaptive_window_geometry(area);
            let work_w = area.width as f64 / area.scale_factor;
            let work_h = area.height as f64 / area.scale_factor;
            assert!(s.logical_w < work_w, "width {} must fit work_w {}", s.logical_w, work_w);
            assert!(s.logical_h < work_h, "height {} must fit work_h {}", s.logical_h, work_h);
            assert!(s.min_w <= s.logical_w && s.min_h <= s.logical_h);
            assert!(s.pos_x >= area.x && s.pos_y >= area.y);
            assert!(s.sidecar_w >= 360.0 && s.sidecar_w <= 500.0);
            let ar = s.logical_w / s.logical_h;
            assert!(
                (ar - MAIN_WINDOW_ASPECT_RATIO).abs() < 1e-6,
                "aspect ratio {} must be exact 16:9",
                ar
            );
            let min_ar = s.min_w / s.min_h;
            assert!(
                (min_ar - MAIN_WINDOW_ASPECT_RATIO).abs() < 1e-6,
                "min aspect ratio {} must be exact 16:9",
                min_ar
            );
            specs.push(s);
        }
        // 2880x1800 @ 200% -> 880x495 exact 16:9
        assert!(
            specs[4].logical_w >= 800.0 && specs[4].logical_w <= 928.0,
            "2880x1800@200% width out of compact 16:9 range: {}",
            specs[4].logical_w
        );
        // 1920x1080 @ 100% -> 1056x594 exact 16:9
        assert!(
            specs[2].logical_w >= 960.0 && specs[2].logical_w <= 1120.0,
            "1920x1080@100% width out of compact 16:9 range: {}",
            specs[2].logical_w
        );
        // Higher logical resolution should produce larger window than 1280x720
        assert!(specs[5].logical_w > specs[0].logical_w);
        assert!(specs[7].logical_w > specs[2].logical_w);
    }

    #[test]
    fn constrain_rect_to_16_9_locks_all_edges_and_anchors_opposite_side() {
        // Right edge drag -> width drives height, left & top anchored
        let r_right = constrain_rect_to_16_9(2, (100, 50, 1060, 700), 720, 405);
        assert_eq!(r_right, (100, 50, 1060, 590));
        // Left edge drag -> right anchored
        let r_left = constrain_rect_to_16_9(1, (40, 50, 1000, 700), 720, 405);
        assert_eq!(r_left, (40, 50, 1000, 590));
        // Bottom edge drag -> height drives width, left & top anchored
        let r_bot = constrain_rect_to_16_9(6, (100, 50, 800, 590), 720, 405);
        assert_eq!(r_bot, (100, 50, 1060, 590));
        // Top-left corner drag -> right & bottom anchored
        let r_tl = constrain_rect_to_16_9(4, (100, 100, 1060, 700), 720, 405);
        assert_eq!(r_tl, (100, 160, 1060, 700));
        // Enforces minimum 16:9 floor
        let r_min = constrain_rect_to_16_9(8, (0, 0, 200, 200), 720, 405);
        assert_eq!(r_min, (0, 0, 720, 405));
    }
}
