use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

fn looks_like_easy2agy_proxy(server: &str) -> bool {
    let s = server.trim().to_ascii_lowercase();
    if let Some(port_str) = s.strip_prefix("127.0.0.1:") {
        if let Ok(p) = port_str.parse::<u16>() {
            return (17890..=17940).contains(&p);
        }
    }
    false
}

pub fn recover_stale_proxy_if_needed(backup_path: &Path) {
    if backup_path.exists() {
        let _ = restore_system_proxy(backup_path);
        return;
    }
    if let Ok(cur) = read_current_system_proxy() {
        if cur.enabled && looks_like_easy2agy_proxy(&cur.server) {
            let port_listening = std::net::TcpStream::connect(&cur.server).is_ok();
            if !port_listening {
                let _ = restore_system_proxy(backup_path);
            }
        }
    }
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
    const PROXY_OVERRIDE_LIST: &str = "localhost;127.*;10.*;172.16.*;172.17.*;172.18.*;172.19.*;172.20.*;172.21.*;172.22.*;172.23.*;172.24.*;172.25.*;172.26.*;172.27.*;172.28.*;172.29.*;172.30.*;172.31.*;192.168.*;*.local;*.cn;<local>";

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
        Ok(())
    }

    pub fn restore_system_proxy(backup_path: &Path) -> Result<()> {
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

    pub fn detect_running_processes() -> RunningProcesses {
        let mut res = RunningProcesses::default();
        let out = Command::new("tasklist")
            .args(["/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(o) = out {
            let text = String::from_utf8_lossy(&o.stdout).to_ascii_lowercase();
            if text.contains("\"antigravity.exe\"") {
                res.antigravity_running = true;
            }
            for (proc_name, label) in [
                ("clash-verge.exe", "Clash Verge"),
                ("clash for windows.exe", "Clash for Windows"),
                ("clash-nyanpasu.exe", "Clash Nyanpasu"),
                ("flclash.exe", "FlClash"),
                ("v2rayn.exe", "v2rayN"),
                ("nekoray.exe", "NekoRay"),
                ("shadowsocks.exe", "Shadowsocks"),
            ] {
                if text.contains(&format!("\"{}\"", proc_name)) {
                    res.other_proxies.push(label.to_string());
                }
            }
        }
        res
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
        Ok(())
    }

    pub fn restore_system_proxy(backup_path: &Path) -> Result<()> {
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
                ("clashx", "ClashX"),
                ("mihomo", "Mihomo"),
                ("surge", "Surge"),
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

/// Install a visible panic hook so GUI builds never fail silently without telling the user why.
pub fn install_panic_hook(app_name: &'static str) {
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("{} 启动或运行遇到异常：\n\n{}", app_name, info);
        let log_path = std::env::temp_dir().join("easy2agy_error.log");
        let _ = std::fs::write(&log_path, &msg);
        show_error_messagebox(
            app_name,
            &format!("{}\n\n错误日志已保存到：{}", msg, log_path.display()),
        );
    }));
}
