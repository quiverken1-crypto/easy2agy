use crate::config::InstallPointer;
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use crate::win_sys::{remove_shortcuts_and_uninstall_registry, restore_system_proxy};
use anyhow::{bail, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const MANAGED_SUBFOLDER_NAME: &str = "Easy2AGY_App";
pub const MARKER_FILE_NAME: &str = ".easy2agy_managed.json";
const MARKER_MAGIC: &str = "EASY2AGY_MANAGED_DIR_V1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedDirMarker {
    pub magic: String,
    pub install_dir: String,
    pub app_title: String,
    pub workspace_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallPlan {
    pub install_dir: String,
    pub is_verified_managed_dir: bool,
    pub workspace_dir: String,
    pub workspace_exists: bool,
    pub workspace_file_count: usize,
    pub has_external_user_files: bool,
    pub external_entries: Vec<String>,
    pub will_remove_items: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallOutcome {
    pub removed_items: Vec<String>,
    pub preserved_items: Vec<String>,
    pub folder_fully_removed: bool,
    pub deferred_self_delete: bool,
    pub summary: String,
}

/// Normalize ANY user-picked folder so Easy2AGY ALWAYS installs inside a dedicated
/// `Easy2AGY_App` subfolder — never dumping files directly into a drive root (`D:\`),
/// Desktop, Documents, or a user's organized tools folder (`D:\常用软件`).
pub fn resolve_isolated_install_dir(picked: &Path) -> PathBuf {
    // If user already picked an existing Easy2AGY managed directory, keep it as-is.
    if picked.join(MARKER_FILE_NAME).exists() {
        return picked.to_path_buf();
    }

    let last_name = picked
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    if last_name.eq_ignore_ascii_case(MANAGED_SUBFOLDER_NAME) {
        return picked.to_path_buf();
    }

    picked.join(MANAGED_SUBFOLDER_NAME)
}

/// Write the ownership marker inside `<install_dir>` when installing so the uninstaller
/// can strictly verify folder ownership and refuse accidental deletion of unrelated folders.
pub fn write_managed_marker(install_dir: &Path, app_title: &str, workspace_name: &str) -> Result<()> {
    std::fs::create_dir_all(install_dir)?;
    let canon = normalize_path_str(install_dir);
    let marker = ManagedDirMarker {
        magic: MARKER_MAGIC.to_string(),
        install_dir: canon,
        app_title: app_title.to_string(),
        workspace_name: workspace_name.to_string(),
        created_at: Utc::now(),
    };
    let path = install_dir.join(MARKER_FILE_NAME);
    std::fs::write(path, serde_json::to_string_pretty(&marker)?)?;
    Ok(())
}

pub fn read_managed_marker(install_dir: &Path) -> Option<ManagedDirMarker> {
    let text = std::fs::read_to_string(install_dir.join(MARKER_FILE_NAME)).ok()?;
    let m: ManagedDirMarker = serde_json::from_str(&text).ok()?;
    if m.magic == MARKER_MAGIC {
        Some(m)
    } else {
        None
    }
}

/// Safety guard: never treat a drive root, Windows dir, Program Files, Desktop, Documents, or UserProfile as deletable.
pub fn is_dangerous_root_path(dir: &Path) -> bool {
    // Drive root like C:\ or D:\ has parent() == None
    if dir.parent().is_none() {
        return true;
    }
    let norm = normalize_path_str(dir).to_ascii_lowercase();
    let trimmed = norm.trim_end_matches('\\');
    if trimmed.len() <= 3 {
        return true;
    }
    let protected: Vec<Option<PathBuf>> = vec![
        dirs::home_dir(),
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::data_local_dir(),
        dirs::data_dir(),
        Some(PathBuf::from(r"C:\Windows")),
        Some(PathBuf::from(r"C:\Program Files")),
        Some(PathBuf::from(r"C:\Program Files (x86)")),
    ];
    for p in protected.into_iter().flatten() {
        let pn = normalize_path_str(&p).to_ascii_lowercase();
        if trimmed == pn.trim_end_matches('\\') {
            return true;
        }
    }
    false
}

/// Inspect the installation directory before uninstalling so the UI can show
/// the exact safe allowlist and warn if any extra personal files exist.
pub fn inspect_uninstall_plan(install_dir: &Path, default_workspace_name: &str) -> UninstallPlan {
    let marker = read_managed_marker(install_dir);
    let is_verified = !is_dangerous_root_path(install_dir)
        && marker
            .as_ref()
            .map(|m| {
                normalize_path_str(install_dir)
                    .eq_ignore_ascii_case(m.install_dir.trim_end_matches('\\'))
            })
            .unwrap_or(false);

    let ws_name = marker
        .as_ref()
        .map(|m| m.workspace_name.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_workspace_name);
    let ws_path = install_dir.join(ws_name);
    let ws_exists = ws_path.exists();
    let ws_file_count = if ws_exists {
        count_files_shallow(&ws_path)
    } else {
        0
    };

    let managed_names: [&str; 14] = [
        "core",
        "data",
        "cache",
        "tools",
        "outputs",
        "antigravity",
        "easy2agy.exe",
        "easy2agy",
        "easy2agy-setup.exe",
        "easy2agy-setup",
        "网络一键恢复.bat",
        "网络一键恢复.command",
        MARKER_FILE_NAME,
        ws_name,
    ];

    let mut external_entries = Vec::new();
    if let Ok(rd) = std::fs::read_dir(install_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let known = managed_names
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&name));
            if !known {
                external_entries.push(name);
            }
        }
    }

    let will_remove_items = vec![
        "关闭加速并安全恢复 Windows 正常网络代理".to_string(),
        "卸载 Antigravity 客户端程序（antigravity 文件夹）".to_string(),
        "删除内置加速内核、工具包、订阅缓存与日志（core / tools / data / cache）".to_string(),
        "删除桌面与开始菜单快捷方式及系统卸载项".to_string(),
        "删除主程序 Easy2AGY.exe（绝不删除您的个人文件与产出文件夹）".to_string(),
    ];

    UninstallPlan {
        install_dir: install_dir.display().to_string(),
        is_verified_managed_dir: is_verified,
        workspace_dir: ws_path.display().to_string(),
        workspace_exists: ws_exists,
        workspace_file_count: ws_file_count,
        has_external_user_files: !external_entries.is_empty(),
        external_entries,
        will_remove_items,
    }
}

