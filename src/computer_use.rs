use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};

#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub process_name: String,
    pub title: String,
    pub class_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub minimized: bool,
    pub foreground: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiElementInfo {
    pub index: usize,
    pub name: String,
    pub control_type: String,
    pub automation_id: String,
    pub class_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub enabled: bool,
    pub patterns: Vec<String>,
    pub value_preview: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInspectResult {
    pub window: DesktopWindowInfo,
    pub elements: Vec<UiElementInfo>,
    pub total_descendants: usize,
    pub sparse_hint: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub window_title: Option<String>,
    pub annotated: bool,
    pub element_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CuActionResult {
    pub ok: bool,
    pub method: String,
    pub detail: String,
    pub target_rect: Option<[i32; 4]>,
}

/// Enumerate all visible top-level desktop windows with process names, rects, and foreground status.
pub fn list_desktop_windows() -> Vec<DesktopWindowInfo> {
    #[cfg(target_os = "windows")]
    {
        win::list_windows()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

/// Find a visible desktop window by explicit HWND, process name substring, or title substring.
pub fn find_window(
    hwnd: Option<isize>,
    process: Option<&str>,
    title_contains: Option<&str>,
) -> Option<DesktopWindowInfo> {
    let wins = list_desktop_windows();
    if let Some(h) = hwnd.filter(|&v| v != 0) {
        if let Some(w) = wins.into_iter().find(|w| w.hwnd == h) {
            return Some(w);
        }
        return None;
    }

    let proc_q = process
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let title_q = title_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    let mut matches: Vec<DesktopWindowInfo> = wins
        .into_iter()
        .filter(|w| {
            let proc_ok = proc_q
                .as_deref()
                .map(|p| w.process_name.to_ascii_lowercase().contains(p))
                .unwrap_or(true);
            let title_ok = title_q
                .as_deref()
                .map(|t| w.title.to_lowercase().contains(t))
                .unwrap_or(true);
            proc_ok && title_ok && (proc_q.is_some() || title_q.is_some())
        })
        .collect();

    if let Some(ref p) = proc_q {
        let p_exe = format!("{}.exe", p);
        matches.sort_by_key(|w| {
            let pl = w.process_name.to_ascii_lowercase();
            let exact = pl == *p || pl == p_exe;
            (!exact, w.minimized, !w.foreground, -(w.width as i64 * w.height as i64))
        });
    }
    matches.into_iter().next()
}

pub fn focus_window(hwnd: isize) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        win::focus_window(hwnd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd;
        bail!("当前平台暂不支持 Win32 窗口置前")
    }
}

/// Inspect interactive UI Automation elements inside a window (pure PowerShell UIA, zero Python dep).
/// Sets `sparse_hint = true` when Chromium/Electron/canvas UI exposes very few accessible controls
/// so callers know to fall back to visual screenshot + SoM / coordinate virtual clicking.
pub fn inspect_window_elements(
    hwnd: isize,
    query: Option<&str>,
    max_elements: usize,
) -> Result<WindowInspectResult> {
    #[cfg(target_os = "windows")]
    {
        win::inspect_window_elements(hwnd, query, max_elements)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, query, max_elements);
        bail!("当前平台暂不支持 Windows UI Automation")
    }
}

/// Capture a screenshot PNG of the given window (or full primary screen when `hwnd` is None),
/// optionally drawing numbered Set-of-Marks (SoM) bounding boxes and/or a coordinate grid.
pub fn capture_window_screenshot(
    install_dir: &Path,
    hwnd: Option<isize>,
    annotate_elements: Option<&[UiElementInfo]>,
    draw_grid: bool,
) -> Result<ScreenshotResult> {
    let cache_dir = install_dir.join("data").join("cu_cache");
    std::fs::create_dir_all(&cache_dir)?;
    prune_screenshot_cache(&cache_dir, 20);

    #[cfg(target_os = "windows")]
    {
        win::capture_screenshot(&cache_dir, hwnd, annotate_elements, draw_grid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (cache_dir, hwnd, annotate_elements, draw_grid);
        bail!("当前平台暂不支持原生屏幕截图")
    }
}

/// 3-tier element click inside a target window:
/// - Tier 1 (Zero-cursor): UIA `Invoke` / `SelectionItem` / `Toggle` / `ExpandCollapse`
/// - Tier 2 (Zero-cursor): Win32 `PostMessageW` (`WM_MOUSEMOVE` + `WM_LBUTTONDOWN` + `WM_LBUTTONUP`)
/// - Tier 3 (Atomic Preserve-Cursor Snapback): Only if `fallback_snapback == true`.
pub fn click_element_in_window(
    hwnd: isize,
    query: Option<&str>,
    automation_id: Option<&str>,
    control_type: Option<&str>,
    index: Option<usize>,
    fallback_snapback: bool,
) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        win::click_element_in_window(
            hwnd,
            query,
            automation_id,
            control_type,
            index,
            fallback_snapback,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, query, automation_id, control_type, index, fallback_snapback);
        bail!("当前平台暂不支持 Windows 元素定位点击")
    }
}

/// Set text inside a matching UI element (Tier 1 UIA `ValuePattern.SetValue`, Tier 2 UIA `SetFocus` + UTF-8 clipboard paste).
pub fn set_element_value_in_window(
    hwnd: isize,
    query: Option<&str>,
    automation_id: Option<&str>,
    text: &str,
    press_enter: bool,
) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        win::set_element_value_in_window(hwnd, query, automation_id, text, press_enter)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, query, automation_id, text, press_enter);
        bail!("当前平台暂不支持 Windows 元素文本注入")
    }
}

/// Virtual click at screen/window coordinates:
/// - `mode == "background"` (default): Zero-cursor Win32 `PostMessageW` to `hwnd` client coords.
/// - `mode == "snapback"`: Atomic Preserve-Cursor (`GetCursorPos` -> `SendInput` -> `SetCursorPos`).
pub fn virtual_click_coords(
    hwnd: Option<isize>,
    x: i32,
    y: i32,
    button: &str,
    clicks: u32,
    mode: &str,
) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        win::virtual_click_coords(hwnd, x, y, button, clicks.max(1).min(3), mode)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, x, y, button, clicks, mode);
        bail!("当前平台暂不支持虚拟坐标点击")
    }
}

/// Send a hotkey combo (e.g. `["ctrl", "v"]`, `["enter"]`, `["alt", "tab"]`) to an optional target window.
pub fn send_hotkey(hwnd: Option<isize>, keys: &[String]) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        win::send_hotkey(hwnd, keys)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, keys);
        bail!("当前平台暂不支持快捷键投递")
    }
}

/// Type Unicode/Chinese text into a window safely via clipboard paste (`Ctrl+V`).
pub fn type_text_into_window(
    hwnd: Option<isize>,
    text: &str,
    press_enter: bool,
) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        win::type_text_into_window(hwnd, text, press_enter)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, text, press_enter);
        bail!("当前平台暂不支持文本注入")
    }
}

/// Place real file paths onto the Windows clipboard in `CF_HDROP` format so `Ctrl+V` attaches them cleanly.
pub fn set_clipboard_files_hdrop(paths: &[PathBuf]) -> Result<()> {
    let valid: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
    if valid.is_empty() {
        bail!("没有可放入剪贴板的有效文件");
    }
    #[cfg(target_os = "windows")]
    {
        win::set_clipboard_files_hdrop(&valid)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = valid;
        bail!("当前平台暂不支持 CF_HDROP 文件剪贴板")
    }
}

/// Strictly match ONLY the real Google Antigravity Desktop main window (`Antigravity.exe`).
/// Never matches:
/// - Easy2AGY itself (`w.pid == self_pid` or title `"Antigravity AI 助手"`),
/// - Third-party companion apps (`antigravity-tools.exe`, `Antigravity Tools`),
/// - Background/IPC/tray helper windows (`Chrome_WidgetWin_0`, `Electron_NotifyIconHostWindow`, `OleDdeWndClass`, IME).
pub fn is_real_antigravity_desktop_window(w: &DesktopWindowInfo, self_pid: u32) -> bool {
    if w.pid == self_pid {
        return false;
    }
    let proc_low = w.process_name.trim().to_ascii_lowercase();
    if proc_low != "antigravity.exe" && proc_low != "antigravity" {
        return false;
    }
    let cls_low = w.class_name.trim().to_ascii_lowercase();
    if cls_low.contains("widgetwin_0")
        || cls_low.contains("notifyicon")
        || cls_low.contains("dde")
        || cls_low.contains("power")
        || cls_low == "ime"
        || cls_low.contains("msctfime")
    {
        return false;
    }
    if !w.minimized && (w.width < 200 || w.height < 150) {
        return false;
    }
    true
}

