use anyhow::{bail, Result};
use chrono::{DateTime, Local};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Serialize)]
pub struct OrganizeFileItem {
    pub name: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub src_path: String,
    pub dest_path: String,
    pub category: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrganizeCategoryGroup {
    pub category: String,
    pub dest_dir: String,
    pub count: usize,
    pub files: Vec<OrganizeFileItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrganizePreview {
    pub source_kind: String,
    pub source_label: String,
    pub scanned_dir: String,
    pub target_dir: String,
    pub target_folder_name: String,
    pub total_to_move: usize,
    pub skipped_shortcuts: usize,
    pub groups: Vec<OrganizeCategoryGroup>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrganizeResult {
    pub scanned_dir: String,
    pub target_dir: String,
    pub moved_count: usize,
    pub failed_count: usize,
    pub skipped_shortcuts: usize,
    pub groups: Vec<OrganizeCategoryGroup>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PickedFileInfo {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub ext: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StagedFilesResult {
    pub workspace_dir: String,
    pub staged_dir: String,
    pub files: Vec<String>,
    pub prompt_file: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogLocation {
    pub id: String,
    /// "workspace" | "outputs" | "project" | "conversation" | "organized"
    pub kind: String,
    pub kind_label: String,
    pub name: String,
    pub path: String,
    pub exists: bool,
    pub file_count: usize,
    pub modified_ts: i64,
    pub modified_label: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectoryEntryInfo {
    pub name: String,
    pub display_name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub size_label: String,
    pub modified_ts: i64,
    pub modified_label: String,
    /// "folder" | "doc" | "sheet" | "image" | "media" | "archive" | "code" | "file"
    pub file_kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectoryListing {
    pub path: String,
    pub parent_path: Option<String>,
    pub exists: bool,
    pub total_folders: usize,
    pub total_files: usize,
    pub items: Vec<DirectoryEntryInfo>,
}

pub fn format_size_human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else {
        format!("{} B", bytes)
    }
}

fn format_timestamp_label(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn system_time_to_unix(st: std::time::SystemTime) -> i64 {
    st.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn classify_extension(ext: &str) -> &'static str {
    match ext {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "svg" | "ico" => "图片",
        "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "pages" | "epub" => "文档",
        "xls" | "xlsx" | "csv" | "ppt" | "pptx" | "numbers" | "key" => "表格与演示",
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "mp3" | "wav" | "m4a" | "flac" => "音视频",
        "zip" | "rar" | "7z" | "tar" | "gz" => "压缩包",
        _ => "其他文件",
    }
}

fn classify_file_kind(ext: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    match ext {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "svg" | "ico" => "image",
        "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "pages" | "epub" => "doc",
        "xls" | "xlsx" | "csv" | "ppt" | "pptx" | "numbers" | "key" => "sheet",
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "mp3" | "wav" | "m4a" | "flac" => "media",
        "zip" | "rar" | "7z" | "tar" | "gz" => "archive",
        "html" | "htm" | "json" | "yaml" | "yml" | "rs" | "py" | "js" | "ts" | "css" | "ps1" | "sh" => "code",
        _ => "file",
    }
}

fn is_protected_shortcut_or_app(ext: &str) -> bool {
    matches!(
        ext,
        "lnk" | "url" | "exe" | "msi" | "bat" | "cmd" | "command" | "app" | "ini"
    )
}

fn resolve_organize_source(source_kind: &str) -> Result<(PathBuf, &'static str, &'static str)> {
    match source_kind {
        "downloads" => Ok((
            dirs::download_dir().ok_or_else(|| anyhow::anyhow!("找不到系统下载文件夹"))?,
            "downloads",
            "下载",
        )),
        _ => Ok((
            dirs::desktop_dir().ok_or_else(|| anyhow::anyhow!("找不到系统桌面文件夹"))?,
            "desktop",
            "桌面",
        )),
    }
}

/// Preview which loose files in Desktop or Downloads will be organized WITHOUT moving anything!
pub fn preview_organize_folder(source_kind: &str) -> Result<OrganizePreview> {
    let (source_dir, norm_kind, label) = resolve_organize_source(source_kind)?;
    preview_organize_dir(&source_dir, norm_kind, label)
}

pub fn preview_organize_dir(
    source_dir: &Path,
    source_kind: &str,
    label: &str,
) -> Result<OrganizePreview> {
    let month_tag = Local::now().format("%Y%m").to_string();
    let target_folder_name = format!("已整理_{}", month_tag);
    let target_root = source_dir.join(&target_folder_name);

    let mut grouped: BTreeMap<String, Vec<OrganizeFileItem>> = BTreeMap::new();
    let mut skipped_shortcuts = 0usize;
    let mut total_to_move = 0usize;

    let entries = std::fs::read_dir(source_dir)?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') || fname.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        if is_protected_shortcut_or_app(&ext) {
            skipped_shortcuts += 1;
            continue;
        }

        let category = classify_extension(&ext).to_string();
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let dest_path = target_root.join(&category).join(fname);

        grouped
            .entry(category.clone())
            .or_default()
            .push(OrganizeFileItem {
                name: fname.to_string(),
                size_bytes,
                size_label: format_size_human(size_bytes),
                src_path: path.display().to_string(),
                dest_path: dest_path.display().to_string(),
                category,
            });
        total_to_move += 1;
    }

    let order = ["文档", "表格与演示", "图片", "音视频", "压缩包", "其他文件"];
    let mut groups: Vec<OrganizeCategoryGroup> = Vec::new();
    for cat in order {
        if let Some(mut files) = grouped.remove(cat) {
            files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            groups.push(OrganizeCategoryGroup {
                category: cat.to_string(),
                dest_dir: target_root.join(cat).display().to_string(),
                count: files.len(),
                files,
            });
        }
    }
    for (cat, mut files) in grouped {
        files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        groups.push(OrganizeCategoryGroup {
            category: cat.clone(),
            dest_dir: target_root.join(&cat).display().to_string(),
            count: files.len(),
            files,
        });
    }

    let summary = if total_to_move == 0 {
        format!(
            "{}已经很整洁啦，没有需要归类的散落文件（已保护 {} 个快捷方式/程序）。",
            label, skipped_shortcuts
        )
    } else {
        format!(
            "发现 {} 个散落{}文件（分 {} 类），将安全归类到「{}」，自动保留 {} 个快捷方式/程序。",
            total_to_move,
            label,
            groups.len(),
            target_folder_name,
            skipped_shortcuts
        )
    };

    Ok(OrganizePreview {
        source_kind: source_kind.to_string(),
        source_label: label.to_string(),
        scanned_dir: source_dir.display().to_string(),
        target_dir: target_root.display().to_string(),
        target_folder_name,
        total_to_move,
        skipped_shortcuts,
        groups,
        summary,
    })
}

/// Safely organize loose files in Desktop or Downloads into `已整理_YYYYMM/<类别>`,
/// optionally filtered to user-selected categories, returning a full structured report.
pub fn execute_organize_folder(
    source_kind: &str,
    allowed_categories: Option<&[String]>,
) -> Result<OrganizeResult> {
    let (source_dir, norm_kind, label) = resolve_organize_source(source_kind)?;
    execute_organize_dir(&source_dir, norm_kind, label, allowed_categories)
}

pub fn execute_organize_dir(
    source_dir: &Path,
    source_kind: &str,
    label: &str,
    allowed_categories: Option<&[String]>,
) -> Result<OrganizeResult> {
    let preview = preview_organize_dir(source_dir, source_kind, label)?;
    let filter_set: Option<HashSet<&str>> =
        allowed_categories.map(|cats| cats.iter().map(|s| s.as_str()).collect());

    let mut moved_count = 0usize;
    let mut failed_count = 0usize;
    let mut moved_groups: Vec<OrganizeCategoryGroup> = Vec::new();

    for grp in preview.groups {
        if let Some(ref set) = filter_set {
            if !set.contains(grp.category.as_str()) {
                continue;
            }
        }
        let cat_dir = PathBuf::from(&grp.dest_dir);
        let mut actual_files: Vec<OrganizeFileItem> = Vec::new();
        for item in grp.files {
            let src = PathBuf::from(&item.src_path);
            if !src.exists() {
                continue;
            }
            if std::fs::create_dir_all(&cat_dir).is_err() {
                failed_count += 1;
                continue;
            }
            let dest = unique_dest_path(&cat_dir, &item.name);
            if std::fs::rename(&src, &dest).is_ok() {
                moved_count += 1;
                actual_files.push(OrganizeFileItem {
                    dest_path: dest.display().to_string(),
                    ..item
                });
            } else {
                failed_count += 1;
            }
        }
        if !actual_files.is_empty() {
            moved_groups.push(OrganizeCategoryGroup {
                category: grp.category,
                dest_dir: grp.dest_dir,
                count: actual_files.len(),
                files: actual_files,
            });
        }
    }

    let summary = if moved_count == 0 {
        format!(
            "{}没有文件被移动（已保护 {} 个快捷方式/程序）。",
            label, preview.skipped_shortcuts
        )
    } else {
        let breakdown = moved_groups
            .iter()
            .map(|g| format!("{} {} 个", g.category, g.count))
            .collect::<Vec<_>>()
            .join("、");
        let fail_note = if failed_count > 0 {
            format!("，{} 个文件正被占用已跳过", failed_count)
        } else {
            String::new()
        };
        format!(
            "整理完成！共归类 {} 个{}文件到「{}」（{}），保护 {} 个快捷方式/图标{}。",
            moved_count,
            label,
            preview.target_folder_name,
            breakdown,
            preview.skipped_shortcuts,
            fail_note
        )
    };

    Ok(OrganizeResult {
        scanned_dir: preview.scanned_dir,
        target_dir: preview.target_dir,
        moved_count,
        failed_count,
        skipped_shortcuts: preview.skipped_shortcuts,
        groups: moved_groups,
        summary,
    })
}

pub fn safe_organize_folder(source_kind: &str) -> Result<OrganizeResult> {
    execute_organize_folder(source_kind, None)
}

/// Convert OS paths (picked via dialog or dropped via native drag-drop) into UI-friendly file metadata.
pub fn describe_picked_files(paths: &[PathBuf]) -> Vec<PickedFileInfo> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for p in paths {
        if !p.exists() {
            continue;
        }
        let key = p.display().to_string();
        if !seen.insert(key.to_lowercase()) {
            continue;
        }
        let is_dir = p.is_dir();
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&key)
            .to_string();
        let ext = if is_dir {
            String::new()
        } else {
            p.extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let size_bytes = if is_dir {
            0
        } else {
            std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
        };
        out.push(PickedFileInfo {
            path: key,
            name,
            size_bytes,
            size_label: if is_dir {
                "文件夹".to_string()
            } else {
                format_size_human(size_bytes)
            },
            ext,
            is_dir,
        });
    }
    out
}

/// Copy user-dropped or user-picked files (and optional folders' files) into `<workspace>/待处理文件/<timestamp>/`
/// and optionally write a plain-Chinese task brief so Antigravity can immediately process them.
pub fn stage_files_for_workspace(
    workspace_dir: &Path,
    paths: &[PathBuf],
    task_instruction: Option<&str>,
) -> Result<StagedFilesResult> {
    if paths.is_empty() {
        bail!("未选择任何文件");
    }
    let batch_tag = Local::now().format("%m%d_%H%M%S").to_string();
    let staged_dir = workspace_dir.join("待处理文件").join(&batch_tag);
    std::fs::create_dir_all(&staged_dir)?;

    let mut copied_names = Vec::new();
    for src in paths {
        if !src.exists() {
            continue;
        }
        if src.is_file() {
            if let Some(fname) = src.file_name().and_then(|s| s.to_str()) {
                let dst = unique_dest_path(&staged_dir, fname);
                if std::fs::copy(src, &dst).is_ok() {
                    copied_names.push(fname.to_string());
                }
            }
        } else if src.is_dir() {
            // Stage top-level files inside a dropped folder so folder drag-drop also works gracefully!
            if let Ok(rd) = std::fs::read_dir(src) {
                for entry in rd.flatten() {
                    let ep = entry.path();
                    if ep.is_file() {
                        if let Some(fname) = ep.file_name().and_then(|s| s.to_str()) {
                            let dst = unique_dest_path(&staged_dir, fname);
                            if std::fs::copy(&ep, &dst).is_ok() {
                                copied_names.push(fname.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    if copied_names.is_empty() {
        let _ = std::fs::remove_dir_all(&staged_dir);
        bail!("所选路径中没有可复制的常规文件");
    }

    let prompt_file = if let Some(instr) = task_instruction.filter(|s| !s.trim().is_empty()) {
        let pf = staged_dir.join("请AI帮我处理.txt");
        let body = format!(
            "任务说明：{}\r\n\r\n已放入的文件：\r\n{}\r\n",
            instr.trim(),
            copied_names
                .iter()
                .map(|n| format!("- {}", n))
                .collect::<Vec<_>>()
                .join("\r\n")
        );
        let _ = std::fs::write(&pf, body);
        Some(pf.display().to_string())
    } else {
        None
    };

    let summary = format!(
        "已接收 {} 份文件（{}），放入工作区等待处理",
        copied_names.len(),
        copied_names.iter().take(2).cloned().collect::<Vec<_>>().join("、")
    );

    Ok(StagedFilesResult {
        workspace_dir: workspace_dir.display().to_string(),
        staged_dir: staged_dir.display().to_string(),
        files: copied_names,
        prompt_file,
        summary,
    })
}

// ==================== SESSION, PROJECT & DOCUMENT CATALOG ====================

/// Decode `file:///d%3A/foo/%E6%B5%8B%E8%AF%95` (Windows) or `file:///Users/name/dir` (macOS) to PathBuf.
pub fn decode_antigravity_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let mut bytes: Vec<u8> = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    // On Windows `file:///d:/...` decodes to `/d:/...` — strip leading `/` and uppercase drive letter
    let b = decoded.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        let drive = (b[1] as char).to_ascii_uppercase();
        let tail = decoded[2..].replace('/', "\\");
        Some(PathBuf::from(format!("{}{}", drive, tail)))
    } else {
        Some(PathBuf::from(decoded))
    }
}

/// Parse `title:"..."` and `last_user_view_time:{seconds:...}` from `~/.gemini/antigravity/annotations/<id>.pbtxt`.
pub fn parse_pbtxt_annotation(text: &str) -> (Option<String>, Option<i64>) {
    let title = extract_pbtxt_quoted_field(text, "title:");
    let ts = text.find("seconds:").and_then(|idx| {
        let rest = &text[idx + "seconds:".len()..];
        let digits: String = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse::<i64>().ok()
    });
    (title, ts)
}

fn extract_pbtxt_quoted_field(text: &str, key: &str) -> Option<String> {
    let pos = text.find(key)?;
    let rest = text[pos + key.len()..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let bytes = rest.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            break;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let nxt = bytes[i + 1];
            match nxt {
                b'"' => {
                    out.push(b'"');
                    i += 2;
                    continue;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                    continue;
                }
                b'n' => {
                    out.push(b' ');
                    i += 2;
                    continue;
                }
                b't' => {
                    out.push(b' ');
                    i += 2;
                    continue;
                }
                b'0'..=b'7' if i + 3 < bytes.len() => {
                    if let Ok(oct) = std::str::from_utf8(&bytes[i + 1..i + 4]) {
                        if let Ok(val) = u8::from_str_radix(oct, 8) {
                            out.push(val);
                            i += 4;
                            continue;
                        }
                    }
                    out.push(nxt);
                    i += 2;
                    continue;
                }
                _ => {
                    out.push(nxt);
                    i += 2;
                    continue;
                }
            }
        }
        out.push(b);
        i += 1;
    }
    let s = String::from_utf8_lossy(&out).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn is_hidden_noise_entry(name: &str, is_dir: bool) -> bool {
    let low = name.to_ascii_lowercase();
    if is_dir {
        matches!(
            low.as_str(),
            ".system_generated" | ".git" | "node_modules" | "target" | ".tempmediastorage" | "browser_sandbox"
        )
    } else {
        low == "desktop.ini"
            || low == ".ds_store"
            || low == "thumbs.db"
            || low.ends_with(".metadata.json")
            || low.ends_with(".resolved")
            || low.contains(".resolved.")
    }
}

fn count_visible_files_shallow(dir: &Path) -> (usize, i64) {
    let mut count = 0usize;
    let mut latest_ts = dir
        .metadata()
        .and_then(|m| m.modified())
        .map(system_time_to_unix)
        .unwrap_or(0);

    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, latest_ts);
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let is_dir = p.is_dir();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if is_hidden_noise_entry(name, is_dir) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(mt) = meta.modified() {
                latest_ts = latest_ts.max(system_time_to_unix(mt));
            }
        }
        if is_dir {
            // Count immediate visible files inside useful subdirs like `.user_uploaded`, `scratch`, `待处理文件`
            if matches!(name, ".user_uploaded" | "scratch" | "待处理文件") {
                if let Ok(sub_rd) = std::fs::read_dir(&p) {
                    for se in sub_rd.flatten() {
                        let sp = se.path();
                        let sname = sp.file_name().and_then(|s| s.to_str()).unwrap_or("");
                        if !is_hidden_noise_entry(sname, sp.is_dir()) {
                            count += 1;
                        }
                    }
                }
            } else {
                count += 1;
            }
        } else {
            count += 1;
        }
    }
    (count, latest_ts)
}

/// Discover all meaningful family workspaces, organized folders, Antigravity projects, and Antigravity conversation artifact folders.
pub fn scan_workspace_catalog(install_dir: &Path, workspace_name: &str) -> Vec<CatalogLocation> {
    let mut out: Vec<CatalogLocation> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    let mut push_unique = |loc: CatalogLocation| {
        let norm_key = loc.path.trim_end_matches(['\\', '/']).to_lowercase();
        if seen_paths.insert(norm_key) {
            out.push(loc);
        }
    };

    // 1. Easy2AGY Family Workspace & 待处理文件
    let ws_dir = install_dir.join(workspace_name);
    if ws_dir.exists() {
        let (cnt, ts) = count_visible_files_shallow(&ws_dir);
        push_unique(CatalogLocation {
            id: "ws-main".into(),
            kind: "workspace".into(),
            kind_label: "工作区".into(),
            name: workspace_name.to_string(),
            path: ws_dir.display().to_string(),
            exists: true,
            file_count: cnt,
            modified_ts: ts,
            modified_label: format_timestamp_label(ts),
            subtitle: "默认家庭 AI 工作区与待处理文件".into(),
        });
    }
    let staging_dir = ws_dir.join("待处理文件");
    if staging_dir.exists() {
        let (cnt, ts) = count_visible_files_shallow(&staging_dir);
        if cnt > 0 {
            push_unique(CatalogLocation {
                id: "ws-staged".into(),
                kind: "workspace".into(),
                kind_label: "待处理".into(),
                name: "拖入与上传的资料".into(),
                path: staging_dir.display().to_string(),
                exists: true,
                file_count: cnt,
                modified_ts: ts,
                modified_label: format_timestamp_label(ts),
                subtitle: "通过助手上传或拖入的文件批次".into(),
            });
        }
    }

    // 1b. Easy2AGY Outputs (`<install_dir>/outputs/{agy_projects,summaries,converted}`)
    let outputs_root = install_dir.join("outputs");
    for (sub, id, name, subtitle) in [
        ("agy_projects", "out-projects", "AI 项目产出", "AGY 生成的项目与脚本产出"),
        ("summaries", "out-summaries", "文档总结产出", "AGY 静默生成的文档总结"),
        ("converted", "out-converted", "格式转换产出", "音视频、图片与文档转换结果"),
    ] {
        let out_dir = outputs_root.join(sub);
        if out_dir.exists() && out_dir.is_dir() {
            let (cnt, ts) = count_visible_files_shallow(&out_dir);
            push_unique(CatalogLocation {
                id: id.into(),
                kind: "outputs".into(),
                kind_label: "产出".into(),
                name: name.into(),
                path: out_dir.display().to_string(),
                exists: true,
                file_count: cnt,
                modified_ts: ts,
                modified_label: format_timestamp_label(ts),
                subtitle: subtitle.into(),
            });
        }
    }

    // 2. Desktop / Downloads organized folders (`已整理_YYYYMM`)
    let mut organized_locs: Vec<CatalogLocation> = Vec::new();
    for (base_opt, base_label) in [(dirs::desktop_dir(), "桌面"), (dirs::download_dir(), "下载")] {
        if let Some(base) = base_opt {
            if let Ok(rd) = std::fs::read_dir(&base) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if fname.starts_with("已整理_") {
                        let (cnt, ts) = count_visible_files_shallow(&p);
                        organized_locs.push(CatalogLocation {
                            id: format!("org-{}-{}", base_label, fname),
                            kind: "organized".into(),
                            kind_label: "已整理".into(),
                            name: format!("{} · {}", base_label, fname),
                            path: p.display().to_string(),
                            exists: true,
                            file_count: cnt,
                            modified_ts: ts,
                            modified_label: format_timestamp_label(ts),
                            subtitle: format!("自动归类的{}文件", base_label),
                        });
                    }
                }
            }
        }
    }
    organized_locs.sort_by(|a, b| b.modified_ts.cmp(&a.modified_ts));
    for loc in organized_locs {
        push_unique(loc);
    }

    // 3. Antigravity Projects (`~/.gemini/config/projects/*.json`)
    let mut project_locs: Vec<CatalogLocation> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let proj_dir = home.join(".gemini").join("config").join("projects");
        if let Ok(rd) = std::fs::read_dir(&proj_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&p) else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if val.get("sidecar").is_some() {
                    continue;
                }
                let folder_uri = val
                    .pointer("/projectResources/resources/0/folderUri")
                    .and_then(|v| v.as_str());
                let Some(uri) = folder_uri else {
                    continue;
                };
                let Some(folder_path) = decode_antigravity_file_uri(uri) else {
                    continue;
                };
                let exists = folder_path.exists();
                let name = val
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        folder_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| "未命名项目".to_string());
                let (cnt, ts) = if exists {
                    count_visible_files_shallow(&folder_path)
                } else {
                    (0, 0)
                };
                project_locs.push(CatalogLocation {
                    id: format!(
                        "proj-{}",
                        val.get("id").and_then(|v| v.as_str()).unwrap_or(&name)
                    ),
                    kind: "project".into(),
                    kind_label: "项目".into(),
                    name,
                    path: folder_path.display().to_string(),
                    exists,
                    file_count: cnt,
                    modified_ts: ts,
                    modified_label: format_timestamp_label(ts),
                    subtitle: if exists {
                        "Antigravity 项目目录".into()
                    } else {
                        "原目录已移动或不存在".into()
                    },
                });
            }
        }
    }
    project_locs.sort_by(|a, b| b.modified_ts.cmp(&a.modified_ts));
    for loc in project_locs {
        push_unique(loc);
    }

    // 4. Antigravity Conversation Artifact Folders (`~/.gemini/antigravity/brain/<uuid>` + `annotations/<uuid>.pbtxt`)
    let mut conv_locs: Vec<CatalogLocation> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let agy_root = home.join(".gemini").join("antigravity");
        let brain_dir = agy_root.join("brain");
        let ann_dir = agy_root.join("annotations");

        let mut ann_map: HashMap<String, (Option<String>, Option<i64>)> = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(&ann_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("pbtxt") {
                    continue;
                }
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(text) = std::fs::read_to_string(&p) {
                        let (title, mut ts) = parse_pbtxt_annotation(&text);
                        if ts.is_none() {
                            ts = entry
                                .metadata()
                                .and_then(|m| m.modified())
                                .ok()
                                .map(system_time_to_unix);
                        }
                        ann_map.insert(stem.to_string(), (title, ts));
                    }
                }
            }
        }

