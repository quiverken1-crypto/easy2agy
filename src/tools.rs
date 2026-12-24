use anyhow::{bail, Result};
use chrono::Local;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct OrganizeResult {
    pub scanned_dir: String,
    pub target_dir: String,
    pub moved_count: usize,
    pub skipped_shortcuts: usize,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StagedFilesResult {
    pub workspace_dir: String,
    pub staged_dir: String,
    pub files: Vec<String>,
    pub prompt_file: Option<String>,
    pub summary: String,
}

/// Safely organize loose files in Desktop or Downloads into a neat subfolder (`已整理_YYYYMM/<类别>`)
/// while STRICTLY preserving `.lnk` / `.url` / `.exe` / `.app` / `.bat` shortcuts and folders so family icons never vanish!
pub fn safe_organize_folder(source_kind: &str) -> Result<OrganizeResult> {
    let source_dir = match source_kind {
        "downloads" => dirs::download_dir().ok_or_else(|| anyhow::anyhow!("找不到系统下载文件夹"))?,
        _ => dirs::desktop_dir().ok_or_else(|| anyhow::anyhow!("找不到系统桌面文件夹"))?,
    };

    let month_tag = Local::now().format("%Y%m").to_string();
    let target_root = source_dir.join(format!("已整理_{}", month_tag));

    let mut moved_count = 0usize;
    let mut skipped_shortcuts = 0usize;

    let entries = std::fs::read_dir(&source_dir)?;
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

        // NEVER move shortcuts, executables, or scripts on the desktop!
        if matches!(
            ext.as_str(),
            "lnk" | "url" | "exe" | "msi" | "bat" | "cmd" | "command" | "app" | "ini"
        ) {
            skipped_shortcuts += 1;
            continue;
        }

        let category = match ext.as_str() {
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "svg" => "图片",
            "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "pages" => "文档",
            "xls" | "xlsx" | "csv" | "ppt" | "pptx" | "numbers" | "key" => "表格与演示",
            "mp4" | "mov" | "mkv" | "avi" | "mp3" | "wav" | "m4a" | "flac" => "音视频",
            "zip" | "rar" | "7z" | "tar" | "gz" => "压缩包",
            _ => "其他文件",
        };

        let cat_dir = target_root.join(category);
        std::fs::create_dir_all(&cat_dir)?;
        let dest = unique_dest_path(&cat_dir, fname);
        if std::fs::rename(&path, &dest).is_ok() {
            moved_count += 1;
        }
    }

    let label = if source_kind == "downloads" { "下载" } else { "桌面" };
    let summary = if moved_count == 0 {
        format!("{}已经很整洁啦，没有需要归类的散落文件（已保护 {} 个快捷方式/程序）。", label, skipped_shortcuts)
    } else {
        format!(
            "已安全归类 {} 个{}文件到「已整理_{}」（已完整保留 {} 个快捷方式/图标）。",
            moved_count, label, month_tag, skipped_shortcuts
        )
    };

    Ok(OrganizeResult {
        scanned_dir: source_dir.display().to_string(),
        target_dir: target_root.display().to_string(),
        moved_count,
        skipped_shortcuts,
        summary,
    })
}

/// Copy user-dropped or user-picked files into `<workspace>/待处理文件/<timestamp>/`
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
        if !src.exists() || !src.is_file() {
            continue;
        }
        let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let dst = unique_dest_path(&staged_dir, fname);
        if std::fs::copy(src, &dst).is_ok() {
            copied_names.push(fname.to_string());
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
}