/// Find the real Google Antigravity Desktop top-level window (including when minimized to taskbar).
pub fn find_antigravity_desktop_window() -> Option<DesktopWindowInfo> {
    let self_pid = std::process::id();
    let mut matches: Vec<DesktopWindowInfo> = list_desktop_windows()
        .into_iter()
        .filter(|w| is_real_antigravity_desktop_window(w, self_pid))
        .collect();
    matches.sort_by_key(|w| {
        let is_main_cls = w.class_name.eq_ignore_ascii_case("Chrome_WidgetWin_1");
        (!is_main_cls, w.minimized, !w.foreground, -(w.width as i64 * w.height as i64))
    });
    matches.into_iter().next()
}

/// Locate the running Antigravity Desktop window, focus its real `ComboBox`/`Edit` chat composer,
/// place the staged files onto clipboard (`CF_HDROP`), and paste (`Ctrl+V`) so files attach directly in chat.
pub fn paste_files_into_antigravity(paths: &[PathBuf]) -> Result<CuActionResult> {
    let valid: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
    if valid.is_empty() {
        bail!("没有可粘贴到 Antigravity 的文件");
    }
    let Some(win_info) = find_antigravity_desktop_window() else {
        bail!("未检测到已打开的 Antigravity 桌面端窗口");
    };

    #[cfg(target_os = "windows")]
    {
        let _ = focus_window(win_info.hwnd);
        std::thread::sleep(std::time::Duration::from_millis(160));
        let _ = win::focus_antigravity_composer(win_info.hwnd);
        win::set_clipboard_files_hdrop(&valid)?;
        std::thread::sleep(std::time::Duration::from_millis(90));
        let keys = vec!["ctrl".to_string(), "v".to_string()];
        win::send_hotkey(Some(win_info.hwnd), &keys)?;
        Ok(CuActionResult {
            ok: true,
            method: "cf_hdrop_paste".into(),
            detail: format!("已将 {} 份文件粘贴到 Antigravity「{}」", valid.len(), win_info.title),
            target_rect: Some([win_info.x, win_info.y, win_info.width, win_info.height]),
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (valid, win_info);
        bail!("当前平台暂不支持自动粘贴文件到 Antigravity")
    }
}

/// Best-effort UIA navigation to a project chat inside the running Antigravity Desktop window.
/// Matches `?project=<project_id>` hyperlinks directly instead of merely toggling the sidebar accordion.
pub fn select_antigravity_project(project_name: &str) -> Result<CuActionResult> {
    select_antigravity_project_with_id(Some(crate::antigravity::EASY2AGY_PROJECT_ID), project_name, false)
}

pub fn select_antigravity_project_with_id(
    project_id: Option<&str>,
    project_name: &str,
    open_new_chat: bool,
) -> Result<CuActionResult> {
    let Some(win_info) = find_antigravity_desktop_window() else {
        bail!("未检测到已打开的 Antigravity 桌面端窗口");
    };
    let _ = focus_window(win_info.hwnd);
    #[cfg(target_os = "windows")]
    {
        win::open_antigravity_project_chat(win_info.hwnd, project_id, project_name, open_new_chat)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (project_id, open_new_chat);
        click_element_in_window(win_info.hwnd, Some(project_name), None, None, None, false)
    }
}

/// Unified end-to-end Antigravity Desktop task driver:
/// 1. Ensures Antigravity is running and brought to foreground reliably (cold-launch polling up to 18s).
/// 2. Opens the project chat via real `?project=<id>` Hyperlink `InvokePattern` (not accordion toggle).
/// 3. Focuses the real `ComboBox` (`消息输入框`) composer via UIA + atomic snapback click.
/// 4. Pastes optional `CF_HDROP` files and UTF-8 prompt text, then submits (or falls back to capped deeplink + diagnostic shot).
#[allow(clippy::too_many_arguments)]
pub fn drive_antigravity_task(
    exe_path: Option<&Path>,
    proxy_port: Option<u16>,
    workspace_dir: &Path,
    project_id: &str,
    project_name: &str,
    prompt: Option<&str>,
    files: &[PathBuf],
    auto_submit: bool,
    cache_dir: Option<&Path>,
) -> Result<CuActionResult> {
    #[cfg(target_os = "windows")]
    {
        let valid_files: Vec<PathBuf> = files.iter().filter(|p| p.exists()).cloned().collect();
        let clean_prompt = prompt.map(str::trim).filter(|s| !s.is_empty());
        let want_followup = clean_prompt.is_some() || !valid_files.is_empty();

        let existing = find_antigravity_desktop_window();
        let win_info = if let Some(w) = existing {
            let _ = focus_window(w.hwnd);
            std::thread::sleep(std::time::Duration::from_millis(180));
            win::wake_chromium_accessibility(w.hwnd);
            w
        } else {
            if let Some(exe) = exe_path.filter(|p| p.exists()) {
                crate::antigravity::launch_antigravity(exe, proxy_port, Some(workspace_dir))?;
            } else {
                crate::antigravity::open_antigravity_deeplink(None, proxy_port, "antigravity://open")?;
            }

            let start = std::time::Instant::now();
            let mut hwnd_first_seen: Option<std::time::Instant> = None;
            let mut ready_win: Option<DesktopWindowInfo> = None;
            let mut tried_deeplink_wake = false;
            while start.elapsed() < std::time::Duration::from_secs(18) {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if let Some(w) = find_antigravity_desktop_window() {
                    let seen_at = *hwnd_first_seen.get_or_insert_with(std::time::Instant::now);
                    let _ = focus_window(w.hwnd);
                    win::wake_chromium_accessibility(w.hwnd);
                    if !want_followup {
                        if seen_at.elapsed() >= std::time::Duration::from_millis(900) {
                            ready_win = Some(w);
                            break;
                        }
                    } else {
                        let probe = win::find_antigravity_composer_rect(w.hwnd);
                        if probe.is_some() || seen_at.elapsed() >= std::time::Duration::from_secs(8) {
                            ready_win = Some(w);
                            break;
                        }
                    }
                } else if !tried_deeplink_wake && start.elapsed() >= std::time::Duration::from_secs(4) {
                    tried_deeplink_wake = true;
                    let _ = crate::antigravity::open_antigravity_deeplink(
                        exe_path,
                        proxy_port,
                        "antigravity://open",
                    );
                }
            }
            let Some(w) = ready_win else {
                bail!("已尝试启动 Antigravity 桌面端，但 18 秒内未检测到窗口就绪");
            };
            let _ = focus_window(w.hwnd);
            w
        };

        // Step B: If purely opening Antigravity and it's already in the target project, keep ongoing chat intact.
        if !want_followup && win::is_antigravity_already_in_project(win_info.hwnd, project_name) {
            return Ok(CuActionResult {
                ok: true,
                method: "agy_already_in_project".into(),
                detail: format!("已置前 Antigravity（当前已在「{}」项目内）", project_name),
                target_rect: Some([win_info.x, win_info.y, win_info.width, win_info.height]),
            });
        }

        // Navigate via real sidebar ?project=<id> Hyperlink InvokePattern, or open New Chat and pick workspace dropdown
        let nav_res = win::open_antigravity_project_chat(
            win_info.hwnd,
            Some(project_id),
            project_name,
            true,
        );
        if let Ok(ref nav) = nav_res {
            if nav.ok && nav.method == "uia_new_chat" {
                std::thread::sleep(std::time::Duration::from_millis(550));
                let _ = win::select_workspace_in_new_convo(win_info.hwnd, project_name);
            } else if nav.ok && nav.method.starts_with("uia_") {
                std::thread::sleep(std::time::Duration::from_millis(650));
            }
        }

        // Step C: Pure open-project request finishes here
        if !want_followup {
            return Ok(CuActionResult {
                ok: true,
                method: "agy_open_project".into(),
                detail: format!("已置前 Antigravity 并进入项目「{}」", project_name),
                target_rect: Some([win_info.x, win_info.y, win_info.width, win_info.height]),
            });
        }

        // Step D: Locate & focus real Antigravity composer (retry up to 3x after navigation)
        let _ = focus_window(win_info.hwnd);
        let mut composer_hit: Option<(i32, i32, [i32; 4])> = None;
        for attempt in 0..3 {
            if let Ok(Some(hit)) = win::focus_antigravity_composer(win_info.hwnd) {
                composer_hit = Some(hit);
                break;
            }
            if attempt < 2 {
                std::thread::sleep(std::time::Duration::from_millis(450));
            }
        }

        if let Some((_cx, cy, rect)) = composer_hit {
            if !valid_files.is_empty() {
                let _ = win::set_clipboard_files_hdrop(&valid_files);
                std::thread::sleep(std::time::Duration::from_millis(90));
                let _ = win::send_hotkey(Some(win_info.hwnd), &["ctrl".to_string(), "v".to_string()]);
                std::thread::sleep(std::time::Duration::from_millis(450));
            }
            if let Some(p) = clean_prompt {
                let _ = win::focus_antigravity_composer(win_info.hwnd);
                crate::win_sys::copy_text_to_clipboard(p)?;
                std::thread::sleep(std::time::Duration::from_millis(80));
                let _ = win::send_hotkey(Some(win_info.hwnd), &["ctrl".to_string(), "v".to_string()]);
                std::thread::sleep(std::time::Duration::from_millis(180));
            }
            if auto_submit {
                let _ = win::click_antigravity_send_or_enter(win_info.hwnd, cy);
            }
            let detail = match (valid_files.len(), clean_prompt.is_some(), auto_submit) {
                (n, true, true) if n > 0 => format!("已在 Antigravity「{}」粘贴 {} 份文件、填入指令并自动发送", project_name, n),
                (n, true, false) if n > 0 => format!("已在 Antigravity「{}」粘贴 {} 份文件并填入指令", project_name, n),
                (n, false, _) if n > 0 => format!("已在 Antigravity「{}」粘贴 {} 份文件", project_name, n),
                (_, true, true) => format!("已在 Antigravity「{}」填入指令并自动发送", project_name),
                _ => format!("已在 Antigravity「{}」填入指令", project_name),
            };
            return Ok(CuActionResult {
                ok: true,
                method: "agy_cu_drive".into(),
                detail,
                target_rect: Some(rect),
            });
        }

        // Fallback: Composer wasn't exposed by UIA -> copy full prompt, open safe capped deeplink, optional diagnostic shot
        if let Some(p) = clean_prompt {
            let _ = crate::win_sys::copy_text_to_clipboard(p);
            let dl = crate::antigravity::build_antigravity_open_deeplink(p);
            let _ = crate::antigravity::open_antigravity_deeplink(exe_path, proxy_port, &dl);
        }
        if let Some(dir) = cache_dir {
            let _ = std::fs::create_dir_all(dir);
            prune_screenshot_cache(dir, 20);
            let _ = win::capture_screenshot(dir, Some(win_info.hwnd), None, true);
        }
        Ok(CuActionResult {
            ok: true,
            method: "agy_deeplink_fallback".into(),
            detail: format!("已唤起 Antigravity「{}」并通过深度链接填入任务（完整内容已复制到剪贴板）", project_name),
            target_rect: Some([win_info.x, win_info.y, win_info.width, win_info.height]),
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (project_id, project_name, files, auto_submit, cache_dir);
        if let Some(exe) = exe_path.filter(|p| p.exists()) {
            let _ = crate::antigravity::launch_antigravity(exe, proxy_port, Some(workspace_dir));
        }
        if let Some(p) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let dl = crate::antigravity::build_antigravity_open_deeplink(p);
            let _ = crate::antigravity::open_antigravity_deeplink(exe_path, proxy_port, &dl);
        }
        Ok(CuActionResult {
            ok: true,
            method: "agy_open_fallback".into(),
            detail: "已唤起 Antigravity 桌面端".into(),
            target_rect: None,
        })
    }
}

/// Prune old screenshots in `cu_cache`, keeping only the newest `keep_max` PNG files.
pub fn prune_screenshot_cache(cache_dir: &Path, keep_max: usize) {
    let Ok(rd) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut shots: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png") {
                let mt = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                Some((mt, p))
            } else {
                None
            }
        })
        .collect();
    if shots.len() <= keep_max {
        return;
    }
    shots.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in shots.into_iter().skip(keep_max) {
        let _ = std::fs::remove_file(old_path);
    }
}