/// Execute a strictly allowlisted, zero-accidental-delete uninstall!
/// NEVER blindly runs recursive deletion on unknown files or parent directories.
pub fn execute_safe_uninstall(
    install_dir: &Path,
    app_title: &str,
    workspace_name: &str,
    delete_workspace: bool,
    remove_antigravity: bool,
    schedule_self_delete: bool,
) -> Result<UninstallOutcome> {
    execute_safe_uninstall_opts(
        install_dir,
        app_title,
        workspace_name,
        delete_workspace,
        remove_antigravity,
        schedule_self_delete,
        true,
    )
}

pub fn execute_safe_uninstall_opts(
    install_dir: &Path,
    app_title: &str,
    workspace_name: &str,
    delete_workspace: bool,
    remove_antigravity: bool,
    schedule_self_delete: bool,
    touch_system_integration: bool,
) -> Result<UninstallOutcome> {
    if is_dangerous_root_path(install_dir) {
        bail!(
            "安全保护拦截：检测到路径「{}」属于系统目录或磁盘根目录，已拒绝卸载删除操作。",
            install_dir.display()
        );
    }

    let mut removed = Vec::new();
    let mut preserved = Vec::new();

    // 1. Always restore Windows system proxy first so network is guaranteed working!
    if touch_system_integration {
        let backup = install_dir.join("data").join("proxy_backup.json");
        let _ = restore_system_proxy(&backup);
        removed.push("已恢复 Windows 正常网络设置".to_string());
    }

    // 2. Surgically stop ONLY processes launched from inside `install_dir` (never unrelated apps!)
    if touch_system_integration {
        stop_processes_under_dir(install_dir);
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    // 3. Uninstall Antigravity cleanly if requested
    if remove_antigravity {
        let agy_dir = install_dir.join("antigravity");
        #[cfg(target_os = "windows")]
        {
            let agy_uninst = agy_dir.join("Uninstall Antigravity.exe");
            if agy_uninst.exists() {
                let _ = Command::new(&agy_uninst)
                    .args(["/S", "/currentuser"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
                std::thread::sleep(std::time::Duration::from_millis(800));
            }
        }
        if agy_dir.exists() && std::fs::remove_dir_all(&agy_dir).is_ok() {
            removed.push("已卸载并清理 Antigravity 客户端目录".to_string());
        }
    } else if install_dir.join("antigravity").exists() {
        preserved.push("按您的选择保留了 Antigravity 客户端".to_string());
    }

    // 4. Remove ONLY explicitly allowlisted managed subdirectories & files
    for sub in ["core", "data", "cache", "tools"] {
        let p = install_dir.join(sub);
        if p.exists() && std::fs::remove_dir_all(&p).is_ok() {
            removed.push(format!("已清理内部目录 {}", sub));
        }
    }

    // Capture workspace name BEFORE removing marker file!
    let marker_ws = read_managed_marker(install_dir)
        .map(|m| m.workspace_name)
        .unwrap_or_else(|| workspace_name.to_string());

    for fname in ["网络一键恢复.bat", "网络一键恢复.command", MARKER_FILE_NAME] {
        let p = install_dir.join(fname);
        if p.exists() && std::fs::remove_file(&p).is_ok() {
            removed.push(format!("已删除 {}", fname));
        }
    }

    // 5. Handle user's AI workspace & outputs carefully (preserved by default!)
    let ws_dir = install_dir.join(&marker_ws);
    if ws_dir.exists() {
        if delete_workspace {
            if std::fs::remove_dir_all(&ws_dir).is_ok() {
                removed.push(format!("已删除工作区「{}」", marker_ws));
            }
        } else {
            preserved.push(format!("已为您安全保留「{}」中的个人文件", marker_ws));
        }
    }
    let outputs_dir = install_dir.join("outputs");
    if outputs_dir.exists() {
        preserved.push("已为您安全保留「outputs」中的 AI 产出与转换文件".to_string());
    }

    // 6. Remove shortcuts, Start Menu folder, Uninstall registry entry, and %LOCALAPPDATA%\Easy2AGY pointer
    if touch_system_integration {
        let _ = remove_shortcuts_and_uninstall_registry(app_title);
        if let Some(ptr) = InstallPointer::pointer_path() {
            let _ = std::fs::remove_file(&ptr);
            if let Some(parent) = ptr.parent() {
                let _ = std::fs::remove_dir(parent); // non-recursive: only removes if empty!
            }
        }
        removed.push("已清理桌面与开始菜单快捷方式及系统卸载项".to_string());
    }

    // Check whether any unrelated user files remain inside install_dir
    let self_bin_name = if cfg!(target_os = "windows") { "Easy2AGY.exe" } else { "Easy2AGY" };
    let self_exe = install_dir.join(self_bin_name);
    let mut extra_remaining = Vec::new();
    if let Ok(rd) = std::fs::read_dir(install_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.eq_ignore_ascii_case("Easy2AGY.exe")
                && !name.eq_ignore_ascii_case("Easy2AGY")
                && !name.eq_ignore_ascii_case("outputs")
                && !name.eq_ignore_ascii_case(&marker_ws)
            {
                extra_remaining.push(name);
            }
        }
    }
    if !extra_remaining.is_empty() {
        preserved.push(format!(
            "检测到并安全保留了目录内其他内容：{}",
            extra_remaining.join("、")
        ));
    }

    // 7. Delete Easy2AGY.exe itself (either directly if running from another binary, or via safe delayed cmd)
    let mut deferred_self_delete = false;
    let mut folder_fully_removed = false;

    if schedule_self_delete && self_exe.exists() {
        schedule_safe_self_cleanup(&self_exe, install_dir);
        deferred_self_delete = true;
        removed.push("将在关闭窗口 1 秒后自动清理主程序 Easy2AGY.exe".to_string());
    } else {
        if self_exe.exists() {
            let _ = std::fs::remove_file(&self_exe);
            removed.push("已删除主程序 Easy2AGY.exe".to_string());
        }
        // Non-recursive remove_dir: ONLY removes install_dir if it is 100% empty!
        if std::fs::remove_dir(install_dir).is_ok() {
            folder_fully_removed = true;
        }
    }

    let summary = if preserved.is_empty() {
        "卸载已完成！程序、加速内核与快捷方式均已干净移除，网络已恢复正常。".to_string()
    } else {
        format!(
            "卸载已完成，网络已恢复正常！同时按安全策略为您保留了：{}。",
            preserved.join("；")
        )
    };

    Ok(UninstallOutcome {
        removed_items: removed,
        preserved_items: preserved,
        folder_fully_removed,
        deferred_self_delete,
        summary,
    })
}

/// Surgically stop ONLY `Easy2AGY` and `mihomo` launched from inside `install_dir`
/// (used before overwrite-upgrade so existing binaries release file locks safely without touching Antigravity or unrelated apps).
pub fn stop_easy2agy_and_mihomo_under_dir(install_dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let dir_escaped = normalize_path_str(install_dir).replace('\'', "''");
        let ps = format!(
            r#"$root = '{dir}'; Get-CimInstance Win32_Process | Where-Object {{ $_.ExecutablePath -and $_.ExecutablePath.StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase) -and ($_.Name -in @('Easy2AGY.exe','mihomo.exe')) }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"#,
            dir = dir_escaped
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
    }
    #[cfg(not(target_os = "windows"))]
    {
        let prefix = normalize_path_str(install_dir);
        let _ = Command::new("pkill")
            .args(["-f", &format!("{}/Easy2AGY", prefix)])
            .output();
        let _ = Command::new("pkill")
            .args(["-f", &format!("{}/core/mihomo", prefix)])
            .output();
    }
}

fn stop_processes_under_dir(install_dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let dir_escaped = normalize_path_str(install_dir).replace('\'', "''");
        let ps = format!(
            r#"$root = '{dir}'; Get-CimInstance Win32_Process | Where-Object {{ $_.ExecutablePath -and $_.ExecutablePath.StartsWith($root, [System.StringComparison]::OrdinalIgnoreCase) -and ($_.Name -in @('mihomo.exe','Antigravity.exe')) }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"#,
            dir = dir_escaped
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
    }
    #[cfg(not(target_os = "windows"))]
    {
        let prefix = normalize_path_str(install_dir);
        let _ = Command::new("pkill")
            .args(["-f", &format!("{}/core/mihomo", prefix)])
            .output();
    }
}

/// Spawn a hidden delayed cleanup that ONLY deletes `Easy2AGY` binary and attempts a NON-RECURSIVE `rmdir`
/// on `install_dir` (which guarantees it will ONLY succeed if the folder is 100% empty!).
fn schedule_safe_self_cleanup(self_exe: &Path, install_dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        // Use hidden PowerShell with -LiteralPath instead of `cmd.exe /C` to avoid Rust's `\"` quoting bug.
        let exe_s = self_exe
            .display()
            .to_string()
            .trim_start_matches(r"\\?\")
            .replace('\'', "''");
        let dir_s = install_dir
            .display()
            .to_string()
            .trim_start_matches(r"\\?\")
            .replace('\'', "''");
        let ps = format!(
            "Start-Sleep -Seconds 2; \
             Remove-Item -LiteralPath '{exe}' -Force -ErrorAction SilentlyContinue; \
             if ((Test-Path -LiteralPath '{dir}') -and ((Get-ChildItem -LiteralPath '{dir}' -Force -ErrorAction SilentlyContinue | Measure-Object).Count -eq 0)) {{ \
                 Remove-Item -LiteralPath '{dir}' -Force -ErrorAction SilentlyContinue \
             }}",
            exe = exe_s,
            dir = dir_s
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
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let exe_s = self_exe.display().to_string().replace('\'', "'\\''");
        let dir_s = install_dir.display().to_string().replace('\'', "'\\''");
        let script = format!("sleep 2; rm -f '{}'; rmdir '{}' 2>/dev/null || true", exe_s, dir_s);
        let _ = Command::new("sh").args(["-c", &script]).spawn();
    }
}

fn count_files_shallow(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().count())
        .unwrap_or(0)
}

fn normalize_path_str(p: &Path) -> String {
    let raw = std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .display()
        .to_string();
    raw.strip_prefix(r"\\?\")
        .unwrap_or(&raw)
        .trim_end_matches('\\')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_creates_isolated_subfolder() {
        assert_eq!(
            resolve_isolated_install_dir(Path::new(r"D:\")),
            PathBuf::from(r"D:\Easy2AGY_App")
        );
        assert_eq!(
            resolve_isolated_install_dir(Path::new(r"D:\常用软件")),
            PathBuf::from(r"D:\常用软件\Easy2AGY_App")
        );
        assert_eq!(
            resolve_isolated_install_dir(Path::new(r"D:\常用软件\Easy2AGY_App")),
            PathBuf::from(r"D:\常用软件\Easy2AGY_App")
        );
    }

    #[test]
    fn rejects_dangerous_roots() {
        assert!(is_dangerous_root_path(Path::new(r"C:\")));
        assert!(is_dangerous_root_path(Path::new(r"D:\")));
        assert!(is_dangerous_root_path(Path::new(r"C:\Windows")));
        assert!(!is_dangerous_root_path(Path::new(r"D:\Easy2AGY_App")));
    }

    #[test]
    fn uninstall_preserves_workspace_and_external_user_files() {
        let base = std::env::temp_dir().join(format!("e2agy_uninst_test_{}", rand::random::<u32>()));
        let inst = base.join(MANAGED_SUBFOLDER_NAME);
        std::fs::create_dir_all(inst.join("core")).unwrap();
        std::fs::create_dir_all(inst.join("data")).unwrap();
        std::fs::create_dir_all(inst.join("我的AI工作区")).unwrap();
        std::fs::write(inst.join("core").join("mihomo.exe"), b"fake").unwrap();
        std::fs::write(inst.join("Easy2AGY.exe"), b"fake").unwrap();
        std::fs::write(inst.join("我的AI工作区").join("妈妈的菜谱.txt"), b"important").unwrap();
        // Also simulate an unrelated user file placed inside install_dir
        std::fs::write(inst.join("家庭合照.jpg"), b"photo").unwrap();

        write_managed_marker(&inst, "测试助手", "我的AI工作区").unwrap();

        let plan = inspect_uninstall_plan(&inst, "我的AI工作区");
        assert!(plan.is_verified_managed_dir);
        assert!(plan.has_external_user_files);
        assert!(plan.external_entries.contains(&"家庭合照.jpg".to_string()));

        // Execute uninstall with delete_workspace = false (isolated test mode)
        let outcome = execute_safe_uninstall_opts(&inst, "测试助手", "我的AI工作区", false, false, false, false).unwrap();
        assert!(!outcome.folder_fully_removed);
        // Managed dirs & binary MUST be gone
        assert!(!inst.join("core").exists());
        assert!(!inst.join("data").exists());
        assert!(!inst.join("Easy2AGY.exe").exists());
        // Personal files MUST be preserved!
        assert!(inst.join("我的AI工作区").join("妈妈的菜谱.txt").exists());
        assert!(inst.join("家庭合照.jpg").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uninstall_removes_empty_folder_cleanly_when_no_user_files() {
        let base = std::env::temp_dir().join(format!("e2agy_uninst_clean_{}", rand::random::<u32>()));
        let inst = base.join(MANAGED_SUBFOLDER_NAME);
        std::fs::create_dir_all(inst.join("core")).unwrap();
        std::fs::create_dir_all(inst.join("data")).unwrap();
        std::fs::write(inst.join("Easy2AGY.exe"), b"fake").unwrap();
        write_managed_marker(&inst, "测试助手", "我的AI工作区").unwrap();

        let outcome = execute_safe_uninstall_opts(&inst, "测试助手", "我的AI工作区", true, false, false, false).unwrap();
        assert!(outcome.folder_fully_removed);
        assert!(!inst.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uninstall_cleans_tools_and_preserves_outputs_without_false_external_flag() {
        let base = std::env::temp_dir().join(format!("e2agy_uninst_tools_{}", rand::random::<u32>()));
        let inst = base.join(MANAGED_SUBFOLDER_NAME);
        std::fs::create_dir_all(inst.join("tools").join("ffmpeg")).unwrap();
        std::fs::create_dir_all(inst.join("outputs").join("summaries")).unwrap();
        std::fs::write(inst.join("tools").join("ffmpeg").join("ffmpeg.exe"), b"bin").unwrap();
        std::fs::write(inst.join("outputs").join("summaries").join("note.md"), b"ok").unwrap();
        std::fs::write(inst.join("Easy2AGY.exe"), b"fake").unwrap();
        write_managed_marker(&inst, "测试助手", "我的AI工作区").unwrap();

        let plan = inspect_uninstall_plan(&inst, "我的AI工作区");
        assert!(!plan.has_external_user_files);
        assert!(plan.external_entries.is_empty());

        let outcome = execute_safe_uninstall_opts(&inst, "测试助手", "我的AI工作区", false, false, false, false).unwrap();
        assert!(!inst.join("tools").exists());
        assert!(inst.join("outputs").join("summaries").join("note.md").exists());
        assert!(!outcome.folder_fully_removed);

        let _ = std::fs::remove_dir_all(&base);
    }
}