        if let Ok(rd) = std::fs::read_dir(&brain_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() {
                    continue;
                }
                let Some(id) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if id.eq_ignore_ascii_case("tempmediaStorage") || id.starts_with('.') {
                    continue;
                }
                let (cnt, dir_ts) = count_visible_files_shallow(&p);
                let (ann_title, ann_ts) = ann_map.get(id).cloned().unwrap_or((None, None));
                // Show conversations that either have files/uploads OR have a real user title
                if cnt == 0 && ann_title.is_none() {
                    continue;
                }
                let ts = ann_ts.unwrap_or(dir_ts).max(dir_ts);
                let title = ann_title.unwrap_or_else(|| format!("会话 {}", &id[..id.len().min(8)]));
                conv_locs.push(CatalogLocation {
                    id: format!("conv-{}", id),
                    kind: "conversation".into(),
                    kind_label: "会话".into(),
                    name: title,
                    path: p.display().to_string(),
                    exists: true,
                    file_count: cnt,
                    modified_ts: ts,
                    modified_label: format_timestamp_label(ts),
                    subtitle: if cnt > 0 {
                        format!("会话产出与上传资料（{} 项）", cnt)
                    } else {
                        "会话目录（暂无独立产出文件）".into()
                    },
                });
            }
        }
    }
    conv_locs.sort_by(|a, b| b.modified_ts.cmp(&a.modified_ts));
    for loc in conv_locs.into_iter().take(40) {
        push_unique(loc);
    }

    out
}