/// Map a human-readable key name (e.g. `"ctrl"`, `"shift"`, `"alt"`, `"enter"`, `"v"`) to Windows VK code.
pub fn map_key_name_to_vk(key: &str) -> Option<u16> {
    let low = key.trim().to_ascii_lowercase();
    let vk = match low.as_str() {
        "ctrl" | "control" => 0x11,
        "shift" => 0x10,
        "alt" | "menu" => 0x12,
        "win" | "meta" | "super" => 0x5B,
        "enter" | "return" => 0x0D,
        "esc" | "escape" => 0x1B,
        "tab" => 0x09,
        "space" => 0x20,
        "backspace" | "bs" => 0x08,
        "delete" | "del" => 0x2E,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "home" => 0x24,
        "end" => 0x23,
        "pgup" | "pageup" => 0x21,
        "pgdn" | "pagedown" => 0x22,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0];
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_uppercase() as u16
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use chrono::Local;
    use std::io::Write;
    use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow,
        GetSystemMetrics, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, SendMessageTimeoutW,
        SetCursorPos, SetForegroundWindow, ShowWindow, SM_CXSCREEN, SM_CYSCREEN, SMTO_ABORTIFHUNG,
        SW_RESTORE, SW_SHOW, WM_GETOBJECT, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    #[link(name = "user32")]
    extern "system" {
        fn ScreenToClient(hwnd: HWND, lp_point: *mut POINT) -> BOOL;
        fn AllowSetForegroundWindow(dw_process_id: u32) -> BOOL;
        fn AttachThreadInput(id_attach: u32, id_attach_to: u32, f_attach: BOOL) -> BOOL;
        fn BringWindowToTop(hwnd: HWND) -> BOOL;
    }

    struct EnumCtx {
        fg: HWND,
        out: Vec<DesktopWindowInfo>,
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let title_len = GetWindowTextLengthW(hwnd);
        if title_len <= 0 {
            return 1;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return 1;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let minimized = IsIconic(hwnd) != 0;
        if !minimized && (width < 20 || height < 20) {
            return 1;
        }
        let mut tbuf = vec![0u16; (title_len + 1) as usize];
        let got = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
        let title = String::from_utf16_lossy(&tbuf[..got.max(0) as usize]);
        if title.trim().is_empty() {
            return 1;
        }

        let mut cbuf = [0u16; 128];
        let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        let class_name = String::from_utf16_lossy(&cbuf[..clen.max(0) as usize]);

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let process_name = get_process_name(pid);

        let ctx = &mut *(lparam as *mut EnumCtx);
        ctx.out.push(DesktopWindowInfo {
            hwnd: hwnd as isize,
            pid,
            process_name,
            title,
            class_name,
            x: rect.left,
            y: rect.top,
            width,
            height,
            minimized,
            foreground: hwnd == ctx.fg,
        });
        1
    }

    fn get_process_name(pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return String::new();
            }
            let mut buf = [0u16; 512];
            let mut sz = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut sz);
            CloseHandle(h);
            if ok == 0 || sz == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..sz as usize]);
            Path::new(&full)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string()
        }
    }

    pub fn list_windows() -> Vec<DesktopWindowInfo> {
        let mut ctx = EnumCtx {
            fg: unsafe { GetForegroundWindow() },
            out: Vec::new(),
        };
        unsafe {
            EnumWindows(Some(enum_windows_proc), &mut ctx as *mut EnumCtx as LPARAM);
        }
        ctx.out
    }

    pub fn focus_window(hwnd: isize) -> Result<()> {
        let h = hwnd as HWND;
        unsafe {
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            } else {
                ShowWindow(h, SW_SHOW);
            }
            AllowSetForegroundWindow(0xFFFF_FFFF);
            let fg = GetForegroundWindow();
            let cur_tid = GetCurrentThreadId();
            let mut fg_pid = 0u32;
            let fg_tid = if !fg.is_null() {
                GetWindowThreadProcessId(fg, &mut fg_pid)
            } else {
                0
            };
            let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            BringWindowToTop(h);
            SetForegroundWindow(h);
            if attached {
                AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        Ok(())
    }

    unsafe extern "system" fn wake_child_a11y(hwnd: HWND, _lp: LPARAM) -> BOOL {
        let mut cbuf = [0u16; 64];
        let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        let cls = String::from_utf16_lossy(&cbuf[..clen.max(0) as usize]);
        if cls.contains("Chrome_RenderWidgetHostHWND") || cls.contains("Chrome_WidgetWin") {
            let mut res: usize = 0;
            SendMessageTimeoutW(hwnd, WM_GETOBJECT, 0, -4isize as LPARAM, SMTO_ABORTIFHUNG, 120, &mut res);
        }
        1
    }

    pub fn wake_chromium_accessibility(hwnd: isize) {
        unsafe {
            let h = hwnd as HWND;
            let mut res: usize = 0;
            SendMessageTimeoutW(h, WM_GETOBJECT, 0, -4isize as LPARAM, SMTO_ABORTIFHUNG, 120, &mut res);
            EnumChildWindows(h, Some(wake_child_a11y), 0);
        }
    }

    fn run_ps_json(script: &str, stdin_json: &str) -> Result<serde_json::Value> {
        let mut child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("无法启动 Windows UIA/绘图辅助进程")?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(stdin_json.as_bytes());
            let _ = stdin.write_all(b"\n");
        }
        let out = child.wait_with_output().context("等待 PowerShell 执行结果失败")?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !out.status.success() && stdout.is_empty() {
            bail!(
                "PowerShell 脚本执行失败：{}",
                stderr.lines().take(3).collect::<Vec<_>>().join(" ")
            );
        }
        serde_json::from_str::<serde_json::Value>(&stdout)
            .with_context(|| format!("解析辅助输出 JSON 失败：{}", stdout.chars().take(240).collect::<String>()))
    }

    pub fn inspect_window_elements(
        hwnd: isize,
        query: Option<&str>,
        max_elements: usize,
    ) -> Result<WindowInspectResult> {
        let win_info = find_window(Some(hwnd), None, None)
            .ok_or_else(|| anyhow!("未找到目标窗口 hwnd={}", hwnd))?;
        wake_chromium_accessibility(hwnd);
        std::thread::sleep(std::time::Duration::from_millis(80));

        let req = serde_json::json!({
            "hwnd": hwnd,
            "query": query.unwrap_or(""),
            "max": max_elements.clamp(1, 200),
        });

        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$raw = [Console]::In.ReadToEnd()
$cfg = $raw | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$allowed = @('Button','Edit','Document','ListItem','TreeItem','MenuItem','TabItem','ComboBox','CheckBox','RadioButton','Hyperlink','SplitButton')
$q = ([string]$cfg.query).Trim().ToLower()
$items = @()
$idx = 0
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    $nm = [string]$el.Current.Name
    $aid = [string]$el.Current.AutomationId
    $keep = ($allowed -contains $ct) -or ($q.Length -gt 0 -and $ct -eq 'Text' -and $nm.ToLower().Contains($q))
    if (-not $keep) { continue }
    if ($q.Length -gt 0) {
        $matchName = $nm.ToLower().Contains($q)
        $matchAid = $aid.ToLower().Contains($q)
        if (-not ($matchName -or $matchAid)) { continue }
    } elseif ([string]::IsNullOrWhiteSpace($nm) -and [string]::IsNullOrWhiteSpace($aid) -and $ct -notin @('Edit','Document','ComboBox')) {
        continue
    }
    $r = $el.Current.BoundingRectangle
    if ([double]::IsInfinity($r.Width) -or [double]::IsNaN($r.Width) -or $r.Width -le 1 -or $r.Height -le 1) { continue }
    $pats = @()
    $valPrev = $null
    foreach ($p in $el.GetSupportedPatterns()) {
        $pn = $p.ProgrammaticName -replace 'Identifiers\.Pattern$', '' -replace 'Pattern$', ''
        $pats += $pn
        if ($pn -eq 'Value') {
            try {
                $vp = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
                $vv = [string]$vp.Current.Value
                if ($vv.Length -gt 80) { $vv = $vv.Substring(0, 80) }
                if ($vv.Length -gt 0) { $valPrev = $vv }
            } catch {}
        }
    }
    $items += [PSCustomObject]@{
        index = $idx
        name = if ($nm.Length -gt 120) { $nm.Substring(0, 120) } else { $nm }
        control_type = $ct
        automation_id = $aid
        class_name = [string]$el.Current.ClassName
        x = [int]$r.X
        y = [int]$r.Y
        width = [int]$r.Width
        height = [int]$r.Height
        center_x = [int]($r.X + $r.Width / 2)
        center_y = [int]($r.Y + $r.Height / 2)
        enabled = [bool]$el.Current.IsEnabled
        patterns = @($pats)
        value_preview = $valPrev
    }
    $idx++
    if ($idx -ge [int]$cfg.max) { break }
}
[PSCustomObject]@{
    total_descendants = [int]$all.Count
    elements = @($items)
} | ConvertTo-Json -Depth 5 -Compress
"#;

        let val = run_ps_json(ps, &req.to_string())?;
        let total_descendants = val
            .get("total_descendants")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let elements: Vec<UiElementInfo> = val
            .get("elements")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let sparse_hint = total_descendants < 15 || elements.is_empty();

        Ok(WindowInspectResult {
            window: win_info,
            elements,
            total_descendants,
            sparse_hint,
        })
    }

    pub fn capture_screenshot(
        cache_dir: &Path,
        hwnd: Option<isize>,
        annotate_elements: Option<&[UiElementInfo]>,
        draw_grid: bool,
    ) -> Result<ScreenshotResult> {
        let win_info = hwnd.and_then(|h| find_window(Some(h), None, None));
        let out_path = cache_dir.join(format!(
            "shot_{}_{:04}.png",
            Local::now().format("%Y%m%d_%H%M%S"),
            rand::random::<u16>() % 10000
        ));
        let elems_vec = annotate_elements
            .map(|s| s.to_vec())
            .unwrap_or_default();
        let elem_count = elems_vec.len();

        let req = serde_json::json!({
            "out_path": out_path.display().to_string(),
            "hwnd": win_info.as_ref().map(|w| w.hwnd).unwrap_or(0),
            "win_x": win_info.as_ref().map(|w| w.x).unwrap_or(0),
            "win_y": win_info.as_ref().map(|w| w.y).unwrap_or(0),
            "win_w": win_info.as_ref().map(|w| w.width).unwrap_or(0),
            "win_h": win_info.as_ref().map(|w| w.height).unwrap_or(0),
            "draw_grid": draw_grid,
            "elements": elems_vec,
        });

        let ps = r##"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class WinCap {
    [DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdcBlt, uint nFlags);
}
"@
$hwnd = [IntPtr][int64]$cfg.hwnd
if ($hwnd -ne [IntPtr]::Zero -and $cfg.win_w -gt 10 -and $cfg.win_h -gt 10) {
    $w = [int]$cfg.win_w
    $h = [int]$cfg.win_h
    $ox = [int]$cfg.win_x
    $oy = [int]$cfg.win_y
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    $ok = [WinCap]::PrintWindow($hwnd, $hdc, 2)
    $g.ReleaseHdc($hdc)
    if (-not $ok) {
        $g.CopyFromScreen($ox, $oy, 0, 0, (New-Object System.Drawing.Size($w, $h)))
    }
} else {
    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $w = $bounds.Width
    $h = $bounds.Height
    $ox = $bounds.Left
    $oy = $bounds.Top
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($ox, $oy, 0, 0, $bounds.Size)
}

