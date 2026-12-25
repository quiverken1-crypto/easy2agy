use anyhow::{bail, Result};
use chrono::Local;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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

/// Copy user-dropped or user-picked files (and optional folders' top-level files) into
/// `<workspace>/待处理文件/<timestamp>/` so Antigravity / NotebookLM can process them cleanly.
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
        copied_names
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join("、")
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
    let initial = dir.join(filename);
    if !initial.exists() {
        return initial;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(filename);
    let ext = p.extension().and_then(|s| s.to_str());
    for i in 1..1000u32 {
        let candidate = match ext {
            Some(e) => dir.join(format!("{} ({}).{}", stem, i, e)),
            None => dir.join(format!("{} ({})", stem, i)),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{}_{}", rand::random::<u32>(), filename))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_files_copies_and_creates_instruction() {
        let tmp = std::env::temp_dir().join(format!("e2agy_stage_{}", rand::random::<u32>()));
        let ws = tmp.join("我的AI工作区");
        let src = tmp.join("报告.txt");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(&src, b"hello").unwrap();

        let res = stage_files_for_workspace(&ws, &[src.clone()], Some("请帮我总结重点")).unwrap();
        assert_eq!(res.files.len(), 1);
        assert!(Path::new(&res.staged_dir).join("报告.txt").exists());
        assert!(res.prompt_file.as_ref().map(|p| Path::new(p).exists()).unwrap_or(false));

        let picked = describe_picked_files(&[src]);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].name, "报告.txt");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