/// List folders and files inside any local folder for the built-in Session & Document Manager.
pub fn list_directory_contents(dir: &Path, show_hidden: bool) -> DirectoryListing {
    let exists = dir.exists() && dir.is_dir();
    let parent_path = dir.parent().map(|p| p.display().to_string());
    if !exists {
        return DirectoryListing {
            path: dir.display().to_string(),
            parent_path,
            exists: false,
            total_folders: 0,
            total_files: 0,
            items: Vec::new(),
        };
    }

    let mut folders: Vec<DirectoryEntryInfo> = Vec::new();
    let mut files: Vec<DirectoryEntryInfo> = Vec::new();

    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let is_dir = p.is_dir();
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !show_hidden && is_hidden_noise_entry(name, is_dir) {
                continue;
            }
            let meta = entry.metadata().ok();
            let size_bytes = if is_dir {
                0
            } else {
                meta.as_ref().map(|m| m.len()).unwrap_or(0)
            };
            let modified_ts = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map(system_time_to_unix)
                .unwrap_or(0);
            let ext = if is_dir {
                String::new()
            } else {
                p.extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
            };
            let display_name = match name {
                ".user_uploaded" => "用户上传的附件 (.user_uploaded)".to_string(),
                "scratch" => "临时产出文件 (scratch)".to_string(),
                _ => name.to_string(),
            };
            let info = DirectoryEntryInfo {
                name: name.to_string(),
                display_name,
                path: p.display().to_string(),
                is_dir,
                size_bytes,
                size_label: if is_dir {
                    "文件夹".to_string()
                } else {
                    format_size_human(size_bytes)
                },
                modified_ts,
                modified_label: format_timestamp_label(modified_ts),
                file_kind: classify_file_kind(&ext, is_dir).to_string(),
            };
            if is_dir {
                folders.push(info);
            } else {
                files.push(info);
            }
        }
    }

    folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    files.sort_by(|a, b| b.modified_ts.cmp(&a.modified_ts));
    let total_folders = folders.len();
    let total_files = files.len();
    folders.extend(files);

    DirectoryListing {
        path: dir.display().to_string(),
        parent_path,
        exists: true,
        total_folders,
        total_files,
        items: folders,
    }
}

fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    for idx in 1..1000 {
        let next_name = if ext.is_empty() {
            format!("{}_{}", stem, idx)
        } else {
            format!("{}_{}.{}", stem, idx, ext)
        };
        let p = dir.join(next_name);
        if !p.exists() {
            return p;
        }
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_files_copies_and_creates_instruction() {
        let base = std::env::temp_dir().join(format!("e2agy_stage_test_{}", rand::random::<u32>()));
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let sample = base.join("report.txt");
        std::fs::write(&sample, b"hello family").unwrap();

        let res = stage_files_for_workspace(&ws, &[sample], Some("请帮我总结要点")).unwrap();
        assert_eq!(res.files, vec!["report.txt"]);
        assert!(res.prompt_file.is_some());
        assert!(Path::new(&res.staged_dir).join("report.txt").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn organize_preview_and_selective_execute_preserves_shortcuts() {
        let base = std::env::temp_dir().join(format!("e2agy_org_test_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("photo.png"), b"png").unwrap();
        std::fs::write(base.join("notes.pdf"), b"pdf").unwrap();
        std::fs::write(base.join("WeChat.lnk"), b"lnk").unwrap();

        let prev = preview_organize_dir(&base, "desktop", "桌面").unwrap();
        assert_eq!(prev.total_to_move, 2);
        assert_eq!(prev.skipped_shortcuts, 1);
        assert_eq!(prev.groups.len(), 2);
        // Preview MUST NOT move files!
        assert!(base.join("photo.png").exists());
        assert!(base.join("notes.pdf").exists());

        // Execute only for "图片"
        let only_img = vec!["图片".to_string()];
        let res = execute_organize_dir(&base, "desktop", "桌面", Some(&only_img)).unwrap();
        assert_eq!(res.moved_count, 1);
        assert_eq!(res.skipped_shortcuts, 1);
        assert!(!base.join("photo.png").exists());
        assert!(base.join("notes.pdf").exists()); // excluded category stays untouched
        assert!(base.join("WeChat.lnk").exists()); // shortcut protected!

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn decode_file_uri_and_parse_pbtxt_work() {
        let p = decode_antigravity_file_uri("file:///d%3A/zju353%E7%A0%94/%E5%A4%8D%E4%B9%A0%E8%AE%A1%E5%88%92").unwrap();
        assert_eq!(p, PathBuf::from(r"D:\zju353研\复习计划"));

        let raw = r#"title:"浙江大学导师研究方向分析"  last_user_view_time:{seconds:1798123494  nanos:357000000}"#;
        let (title, ts) = parse_pbtxt_annotation(raw);
        assert_eq!(title.as_deref(), Some("浙江大学导师研究方向分析"));
        assert_eq!(ts, Some(1798123494));

        // Also test octal escaped UTF-8 title (`你好` = \344\275\240\345\245\275)
        let raw_oct = r#"title:"\344\275\240\345\245\275"  last_user_view_time:{seconds:1700000000}"#;
        let (title2, ts2) = parse_pbtxt_annotation(raw_oct);
        assert_eq!(title2.as_deref(), Some("你好"));
        assert_eq!(ts2, Some(1700000000));
    }

    #[test]
    fn scan_workspace_catalog_indexes_outputs_subdirs() {
        let base = std::env::temp_dir().join(format!("e2agy_cat_test_{}", rand::random::<u32>()));
        let ws = base.join("我的AI工作区");
        let out_proj = base.join("outputs").join("agy_projects");
        let out_sum = base.join("outputs").join("summaries");
        let out_conv = base.join("outputs").join("converted");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&out_proj).unwrap();
        std::fs::create_dir_all(&out_sum).unwrap();
        std::fs::create_dir_all(&out_conv).unwrap();
        std::fs::write(out_sum.join("notes_总结.md"), b"# summary").unwrap();

        let catalog = scan_workspace_catalog(&base, "我的AI工作区");
        let outputs: Vec<&CatalogLocation> =
            catalog.iter().filter(|c| c.kind == "outputs").collect();
        assert_eq!(outputs.len(), 3);
        assert!(outputs.iter().all(|c| c.kind_label == "产出"));
        let sum_entry = outputs.iter().find(|c| c.id == "out-summaries").unwrap();
        assert_eq!(sum_entry.file_count, 1);

        let _ = std::fs::remove_dir_all(&base);
    }
}