if ($cfg.draw_grid) {
    $pen = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(70, 76, 142, 255)), 1
    $font = New-Object System.Drawing.Font 'Consolas', 9
    $brush = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(180, 76, 142, 255))
    $step = 200
    for ($gx = $step; $gx -lt $w; $gx += $step) {
        $g.DrawLine($pen, $gx, 0, $gx, $h)
        $g.DrawString([string]($gx + $ox), $font, $brush, $gx + 2, 2)
    }
    for ($gy = $step; $gy -lt $h; $gy += $step) {
        $g.DrawLine($pen, 0, $gy, $w, $gy)
        $g.DrawString([string]($gy + $oy), $font, $brush, 2, $gy + 2)
    }
    $pen.Dispose(); $font.Dispose(); $brush.Dispose()
}

$elems = @($cfg.elements)
if ($elems.Count -gt 0) {
    $ep = New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(220, 252, 65, 61)), 2
    $bg = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(220, 252, 65, 61))
    $fg = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::White)
    $ef = New-Object System.Drawing.Font 'Consolas', 9, ([System.Drawing.FontStyle]::Bold)
    foreach ($el in $elems) {
        $rx = [int]$el.x - $ox
        $ry = [int]$el.y - $oy
        $rw = [int]$el.width
        $rh = [int]$el.height
        if ($rx -lt 0 -or $ry -lt 0 -or $rx -gt $w -or $ry -gt $h) { continue }
        $g.DrawRectangle($ep, $rx, $ry, $rw, $rh)
        $lbl = "#" + [string]$el.index
        $g.FillRectangle($bg, $rx, [Math]::Max(0, $ry - 16), 28, 16)
        $g.DrawString($lbl, $ef, $fg, $rx + 2, [Math]::Max(0, $ry - 15))
    }
    $ep.Dispose(); $bg.Dispose(); $fg.Dispose(); $ef.Dispose()
}

$g.Dispose()
$bmp.Save([string]$cfg.out_path, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
[PSCustomObject]@{ width = [int]$w; height = [int]$h } | ConvertTo-Json -Compress
"##;

        let val = run_ps_json(ps, &req.to_string())?;
        let width = val.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let height = val.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

        Ok(ScreenshotResult {
            path: out_path.display().to_string(),
            width,
            height,
            window_title: win_info.map(|w| w.title),
            annotated: elem_count > 0 || draw_grid,
            element_count: elem_count,
        })
    }

    pub fn click_element_in_window(
        hwnd: isize,
        query: Option<&str>,
        automation_id: Option<&str>,
        control_type: Option<&str>,
        index: Option<usize>,
        fallback_snapback: bool,
    ) -> Result<CuActionResult> {
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({
            "hwnd": hwnd,
            "query": query.unwrap_or(""),
            "automation_id": automation_id.unwrap_or(""),
            "control_type": control_type.unwrap_or(""),
            "index": index.map(|i| i as i64).unwrap_or(-1),
        });

        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$q = ([string]$cfg.query).Trim().ToLower()
$aidQ = ([string]$cfg.automation_id).Trim().ToLower()
$ctQ = ([string]$cfg.control_type).Trim().ToLower()
$idxTarget = [int]$cfg.index
$allowed = @('Button','Edit','Document','ListItem','TreeItem','MenuItem','TabItem','ComboBox','CheckBox','RadioButton','Hyperlink','SplitButton')
$target = $null
$idx = 0
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    $nm = [string]$el.Current.Name
    $aid = [string]$el.Current.AutomationId
    if ($idxTarget -ge 0) {
        if ($allowed -contains $ct) {
            if ($idx -eq $idxTarget) { $target = $el; break }
            $idx++
        }
        continue
    }
    if ($aidQ.Length -gt 0 -and $aid.ToLower() -eq $aidQ) { $target = $el; break }
    if ($ctQ.Length -gt 0 -and $ct.ToLower() -ne $ctQ) { continue }
    if ($q.Length -gt 0 -and ($nm.ToLower().Contains($q) -or $aid.ToLower().Contains($q))) {
        $target = $el
        if ($allowed -contains $ct) { break }
    }
}
if ($null -eq $target) {
    [PSCustomObject]@{ found = $false; method = 'none'; detail = '未定位到匹配控件' } | ConvertTo-Json -Compress
    exit 0
}
$r = $target.Current.BoundingRectangle
$rect = @([int]$r.X, [int]$r.Y, [int]$r.Width, [int]$r.Height)
$cx = [int]($r.X + $r.Width / 2)
$cy = [int]($r.Y + $r.Height / 2)
$invoked = $false
$method = ''
try {
    $p = $target.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
    $p.Invoke(); $invoked = $true; $method = 'uia_invoke'
} catch {}
if (-not $invoked) {
    try {
        $p = $target.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
        $p.Select(); $invoked = $true; $method = 'uia_select'
    } catch {}
}
if (-not $invoked) {
    try {
        $p = $target.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
        $p.Toggle(); $invoked = $true; $method = 'uia_toggle'
    } catch {}
}
if (-not $invoked) {
    try {
        $p = $target.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
        $p.Expand(); $invoked = $true; $method = 'uia_expand'
    } catch {}
}
[PSCustomObject]@{
    found = $true
    invoked = $invoked
    method = $method
    name = [string]$target.Current.Name
    cx = $cx
    cy = $cy
    rect = $rect
} | ConvertTo-Json -Compress
"#;

        let val = run_ps_json(ps, &req.to_string())?;
        if val.get("found").and_then(|v| v.as_bool()) != Some(true) {
            bail!("未在目标窗口中定位到匹配元素");
        }
        let rect: Option<[i32; 4]> = val
            .get("rect")
            .and_then(|r| serde_json::from_value(r.clone()).ok());
        let name = val.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if val.get("invoked").and_then(|v| v.as_bool()) == Some(true) {
            let method = val
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("uia_invoke")
                .to_string();
            return Ok(CuActionResult {
                ok: true,
                method,
                detail: format!("已零光标直控元素「{}」", name),
                target_rect: rect,
            });
        }

        let cx = val.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let cy = val.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let mode = if fallback_snapback { "snapback" } else { "background" };
        let mut click_res = virtual_click_coords(Some(hwnd), cx, cy, "left", 1, mode)?;
        click_res.target_rect = rect;
        click_res.detail = format!("已点击元素「{}」（{}）", name, click_res.method);
        Ok(click_res)
    }

    pub fn set_element_value_in_window(
        hwnd: isize,
        query: Option<&str>,
        automation_id: Option<&str>,
        text: &str,
        press_enter: bool,
    ) -> Result<CuActionResult> {
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({
            "hwnd": hwnd,
            "query": query.unwrap_or(""),
            "automation_id": automation_id.unwrap_or(""),
            "text": text,
        });

        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$q = ([string]$cfg.query).Trim().ToLower()
$aidQ = ([string]$cfg.automation_id).Trim().ToLower()
$target = $null
$fallback = $null
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('ComboBox','Edit','Document')) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    $aid = ([string]$el.Current.AutomationId).ToLower()
    if ($aidQ.Length -gt 0 -and $aid -eq $aidQ) { $target = $el; break }
    if ($q.Length -gt 0 -and ($nm.Contains($q) -or $aid.Contains($q))) {
        if ($ct -in @('ComboBox','Edit')) { $target = $el; break }
        if ($null -eq $fallback) { $fallback = $el }
        continue
    }
    if ($q.Length -eq 0 -and $aidQ.Length -eq 0) {
        if ($ct -in @('ComboBox','Edit') -and $null -eq $target) { $target = $el }
        elseif ($ct -eq 'Document' -and $null -eq $fallback) { $fallback = $el }
    }
}
if ($null -eq $target) { $target = $fallback }
if ($null -eq $target) {
    [PSCustomObject]@{ found = $false; set_ok = $false } | ConvertTo-Json -Compress
    exit 0
}
$r = $target.Current.BoundingRectangle
$cx = if ([double]::IsInfinity($r.Width) -or [double]::IsNaN($r.Width) -or $r.Width -le 0) { 0 } else { [int]($r.X + $r.Width / 2) }
$cy = if ([double]::IsInfinity($r.Height) -or [double]::IsNaN($r.Height) -or $r.Height -le 0) { 0 } else { [int]($r.Y + $r.Height / 2) }
$setOk = $false
try {
    $vp = $target.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
    $vp.SetValue([string]$cfg.text)
    $setOk = $true
} catch {}
if (-not $setOk) {
    try { $target.SetFocus() } catch {}
}
[PSCustomObject]@{ found = $true; set_ok = $setOk; cx = $cx; cy = $cy } | ConvertTo-Json -Compress
"#;

        let val = run_ps_json(ps, &req.to_string())?;
        if val.get("found").and_then(|v| v.as_bool()) != Some(true) {
            bail!("未在目标窗口中找到可输入的文本框");
        }
        let is_chrome = find_window(Some(hwnd), None, None)
            .map(|w| w.class_name.starts_with("Chrome_WidgetWin"))
            .unwrap_or(false);
        let cx = val.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let cy = val.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        if val.get("set_ok").and_then(|v| v.as_bool()) == Some(true) && !is_chrome {
            if press_enter {
                let _ = send_hotkey(Some(hwnd), &["enter".to_string()]);
            }
            return Ok(CuActionResult {
                ok: true,
                method: "uia_value_set".into(),
                detail: "已直接向输入框写入文本".into(),
                target_rect: None,
            });
        }
        if cx > 0 && cy > 0 {
            let _ = virtual_click_coords(Some(hwnd), cx, cy, "left", 1, "snapback");
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        type_text_into_window(Some(hwnd), text, press_enter)
    }

    pub fn find_antigravity_composer_rect(hwnd: isize) -> Option<(i32, i32, [i32; 4])> {
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({ "hwnd": hwnd });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$prio1 = $null
$prio2 = $null
$prio2Y = -1
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('ComboBox','Edit')) { continue }
    $r = $el.Current.BoundingRectangle
    if ([double]::IsInfinity($r.Width) -or [double]::IsNaN($r.Width)) { continue }
    if ($r.Width -le 180 -or $r.Height -le 12 -or $r.X -le 250) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains('消息输入框') -or $nm.Contains('message') -or $nm.Contains('prompt') -or $nm.Contains('ask') -or $nm.Contains('输入')) {
        $prio1 = $el
        break
    }
    if ($r.Width -gt 200 -and $r.Y -gt $prio2Y) {
        $prio2 = $el
        $prio2Y = $r.Y
    }
}
$best = if ($null -ne $prio1) { $prio1 } else { $prio2 }
if ($null -eq $best) {
    [PSCustomObject]@{ found = $false } | ConvertTo-Json -Compress
    exit 0
}
$br = $best.Current.BoundingRectangle
[PSCustomObject]@{
    found = $true
    cx = [int]($br.X + $br.Width / 2)
    cy = [int]($br.Y + $br.Height / 2)
    rect = @([int]$br.X, [int]$br.Y, [int]$br.Width, [int]$br.Height)
    name = [string]$best.Current.Name
    control_type = ($best.Current.ControlType.ProgrammaticName -replace '^ControlType\.', '')
} | ConvertTo-Json -Compress
"#;
        let val = run_ps_json(ps, &req.to_string()).ok()?;
        if val.get("found").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let cx = val.get("cx").and_then(|v| v.as_i64())? as i32;
        let cy = val.get("cy").and_then(|v| v.as_i64())? as i32;
        let rect: [i32; 4] = val
            .get("rect")
            .and_then(|r| serde_json::from_value(r.clone()).ok())?;
        Some((cx, cy, rect))
    }

    /// Locate Antigravity 2.0's real composer (`ComboBox` named `消息输入框` or bottom-most wide `Edit`/`ComboBox`),
    /// call UIA `SetFocus`, AND perform a fast atomic Preserve-Cursor click so Chromium/Lexical gets real keyboard focus.
    pub fn focus_antigravity_composer(hwnd: isize) -> Result<Option<(i32, i32, [i32; 4])>> {
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({ "hwnd": hwnd });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$prio1 = $null
$prio2 = $null
$prio2Y = -1
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('ComboBox','Edit')) { continue }
    $r = $el.Current.BoundingRectangle
    if ([double]::IsInfinity($r.Width) -or [double]::IsNaN($r.Width)) { continue }
    if ($r.Width -le 180 -or $r.Height -le 12 -or $r.X -le 250) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains('消息输入框') -or $nm.Contains('message') -or $nm.Contains('prompt') -or $nm.Contains('ask') -or $nm.Contains('输入')) {
        $prio1 = $el
        break
    }
    if ($r.Width -gt 200 -and $r.Y -gt $prio2Y) {
        $prio2 = $el
        $prio2Y = $r.Y
    }
}
$best = if ($null -ne $prio1) { $prio1 } else { $prio2 }
if ($null -eq $best) {
    [PSCustomObject]@{ found = $false } | ConvertTo-Json -Compress
    exit 0
}
try { $best.SetFocus() } catch {}
$br = $best.Current.BoundingRectangle
[PSCustomObject]@{
    found = $true
    cx = [int]($br.X + $br.Width / 2)
    cy = [int]($br.Y + $br.Height / 2)
    rect = @([int]$br.X, [int]$br.Y, [int]$br.Width, [int]$br.Height)
    name = [string]$best.Current.Name
    control_type = ($best.Current.ControlType.ProgrammaticName -replace '^ControlType\.', '')
} | ConvertTo-Json -Compress
"#;
        let val = run_ps_json(ps, &req.to_string())?;
        if val.get("found").and_then(|v| v.as_bool()) != Some(true) {
            return Ok(None);
        }
        let cx = val.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let cy = val.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
        let rect: [i32; 4] = val
            .get("rect")
            .and_then(|r| serde_json::from_value(r.clone()).ok())
            .unwrap_or([cx, cy, 0, 0]);
        if cx > 0 && cy > 0 {
            let _ = virtual_click_coords(Some(hwnd), cx, cy, "left", 1, "snapback");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(Some((cx, cy, rect)))
    }

    pub fn open_antigravity_project_chat(
        hwnd: isize,
        project_id: Option<&str>,
        project_name: &str,
        open_new_chat: bool,
    ) -> Result<CuActionResult> {
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({
            "hwnd": hwnd,
            "project_id": project_id.unwrap_or(""),
            "project_name": project_name,
            "open_new_chat": open_new_chat,
        });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$pidQ = ([string]$cfg.project_id).Trim().ToLower()
$pName = ([string]$cfg.project_name).Trim().ToLower()

# Priority 1: Hyperlink with ValuePattern href containing ?project=<project_id>
if ($pidQ.Length -gt 0) {
    foreach ($el in $all) {
        $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
        if ($ct -ne 'Hyperlink') { continue }
        $href = ''
        try {
            $vp = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
            $href = ([string]$vp.Current.Value).ToLower()
        } catch {}
        if ($href.Contains("project=$pidQ")) {
            try {
                $ip = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                $ip.Invoke()
                [PSCustomObject]@{ ok = $true; method = 'uia_project_href'; detail = '已直达项目新建对话' } | ConvertTo-Json -Compress
                exit 0
            } catch {}
        }
    }
}

# Priority 2: Sidebar Button matching project_name -> Hyperlink on same row matching new chat
$rowY = -1
if ($pName.Length -gt 0) {
    foreach ($el in $all) {
        $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
        if ($ct -ne 'Button') { continue }
        $r = $el.Current.BoundingRectangle
        if ($r.X -ge 550) { continue }
        $nm = ([string]$el.Current.Name).ToLower()
        if ($nm.Contains($pName)) {
            $rowY = [int]$r.Y
            break
        }
    }
}
if ($rowY -ge 0) {
    foreach ($el in $all) {
        $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
        if ($ct -ne 'Hyperlink') { continue }
        $r = $el.Current.BoundingRectangle
        if ($r.X -ge 550) { continue }
        if ([Math]::Abs([int]$r.Y - $rowY) -lt 36) {
            $nm = ([string]$el.Current.Name).ToLower()
            if ($nm.Contains('新建对话') -or $nm.Contains('new conversation') -or $nm.Contains('new chat')) {
                try {
                    $ip = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                    $ip.Invoke()
                    [PSCustomObject]@{ ok = $true; method = 'uia_project_row_new_chat'; detail = '已在项目行打开新建对话' } | ConvertTo-Json -Compress
                    exit 0
                } catch {}
            }
        }
    }
}

# Priority 3: Top-left New Chat hyperlink
if ($cfg.open_new_chat) {
    foreach ($el in $all) {
        $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
        if ($ct -ne 'Hyperlink') { continue }
        $r = $el.Current.BoundingRectangle
        if ($r.X -lt 520 -and $r.Y -lt 220) {
            $nm = ([string]$el.Current.Name).ToLower()
            if ($nm.Contains('新建对话') -or $nm.Contains('new conversation') -or $nm.Contains('new chat')) {
                try {
                    $ip = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                    $ip.Invoke()
                    [PSCustomObject]@{ ok = $true; method = 'uia_new_chat'; detail = '已打开新建对话' } | ConvertTo-Json -Compress
                    exit 0
                } catch {}
            }
        }
    }
}

[PSCustomObject]@{ ok = $false; method = 'none'; detail = '未找到匹配的项目新建对话入口' } | ConvertTo-Json -Compress
"#;
        let val = run_ps_json(ps, &req.to_string())?;
        Ok(CuActionResult {
            ok: val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
            method: val
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("none")
                .to_string(),
            detail: val
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            target_rect: None,
        })
    }

    pub fn is_antigravity_already_in_project(hwnd: isize, project_name: &str) -> bool {
        if project_name.trim().is_empty() {
            return false;
        }
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({
            "hwnd": hwnd,
            "project_name": project_name,
        });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$pn = ([string]$cfg.project_name).Trim().ToLower()
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('Hyperlink','Button','ListItem')) { continue }
    $r = $el.Current.BoundingRectangle
    if ($r.Y -ge 110 -or $r.X -le 460) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains($pn)) {
        [PSCustomObject]@{ matched = $true } | ConvertTo-Json -Compress
        exit 0
    }
}
[PSCustomObject]@{ matched = $false } | ConvertTo-Json -Compress
"#;
        run_ps_json(ps, &req.to_string())
            .ok()
            .and_then(|v| v.get("matched").and_then(|b| b.as_bool()))
            .unwrap_or(false)
    }

    /// On Antigravity's New Conversation view, open the workspace/project dropdown and pick `project_name`.
    pub fn select_workspace_in_new_convo(hwnd: isize, project_name: &str) -> Result<CuActionResult> {
        if project_name.trim().is_empty() {
            return Ok(CuActionResult {
                ok: false,
                method: "empty_project_name".into(),
                detail: "项目名称为空".into(),
                target_rect: None,
            });
        }
        wake_chromium_accessibility(hwnd);
        let req = serde_json::json!({
            "hwnd": hwnd,
            "project_name": project_name,
        });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$pn = ([string]$cfg.project_name).Trim().ToLower()

# 1. Already active in header/composer area?
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('Hyperlink','Button','ListItem','ComboBox')) { continue }
    $r = $el.Current.BoundingRectangle
    if ($r.X -le 480) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains($pn)) {
        [PSCustomObject]@{ ok = $true; method = 'uia_already_in_project'; detail = '当前新对话已选中目标工作区' } | ConvertTo-Json -Compress
        exit 0
    }
}

# 2. Locate workspace/project picker button or combobox
$picker = $null
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('Button','ComboBox')) { continue }
    $r = $el.Current.BoundingRectangle
    if ($r.X -le 480 -or $r.Width -le 20 -or $r.Height -le 12) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains('项目选项') -or $nm.Contains('创建新项目') -or $nm.Contains('上下文') -or $nm.Contains('模型') -or $nm.Contains('权限') -or $nm.Contains('消息输入框')) { continue }
    if ($nm.Contains('选择项目') -or $nm.Contains('select project') -or $nm.Contains('魔法工作区') -or $nm.Contains('magic workspace') -or $nm.Contains('项目外') -or $nm.Contains('outside of project') -or $nm.Contains('工作环境') -or $nm.Contains('工作区') -or $nm.Contains('workspace') -or $nm.Contains('项目：')) {
        $picker = $el
        break
    }
}
if ($null -eq $picker) {
    [PSCustomObject]@{ ok = $false; method = 'picker_not_found'; detail = '未找到新对话工作区选择按钮' } | ConvertTo-Json -Compress
    exit 0
}

$opened = $false
try {
    $ep = $picker.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
    $ep.Expand(); $opened = $true
} catch {}
if (-not $opened) {
    try {
        $ip = $picker.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        $ip.Invoke(); $opened = $true
    } catch {}
}
if (-not $opened) {
    [PSCustomObject]@{ ok = $false; method = 'picker_open_failed'; detail = '无法展开工作区下拉框' } | ConvertTo-Json -Compress
    exit 0
}

Start-Sleep -Milliseconds 300
$all2 = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
foreach ($el in $all2) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -notin @('MenuItem','ListItem','Button')) { continue }
    $r = $el.Current.BoundingRectangle
    if ($r.X -le 400 -or $r.Width -le 20 -or $r.Height -le 12) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if (-not $nm.Contains($pn)) { continue }
    try {
        $ip = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
        $ip.Invoke()
        [PSCustomObject]@{ ok = $true; method = 'uia_dropdown_invoke'; detail = '已在新对话下拉框中选中工作区' } | ConvertTo-Json -Compress
        exit 0
    } catch {}
    try {
        $sp = $el.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern)
        $sp.Select()
        [PSCustomObject]@{ ok = $true; method = 'uia_dropdown_select'; detail = '已在新对话下拉框中选中工作区' } | ConvertTo-Json -Compress
        exit 0
    } catch {}
    [PSCustomObject]@{
        ok = $false
        method = 'need_snapback_click'
        cx = [int]($r.X + $r.Width / 2)
        cy = [int]($r.Y + $r.Height / 2)
        detail = '需要坐标点击选中工作区'
    } | ConvertTo-Json -Compress
    exit 0
}

[PSCustomObject]@{ ok = $false; method = 'dropdown_missing_project'; detail = '下拉列表中暂未出现目标工作区' } | ConvertTo-Json -Compress
"#;
        let val = run_ps_json(ps, &req.to_string())?;
        let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("none");
        if method == "need_snapback_click" {
            let cx = val.get("cx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let cy = val.get("cy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            if cx > 0 && cy > 0 {
                let click_res = virtual_click_coords(Some(hwnd), cx, cy, "left", 1, "snapback")?;
                return Ok(CuActionResult {
                    ok: click_res.ok,
                    method: "uia_dropdown_snapback".into(),
                    detail: format!("已在新对话下拉框中选中「{}」", project_name),
                    target_rect: None,
                });
            }
        }
        if method == "dropdown_missing_project" {
            let _ = send_hotkey(Some(hwnd), &["esc".to_string()]);
        }
        Ok(CuActionResult {
            ok: val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
            method: method.to_string(),
            detail: val
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            target_rect: None,
        })
    }

    pub fn click_antigravity_send_or_enter(hwnd: isize, composer_y: i32) -> Result<CuActionResult> {
        let req = serde_json::json!({ "hwnd": hwnd, "composer_y": composer_y });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr][int64]$cfg.hwnd)
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$minY = [int]$cfg.composer_y - 60
foreach ($el in $all) {
    $ct = $el.Current.ControlType.ProgrammaticName -replace '^ControlType\.', ''
    if ($ct -ne 'Button') { continue }
    if (-not $el.Current.IsEnabled) { continue }
    $r = $el.Current.BoundingRectangle
    if ($r.X -le 400 -or $r.Y -lt $minY) { continue }
    $nm = ([string]$el.Current.Name).ToLower()
    if ($nm.Contains('语音') -or $nm.Contains('voice') -or $nm.Contains('取消') -or $nm.Contains('cancel') -or $nm.Contains('停止') -or $nm.Contains('stop')) { continue }
    if ($nm.Contains('发送') -or $nm.Contains('send') -or $nm.Contains('提交') -or $nm.Contains('submit')) {
        try {
            $ip = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
            $ip.Invoke()
            [PSCustomObject]@{ ok = $true; method = 'uia_send_invoke'; detail = '已点击发送按钮' } | ConvertTo-Json -Compress
            exit 0
        } catch {}
    }
}
[PSCustomObject]@{ ok = $false; method = 'none' } | ConvertTo-Json -Compress
"#;
        if let Ok(val) = run_ps_json(ps, &req.to_string()) {
            if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                return Ok(CuActionResult {
                    ok: true,
                    method: "uia_send_invoke".into(),
                    detail: "已点击 Antigravity 发送按钮".into(),
                    target_rect: None,
                });
            }
        }
        send_hotkey(Some(hwnd), &["enter".to_string()])
    }

    fn make_lparam(x: i32, y: i32) -> LPARAM {
        (((y as u16) as u32) << 16 | ((x as u16) as u32)) as isize
    }

    pub fn virtual_click_coords(
        hwnd: Option<isize>,
        x: i32,
        y: i32,
        button: &str,
        clicks: u32,
        mode: &str,
    ) -> Result<CuActionResult> {
        let is_right = button.eq_ignore_ascii_case("right");

        if mode.eq_ignore_ascii_case("background") {
            if let Some(h) = hwnd.filter(|&v| v != 0) {
                unsafe {
                    let wh = h as HWND;
                    let mut pt = POINT { x, y };
                    ScreenToClient(wh, &mut pt);
                    let lp = make_lparam(pt.x, pt.y);
                    PostMessageW(wh, WM_MOUSEMOVE, 0, lp);
                    for i in 0..clicks {
                        if is_right {
                            PostMessageW(wh, WM_RBUTTONDOWN, 2, lp);
                            PostMessageW(wh, WM_RBUTTONUP, 0, lp);
                        } else if i == 1 {
                            PostMessageW(wh, WM_LBUTTONDBLCLK, 1, lp);
                            PostMessageW(wh, WM_LBUTTONUP, 0, lp);
                        } else {
                            PostMessageW(wh, WM_LBUTTONDOWN, 1, lp);
                            PostMessageW(wh, WM_LBUTTONUP, 0, lp);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(35));
                    }
                }
                return Ok(CuActionResult {
                    ok: true,
                    method: "post_message_bg".into(),
                    detail: format!("已在后台向窗口坐标 ({}, {}) 发送{}次虚拟点击", x, y, clicks),
                    target_rect: None,
                });
            }
        }

        // Atomic Preserve-Cursor Snapback fallback
        unsafe {
            let mut orig = POINT { x: 0, y: 0 };
            let got_orig = GetCursorPos(&mut orig) != 0;
            if let Some(h) = hwnd.filter(|&v| v != 0) {
                let _ = focus_window(h);
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            let sw = GetSystemMetrics(SM_CXSCREEN).max(1) as f64;
            let sh = GetSystemMetrics(SM_CYSCREEN).max(1) as f64;
            let abs_x = ((x as f64) * 65535.0 / (sw - 1.0).max(1.0)).round() as i32;
            let abs_y = ((y as f64) * 65535.0 / (sh - 1.0).max(1.0)).round() as i32;
            let (down_flag, up_flag) = if is_right {
                (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
            } else {
                (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
            };

            let move_in = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: abs_x,
                        dy: abs_y,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(1, &move_in, std::mem::size_of::<INPUT>() as i32);

            for _ in 0..clicks {
                let pair = [
                    INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: abs_x,
                                dy: abs_y,
                                mouseData: 0,
                                dwFlags: down_flag | MOUSEEVENTF_ABSOLUTE,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                    INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: abs_x,
                                dy: abs_y,
                                mouseData: 0,
                                dwFlags: up_flag | MOUSEEVENTF_ABSOLUTE,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    },
                ];
                SendInput(2, pair.as_ptr(), std::mem::size_of::<INPUT>() as i32);
                std::thread::sleep(std::time::Duration::from_millis(30));
            }

            if got_orig {
                SetCursorPos(orig.x, orig.y);
            }
        }
        Ok(CuActionResult {
            ok: true,
            method: "send_input_snapback".into(),
            detail: format!("已点击坐标 ({}, {}) 并瞬时还原鼠标位置", x, y),
            target_rect: None,
        })
    }

    pub fn send_hotkey(hwnd: Option<isize>, keys: &[String]) -> Result<CuActionResult> {
        let mut vks: Vec<u16> = Vec::new();
        for k in keys {
            if let Some(vk) = map_key_name_to_vk(k) {
                vks.push(vk);
            } else {
                bail!("不支持的按键名：{}", k);
            }
        }
        if vks.is_empty() {
            bail!("未提供有效按键");
        }
        if let Some(h) = hwnd.filter(|&v| v != 0) {
            let _ = focus_window(h);
            std::thread::sleep(std::time::Duration::from_millis(60));
        }

        let mut inputs: Vec<INPUT> = Vec::with_capacity(vks.len() * 2);
        for &vk in &vks {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        for &vk in vks.iter().rev() {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
        Ok(CuActionResult {
            ok: true,
            method: "send_input_hotkey".into(),
            detail: format!("已发送快捷键：{}", keys.join("+")),
            target_rect: None,
        })
    }

    pub fn type_text_into_window(
        hwnd: Option<isize>,
        text: &str,
        press_enter: bool,
    ) -> Result<CuActionResult> {
        if let Some(h) = hwnd.filter(|&v| v != 0) {
            let _ = focus_window(h);
            std::thread::sleep(std::time::Duration::from_millis(70));
        }
        crate::win_sys::copy_text_to_clipboard(text)?;
        std::thread::sleep(std::time::Duration::from_millis(50));
        send_hotkey(None, &["ctrl".to_string(), "v".to_string()])?;
        if press_enter {
            std::thread::sleep(std::time::Duration::from_millis(60));
            send_hotkey(None, &["enter".to_string()])?;
        }
        Ok(CuActionResult {
            ok: true,
            method: "clipboard_paste".into(),
            detail: format!("已注入文本（{} 字）", text.chars().count()),
            target_rect: None,
        })
    }

    pub fn set_clipboard_files_hdrop(paths: &[PathBuf]) -> Result<()> {
        let req = serde_json::json!({
            "paths": paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>()
        });
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$cfg = ([Console]::In.ReadToEnd()) | ConvertFrom-Json
Add-Type -AssemblyName System.Windows.Forms
$col = New-Object System.Collections.Specialized.StringCollection
foreach ($p in $cfg.paths) { [void]$col.Add([string]$p) }
[System.Windows.Forms.Clipboard]::SetFileDropList($col)
[PSCustomObject]@{ ok = $true; count = $col.Count } | ConvertTo-Json -Compress
"#;
        let val = run_ps_json(ps, &req.to_string())?;
        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            bail!("写入文件剪贴板失败");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_name_mapping_covers_common_shortcuts() {
        assert_eq!(map_key_name_to_vk("ctrl"), Some(0x11));
        assert_eq!(map_key_name_to_vk("v"), Some(b'V' as u16));
        assert_eq!(map_key_name_to_vk("enter"), Some(0x0D));
        assert_eq!(map_key_name_to_vk("esc"), Some(0x1B));
        assert_eq!(map_key_name_to_vk("f5"), Some(0x74));
        assert_eq!(map_key_name_to_vk("unknown_key"), None);
    }

    #[test]
    fn prune_screenshot_cache_keeps_newest() {
        let tmp = std::env::temp_dir().join(format!("e2agy_cu_prune_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&tmp).unwrap();
        for i in 0..5 {
            std::fs::write(tmp.join(format!("shot_{}.png", i)), b"png").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        prune_screenshot_cache(&tmp, 2);
        let left: Vec<_> = std::fs::read_dir(&tmp).unwrap().flatten().collect();
        assert_eq!(left.len(), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_desktop_windows_does_not_panic() {
        let _ = list_desktop_windows();
    }

    #[test]
    fn real_antigravity_matcher_rejects_self_and_tools_and_accepts_minimized() {
        let mk = |pid, proc_name: &str, title: &str, cls: &str, w, h, min| DesktopWindowInfo {
            hwnd: 1234,
            pid,
            process_name: proc_name.into(),
            title: title.into(),
            class_name: cls.into(),
            x: 0,
            y: 0,
            width: w,
            height: h,
            minimized: min,
            foreground: false,
        };
        let self_pid = 9999;
        // Easy2AGY itself (same PID or wrong process name, even with "Antigravity" in title) -> REJECT
        assert!(!is_real_antigravity_desktop_window(&mk(self_pid, "Easy2AGY.exe", "Antigravity AI 助手", "Window Class", 900, 650, false), self_pid));
        assert!(!is_real_antigravity_desktop_window(&mk(1001, "Easy2AGY.exe", "Antigravity AI 助手", "Window Class", 900, 650, false), self_pid));
        // Third-party Antigravity Tools -> REJECT
        assert!(!is_real_antigravity_desktop_window(&mk(2000, "antigravity-tools.exe", "Antigravity Tools", "Tauri Window", 1000, 700, false), self_pid));
        assert!(!is_real_antigravity_desktop_window(&mk(2000, "antigravity-tools.exe", "com.lbjlaq.antigravity-tools-siw", "com.lbjlaq.antigravity-tools-sic", 500, 400, false), self_pid));
        // Hidden/helper Chromium & tray windows inside real Antigravity.exe -> REJECT
        assert!(!is_real_antigravity_desktop_window(&mk(3000, "Antigravity.exe", "Antigravity", "Chrome_WidgetWin_0", 1200, 800, false), self_pid));
        assert!(!is_real_antigravity_desktop_window(&mk(3000, "Antigravity.exe", "", "Electron_NotifyIconHostWindow", 100, 100, false), self_pid));
        assert!(!is_real_antigravity_desktop_window(&mk(3000, "Antigravity.exe", "DDE Server Window", "OleDdeWndClass", 500, 400, false), self_pid));
        // Real Antigravity.exe main window (normal AND minimized with tiny GetWindowRect!) -> ACCEPT
        assert!(is_real_antigravity_desktop_window(&mk(3000, "Antigravity.exe", "Antigravity", "Chrome_WidgetWin_1", 1280, 800, false), self_pid));
        assert!(is_real_antigravity_desktop_window(&mk(3000, "Antigravity.exe", "Antigravity", "Chrome_WidgetWin_1", 160, 28, true), self_pid));
    }
}
