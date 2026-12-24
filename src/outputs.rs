use crate::auth::{ensure_agy_cli, find_agy_cli, strip_ansi};
use crate::config::LocalState;
use crate::mihomo::ProgressState;
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::sync::RwLock;

const MAX_READ_BYTES_PER_FILE: usize = 512 * 1024;
const MAX_TOTAL_PROMPT_CHARS: usize = 24_000;
const MAX_STORED_JOBS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Projects,
    Summaries,
    Converted,
}

impl OutputKind {
    pub fn subdir_name(self) -> &'static str {
        match self {
            Self::Projects => "agy_projects",
            Self::Summaries => "summaries",
            Self::Converted => "converted",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputConfigView {
    pub install_dir: String,
    pub custom_global_dir: Option<String>,
    pub projects_default: String,
    pub projects_effective: String,
    pub summaries_default: String,
    pub summaries_effective: String,
    pub converted_default: String,
    pub converted_effective: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SummaryResult {
    pub source_files: Vec<String>,
    pub output_file: String,
    pub output_dir: String,
    pub summary_preview: String,
    pub used_agy_cli: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SummaryJob {
    pub job_id: String,
    /// "queued" | "preparing_agy" | "summarizing" | "done" | "error"
    pub status: String,
    pub stage: String,
    pub percent: u8,
    pub source_files: Vec<String>,
    pub output_dir: String,
    pub output_files: Vec<String>,
    pub output_file: Option<String>,
    pub summary_preview: Option<String>,
    pub message: String,
    pub error: Option<String>,
    pub created_at: String,
}

pub struct SummaryManager {
    install_dir: PathBuf,
    jobs: Arc<StdRwLock<HashMap<String, SummaryJob>>>,
    order: Arc<StdRwLock<Vec<String>>>,
}

impl SummaryManager {
    pub fn new(install_dir: PathBuf) -> Self {
        ensure_output_dirs(&install_dir);
        Self {
            install_dir,
            jobs: Arc::new(StdRwLock::new(HashMap::new())),
            order: Arc::new(StdRwLock::new(Vec::new())),
        }
    }

    pub fn get_job(&self, job_id: &str) -> Option<SummaryJob> {
        self.jobs.read().ok()?.get(job_id).cloned()
    }

    pub fn list_jobs(&self) -> Vec<SummaryJob> {
        let Ok(order) = self.order.read() else {
            return Vec::new();
        };
        let Ok(jobs) = self.jobs.read() else {
            return Vec::new();
        };
        order
            .iter()
            .rev()
            .filter_map(|id| jobs.get(id).cloned())
            .collect()
    }

    pub fn enqueue_summary(
        &self,
        state: LocalState,
        paths: Vec<PathBuf>,
        instruction: Option<String>,
        custom_out_dir: Option<PathBuf>,
        proxy_port: Option<u16>,
        progress: Arc<RwLock<ProgressState>>,
    ) -> Result<SummaryJob> {
        let existing_paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.exists()).collect();
        if existing_paths.is_empty() {
            bail!("未找到可总结的文档文件，请重新选择或拖入文件");
        }

        let resolved_out_dir = resolve_output_dir(
            &self.install_dir,
            &state,
            OutputKind::Summaries,
            custom_out_dir.as_deref(),
        );
        let job_id = format!(
            "sum_{}_{:04}",
            Local::now().format("%Y%m%d%H%M%S"),
            rand::random::<u16>() % 10000
        );
        let has_agy = find_agy_cli(&self.install_dir).is_some();
        let initial_status = if has_agy { "queued" } else { "preparing_agy" };
        let initial_stage = if has_agy {
            "正在排队准备通过内部 AGY 静默总结文档..."
        } else {
            "首次使用需要静默准备内部 AGY 组件..."
        };

        let job = SummaryJob {
            job_id: job_id.clone(),
            status: initial_status.to_string(),
            stage: initial_stage.to_string(),
            percent: if has_agy { 10 } else { 5 },
            source_files: existing_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            output_dir: resolved_out_dir.display().to_string(),
            output_files: Vec::new(),
            output_file: None,
            summary_preview: None,
            message: initial_stage.to_string(),
            error: None,
            created_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        };

        self.insert_job(job.clone());

        let install_dir = self.install_dir.clone();
        let jobs_arc = self.jobs.clone();
        let job_id_bg = job_id.clone();

        tokio::spawn(async move {
            if find_agy_cli(&install_dir).is_none() {
                update_job(&jobs_arc, &job_id_bg, |j| {
                    j.status = "preparing_agy".to_string();
                    j.stage = "正在静默准备内部 AGY 引擎...".to_string();
                    j.message = j.stage.clone();
                    j.percent = 15;
                });
                match proxy_port {
                    Some(port) => {
                        if let Err(e) = ensure_agy_cli(&install_dir, port, progress).await {
                            let msg = format!("需要授权或准备内部 AGY 引擎失败：{}", e);
                            update_job(&jobs_arc, &job_id_bg, |j| {
                                j.status = "error".to_string();
                                j.stage = "内部 AGY 准备失败".to_string();
                                j.percent = 100;
                                j.error = Some(msg.clone());
                                j.message = msg;
                            });
                            return;
                        }
                    }
                    None => {
                        let msg = "需要授权内部 AGY 引擎（请先开启网络加速以准备组件）".to_string();
                        update_job(&jobs_arc, &job_id_bg, |j| {
                            j.status = "error".to_string();
                            j.stage = "需要授权内部 AGY 引擎".to_string();
                            j.percent = 100;
                            j.error = Some(msg.clone());
                            j.message = msg;
                        });
                        return;
                    }
                }
            }

            update_job(&jobs_arc, &job_id_bg, |j| {
                j.status = "summarizing".to_string();
                j.stage = "正在通过内部 AGY 静默读取并总结文档...".to_string();
                j.message = j.stage.clone();
                j.percent = 55;
            });

            let pandoc = discover_pandoc_exe(&install_dir);
            let pdftotext = discover_pdftotext_exe(&install_dir);

            match summarize_documents_silently(
                &install_dir,
                &state,
                &existing_paths,
                instruction.as_deref(),
                custom_out_dir.as_deref(),
                proxy_port,
                pandoc.as_deref(),
                pdftotext.as_deref(),
            )
            .await
            {
                Ok(res) => {
                    update_job(&jobs_arc, &job_id_bg, |j| {
                        j.status = "done".to_string();
                        j.stage = "文档总结已完成".to_string();
                        j.percent = 100;
                        j.output_dir = res.output_dir.clone();
                        j.output_files = vec![res.output_file.clone()];
                        j.output_file = Some(res.output_file.clone());
                        j.summary_preview = Some(res.summary_preview.clone());
                        j.message = res.message.clone();
                        j.error = None;
                    });
                }
                Err(e) => {
                    let msg = e.to_string();
                    update_job(&jobs_arc, &job_id_bg, |j| {
                        j.status = "error".to_string();
                        j.stage = "文档总结未完成".to_string();
                        j.percent = 100;
                        j.error = Some(msg.clone());
                        j.message = msg;
                    });
                }
            }
        });

        Ok(job)
    }

    fn insert_job(&self, job: SummaryJob) {
        if let (Ok(mut jobs), Ok(mut order)) = (self.jobs.write(), self.order.write()) {
            let id = job.job_id.clone();
            jobs.insert(id.clone(), job);
            order.push(id);
            while order.len() > MAX_STORED_JOBS {
                let oldest = order.remove(0);
                jobs.remove(&oldest);
            }
        }
    }
}

fn update_job<F>(jobs: &Arc<StdRwLock<HashMap<String, SummaryJob>>>, job_id: &str, f: F)
where
    F: FnOnce(&mut SummaryJob),
{
    if let Ok(mut map) = jobs.write() {
        if let Some(j) = map.get_mut(job_id) {
            f(j);
        }
    }
}

pub fn ensure_output_dirs(install_dir: &Path) -> OutputConfigView {
    let base = install_dir.join("outputs");
    let projects = base.join(OutputKind::Projects.subdir_name());
    let summaries = base.join(OutputKind::Summaries.subdir_name());
    let converted = base.join(OutputKind::Converted.subdir_name());
    let _ = std::fs::create_dir_all(&projects);
    let _ = std::fs::create_dir_all(&summaries);
    let _ = std::fs::create_dir_all(&converted);

    let p_str = projects.display().to_string();
    let s_str = summaries.display().to_string();
    let c_str = converted.display().to_string();

    OutputConfigView {
        install_dir: install_dir.display().to_string(),
        custom_global_dir: None,
        projects_default: p_str.clone(),
        projects_effective: p_str,
        summaries_default: s_str.clone(),
        summaries_effective: s_str,
        converted_default: c_str.clone(),
        converted_effective: c_str,
    }
}

pub fn build_output_config_view(install_dir: &Path, state: &LocalState) -> OutputConfigView {
    let mut view = ensure_output_dirs(install_dir);
    view.custom_global_dir = state
        .custom_output_dir
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.display().to_string());
    view.projects_effective =
        resolve_output_dir(install_dir, state, OutputKind::Projects, None)
            .display()
            .to_string();
    view.summaries_effective =
        resolve_output_dir(install_dir, state, OutputKind::Summaries, None)
            .display()
            .to_string();
    view.converted_effective =
        resolve_output_dir(install_dir, state, OutputKind::Converted, None)
            .display()
            .to_string();
    view
}

/// Resolve output directory in strict priority:
/// 1) `per_task_override`
/// 2) per-kind custom (`custom_output_projects` / `custom_output_summaries` / `custom_output_converted`)
/// 3) `custom_output_dir/<subdir>`
/// 4) `<install_dir>/outputs/<subdir>`
pub fn resolve_output_dir(
    install_dir: &Path,
    state: &LocalState,
    kind: OutputKind,
    per_task_override: Option<&Path>,
) -> PathBuf {
    let subdir = kind.subdir_name();
    let resolved = if let Some(ov) = per_task_override.filter(|p| !p.as_os_str().is_empty()) {
        ov.to_path_buf()
    } else {
        let per_kind = match kind {
            OutputKind::Projects => state.custom_output_projects.as_deref(),
            OutputKind::Summaries => state.custom_output_summaries.as_deref(),
            OutputKind::Converted => state.custom_output_converted.as_deref(),
        };
        if let Some(pk) = per_kind.filter(|p| !p.as_os_str().is_empty()) {
            pk.to_path_buf()
        } else if let Some(global) = state
            .custom_output_dir
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            global.join(subdir)
        } else {
            install_dir.join("outputs").join(subdir)
        }
    };

    let _ = std::fs::create_dir_all(&resolved);
    resolved
}

pub fn discover_pandoc_exe(install_dir: &Path) -> Option<PathBuf> {
    let bin = if cfg!(target_os = "windows") {
        "pandoc.exe"
    } else {
        "pandoc"
    };
    let reserved = install_dir.join("tools").join("pandoc").join(bin);
    if reserved.exists() {
        return Some(reserved);
    }
    None
}

pub fn discover_pdftotext_exe(install_dir: &Path) -> Option<PathBuf> {
    let bin = if cfg!(target_os = "windows") {
        "pdftotext.exe"
    } else {
        "pdftotext"
    };
    let reserved = install_dir.join("tools").join("pdf").join(bin);
    if reserved.exists() {
        return Some(reserved);
    }
    None
}

/// Summarize one or more documents silently via standalone `agy` CLI (`agy -p ... --output-format text`)
/// without launching Antigravity Desktop, and save the Markdown summary into the resolved summaries directory.
pub async fn summarize_documents_silently(
    install_dir: &Path,
    state: &LocalState,
    paths: &[PathBuf],
    instruction: Option<&str>,
    custom_out_dir: Option<&Path>,
    proxy_port: Option<u16>,
    pandoc_exe: Option<&Path>,
    pdftotext_exe: Option<&Path>,
) -> Result<SummaryResult> {
    let valid_paths: Vec<PathBuf> = paths.iter().filter(|p| p.is_file()).cloned().collect();
    if valid_paths.is_empty() {
        bail!("未找到有效的文档文件，请确认文件存在后重试");
    }

    let agy_exe = find_agy_cli(install_dir)
        .ok_or_else(|| anyhow!("需要授权内部 AGY 引擎（尚未安装独立 agy 组件）"))?;

    let pandoc_resolved = pandoc_exe
        .map(PathBuf::from)
        .or_else(|| discover_pandoc_exe(install_dir));
    let pdftotext_resolved = pdftotext_exe
        .map(PathBuf::from)
        .or_else(|| discover_pdftotext_exe(install_dir));

    let mut sections = Vec::new();
    let mut source_files = Vec::new();
    let mut total_chars = 0usize;

    for p in &valid_paths {
        source_files.push(p.display().to_string());
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("未命名文档")
            .to_string();
        let p_clone = p.clone();
        let pandoc_clone = pandoc_resolved.clone();
        let pdftotext_clone = pdftotext_resolved.clone();
        let extracted = tokio::task::spawn_blocking(move || {
            extract_document_text(
                &p_clone,
                pandoc_clone.as_deref(),
                pdftotext_clone.as_deref(),
            )
        })
        .await
        .map_err(|e| anyhow!("文档读取任务异常：{}", e))?;
        let body = match extracted {
            Ok(txt) if !txt.trim().is_empty() => txt,
            Ok(_) => {
                if valid_paths.len() == 1 {
                    bail!("未能从「{}」提取到可读文字（可能是纯扫描件 PDF 或空文件）", name);
                }
                "[未能提取到可读正文内容]".to_string()
            }
            Err(e) => {
                if valid_paths.len() == 1 {
                    return Err(e);
                }
                format!("[读取失败: {}]", e)
            }
        };

        let remaining = MAX_TOTAL_PROMPT_CHARS.saturating_sub(total_chars);
        if remaining == 0 {
            break;
        }
        let clipped = truncate_chars(&body, remaining.min(12_000));
        total_chars += clipped.chars().count();
        sections.push(format!("### 文档：{}\n{}", name, clipped));
    }

    if sections.is_empty() {
        bail!("未能从所选文档提取到可总结的内容");
    }

    let user_note = instruction
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("提炼核心内容、关键结论与需要关注或执行的事项");

    let prompt = format!(
        "请作为一位耐心细致的家庭 AI 助手，阅读下面提供的文档内容，用清晰通俗的简体中文输出一份结构化 Markdown 总结。\n\
        要求：\n\
        1. 包含「核心摘要」「重点信息」「待办与建议」等清晰小节；\n\
        2. 忠实于原文信息，不要编造数据；\n\
        3. 禁止使用任何 Emoji 表情符号；\n\
        4. 用户额外要求：{}\n\n\
        以下为待总结文档内容：\n\n{}",
        user_note,
        sections.join("\n\n---\n\n")
    );

    let work_dir = if install_dir.exists() {
        install_dir.to_path_buf()
    } else {
        std::env::temp_dir()
    };

    let answer = run_agy_cli_prompt(&agy_exe, &work_dir, proxy_port, &prompt).await?;

    let out_dir = resolve_output_dir(install_dir, state, OutputKind::Summaries, custom_out_dir);
    let first_stem = valid_paths[0]
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("文档");
    let out_path = build_summary_output_path(&out_dir, first_stem, &Local::now());

    let mut md = String::new();
    md.push_str(&format!("# {} - 文档总结\n\n", sanitize_file_stem(first_stem)));
    md.push_str(&format!(
        "- 生成时间：{}\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    ));
    md.push_str(&format!("- 总结要求：{}\n", user_note));
    md.push_str("- 来源文件：\n");
    for src in &source_files {
        md.push_str(&format!("  - `{}`\n", src));
    }
    md.push_str("\n---\n\n");
    md.push_str(answer.trim());
    md.push('\n');

    std::fs::write(&out_path, md)
        .with_context(|| format!("写入总结文件失败：{}", out_path.display()))?;

    let out_file_str = out_path.display().to_string();
    let out_dir_str = out_dir.display().to_string();
    let preview = truncate_chars(answer.trim(), 420);
    let message = format!("文档总结已完成，已保存至：{}", out_file_str);

    Ok(SummaryResult {
        source_files,
        output_file: out_file_str,
        output_dir: out_dir_str,
        summary_preview: preview,
        used_agy_cli: true,
        message,
    })
}

async fn run_agy_cli_prompt(
    agy_exe: &Path,
    work_dir: &Path,
    proxy_port: Option<u16>,
    prompt: &str,
) -> Result<String> {
    let mut cmd = tokio::process::Command::new(agy_exe);
    cmd.args(["-p", prompt, "--output-format", "text"])
        .current_dir(work_dir)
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

    let output = tokio::time::timeout(Duration::from_secs(75), cmd.output())
        .await
        .map_err(|_| anyhow!("内部 AGY 总结超时（超过 75 秒），建议缩小单次文档体积后重试"))?
        .context("无法调用独立 agy 组件")?;

    let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout))
        .trim()
        .to_string();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr))
        .trim()
        .to_string();
    let combined_low = format!("{}\n{}", stdout, stderr).to_ascii_lowercase();

    let auth_required = !output.status.success()
        && (combined_low.contains("not signed in")
            || combined_low.contains("unauthenticated")
            || combined_low.contains("please login")
            || combined_low.contains("agy login")
            || combined_low.contains("authenticate"));
    if auth_required {
        bail!("需要授权内部 AGY 引擎，请点击「授权连接内部 AGY」完成一次登录后重试");
    }

    let quota_limited = combined_low.contains("quota")
        || combined_low.contains("resource_exhausted")
        || combined_low.contains("rate_limit")
        || combined_low.contains("usage limit");
    if quota_limited && stdout.is_empty() {
        bail!("Antigravity 当前周期额度已达上限，请稍后再试");
    }

    if !stdout.is_empty() {
        Ok(stdout)
    } else if !stderr.is_empty() {
        bail!(
            "内部 AGY 总结返回提示：{}",
            stderr.lines().take(3).collect::<Vec<_>>().join(" ")
        )
    } else {
        bail!("内部 AGY 未返回总结内容（退出码 {:?}）", output.status.code())
    }
}

pub fn build_summary_output_path(
    out_dir: &Path,
    first_stem: &str,
    now: &chrono::DateTime<Local>,
) -> PathBuf {
    let clean_stem = sanitize_file_stem(first_stem);
    let ts = now.format("%Y%m%d_%H%M%S");
    let primary = out_dir.join(format!("{}_总结_{}.md", clean_stem, ts));
    if !primary.exists() {
        return primary;
    }
    for idx in 1..=99 {
        let candidate = out_dir.join(format!("{}_总结_{}_{}.md", clean_stem, ts, idx));
        if !candidate.exists() {
            return candidate;
        }
    }
    primary
}

pub fn sanitize_file_stem(stem: &str) -> String {
    let filtered: String = stem
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = filtered.trim().trim_matches('.');
    if trimmed.is_empty() {
        "文档".to_string()
    } else {
        truncate_chars(trimmed, 64)
    }
}

pub fn extract_document_text(
    path: &Path,
    pandoc_exe: Option<&Path>,
    pdftotext_exe: Option<&Path>,
) -> Result<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "log" | "xml" | "yaml" | "yml"
        | "ini" | "toml" | "cfg" | "conf" | "rs" | "py" | "js" | "ts" | "tsx" | "jsx"
        | "css" | "scss" | "sql" | "sh" | "bat" | "ps1" => read_text_file_bounded(path),
        "html" | "htm" => {
            let raw = read_text_file_bounded(path)?;
            Ok(strip_html_tags(&raw))
        }
        "docx" | "rtf" | "epub" | "odt" | "doc" => {
            if let Some(pandoc) = pandoc_exe.filter(|p| p.exists()) {
                if let Ok(txt) = run_pandoc_to_plain(pandoc, path) {
                    if !txt.trim().is_empty() {
                        return Ok(txt);
                    }
                }
            }
            match ext.as_str() {
                "docx" => extract_zip_xml_text(path, "word/document.xml"),
                "odt" => extract_zip_xml_text(path, "content.xml"),
                "rtf" => {
                    let raw = read_text_file_bounded(path)?;
                    Ok(strip_rtf_controls(&raw))
                }
                _ => bail!(
                    "读取「{}」需要文档转换组件 pandoc，请稍后或先在格式转换工具中准备工具包",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("文档")
                ),
            }
        }
        "pdf" => {
            if let Some(pdftotext) = pdftotext_exe.filter(|p| p.exists()) {
                if let Ok(txt) = run_pdftotext(pdftotext, path) {
                    if !txt.trim().is_empty() {
                        return Ok(txt);
                    }
                }
            }
            let bytes = std::fs::read(path)
                .with_context(|| format!("读取 PDF 失败：{}", path.display()))?;
            let basic = extract_pdf_basic_text(&bytes);
            if basic.trim().is_empty() {
                bail!(
                    "未能从 PDF「{}」直接提取文字，建议等待 PDF 解析组件准备就绪后重试",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("PDF")
                );
            }
            Ok(basic)
        }
        _ => read_text_file_bounded(path),
    }
}

fn read_text_file_bounded(path: &Path) -> Result<String> {
    let mut file =
        std::fs::File::open(path).with_context(|| format!("无法打开文件：{}", path.display()))?;
    let mut buf = Vec::new();
    let mut handle = file.by_ref().take(MAX_READ_BYTES_PER_FILE as u64);
    handle.read_to_end(&mut buf)?;

    if buf.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return Ok(String::from_utf16_lossy(&u16s));
    }
    if buf.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return Ok(String::from_utf16_lossy(&u16s));
    }
    if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok(String::from_utf8_lossy(&buf[3..]).to_string());
    }
    Ok(String::from_utf8_lossy(&buf).to_string())
}

fn run_pandoc_to_plain(pandoc: &Path, input: &Path) -> Result<String> {
    let mut cmd = Command::new(pandoc);
    cmd.arg(input).args(["-t", "plain", "--wrap=none"]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().context("运行 pandoc 提取文档文字失败")?;
    if !out.status.success() {
        bail!("pandoc 退出码异常");
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn run_pdftotext(pdftotext: &Path, input: &Path) -> Result<String> {
    let mut cmd = Command::new(pdftotext);
    cmd.args(["-enc", "UTF-8"]).arg(input).arg("-");
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().context("运行 pdftotext 提取 PDF 文字失败")?;
    if !out.status.success() {
        bail!("pdftotext 退出码异常");
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn extract_zip_xml_text(path: &Path, entry_name: &str) -> Result<String> {
    let file = std::fs::File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).context("文档压缩结构损坏")?;
    let mut entry = archive
        .by_name(entry_name)
        .with_context(|| format!("文档中缺少 {}", entry_name))?;
    let mut xml = String::new();
    entry
        .by_ref()
        .take(MAX_READ_BYTES_PER_FILE as u64)
        .read_to_string(&mut xml)?;
    Ok(strip_xml_tags_preserve_paragraphs(&xml))
}

fn strip_xml_tags_preserve_paragraphs(xml: &str) -> String {
    let with_breaks = xml
        .replace("</w:p>", "\n")
        .replace("</text:p>", "\n")
        .replace("<w:br/>", "\n")
        .replace("<w:tab/>", "\t");
    let mut out = String::with_capacity(with_breaks.len() / 2);
    let mut in_tag = false;
    for ch in with_breaks.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_rtf_controls(rtf: &str) -> String {
    let mut out = String::new();
    let mut chars = rtf.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' => {}
            '\\' => {
                if let Some(&next) = chars.peek() {
                    if next == '\'' {
                        chars.next();
                        chars.next();
                        chars.next();
                        continue;
                    }
                    if next == '\\' || next == '{' || next == '}' {
                        out.push(next);
                        chars.next();
                        continue;
                    }
                }
                while let Some(&nc) = chars.peek() {
                    if nc.is_ascii_alphanumeric() || nc == '-' {
                        chars.next();
                    } else {
                        if nc == ' ' {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Basic fallback scanner for uncompressed PDF text operators (`(...) Tj` / `TJ`).
pub fn extract_pdf_basic_text(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_READ_BYTES_PER_FILE)]);
    let mut collected = Vec::new();
    let mut i = 0usize;
    let b = raw.as_bytes();
    while i < b.len() {
        if b[i] == b'(' {
            i += 1;
            let mut token = String::new();
            let mut escaped = false;
            while i < b.len() {
                let ch = b[i];
                if escaped {
                    match ch {
                        b'n' => token.push('\n'),
                        b'r' => token.push('\r'),
                        b't' => token.push('\t'),
                        _ => token.push(ch as char),
                    }
                    escaped = false;
                } else if ch == b'\\' {
                    escaped = true;
                } else if ch == b')' {
                    i += 1;
                    break;
                } else if (0x20..=0x7E).contains(&ch) {
                    token.push(ch as char);
                }
                i += 1;
            }
            let trimmed = token.trim();
            if trimmed.len() >= 2 && trimmed.chars().any(|c| c.is_alphanumeric()) {
                collected.push(trimmed.to_string());
            }
        } else {
            i += 1;
        }
    }
    collected.join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PresetConfig;
    use std::io::Write;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "easy2agy_outputs_test_{}_{}",
            tag,
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ensure_output_dirs_creates_all_subfolders() {
        let root = temp_test_dir("ensure");
        let view = ensure_output_dirs(&root);
        assert!(root.join("outputs").join("agy_projects").is_dir());
        assert!(root.join("outputs").join("summaries").is_dir());
        assert!(root.join("outputs").join("converted").is_dir());
        assert_eq!(
            PathBuf::from(&view.projects_default),
            root.join("outputs").join("agy_projects")
        );
        assert_eq!(
            PathBuf::from(&view.summaries_default),
            root.join("outputs").join("summaries")
        );
        assert_eq!(
            PathBuf::from(&view.converted_default),
            root.join("outputs").join("converted")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_output_dir_respects_strict_priority() {
        let root = temp_test_dir("prio");
        let preset = PresetConfig::default();
        let mut st = LocalState::new_installed(root.clone(), &preset);

        // 4) Default <install_dir>/outputs/<subdir>
        let def = resolve_output_dir(&root, &st, OutputKind::Summaries, None);
        assert_eq!(def, root.join("outputs").join("summaries"));
        assert!(def.is_dir());

        // 3) Global custom_output_dir/<subdir>
        let global_dir = root.join("custom_global");
        st.custom_output_dir = Some(global_dir.clone());
        let g = resolve_output_dir(&root, &st, OutputKind::Summaries, None);
        assert_eq!(g, global_dir.join("summaries"));
        assert!(g.is_dir());

        // 2) Per-kind custom_output_summaries
        let kind_dir = root.join("custom_sum");
        st.custom_output_summaries = Some(kind_dir.clone());
        let k = resolve_output_dir(&root, &st, OutputKind::Summaries, None);
        assert_eq!(k, kind_dir);
        assert!(k.is_dir());

        // 1) Per-task override
        let task_dir = root.join("task_override");
        let t = resolve_output_dir(&root, &st, OutputKind::Summaries, Some(&task_dir));
        assert_eq!(t, task_dir);
        assert!(t.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn build_summary_output_path_generates_unique_markdown_filename() {
        let root = temp_test_dir("fname");
        let fixed = Local::now();
        let p1 = build_summary_output_path(&root, "季度报告:2026*", &fixed);
        let name1 = p1.file_name().unwrap().to_string_lossy().to_string();
        assert!(name1.starts_with("季度报告2026_总结_"));
        assert!(name1.ends_with(".md"));

        std::fs::write(&p1, b"x").unwrap();
        let p2 = build_summary_output_path(&root, "季度报告:2026*", &fixed);
        assert_ne!(p1, p2);
        assert!(p2.file_name().unwrap().to_string_lossy().ends_with("_1.md"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_document_text_handles_txt_html_docx_and_basic_pdf() {
        let root = temp_test_dir("extract");

        let txt_path = root.join("note.txt");
        std::fs::write(&txt_path, "第一行内容\n第二行关键事项").unwrap();
        let txt_out = extract_document_text(&txt_path, None, None).unwrap();
        assert!(txt_out.contains("第二行关键事项"));

        let html_path = root.join("page.html");
        std::fs::write(&html_path, "<html><body><h1>标题</h1><p>正文内容</p></body></html>")
            .unwrap();
        let html_out = extract_document_text(&html_path, None, None).unwrap();
        assert!(html_out.contains("标题"));
        assert!(html_out.contains("正文内容"));

        let docx_path = root.join("sample.docx");
        {
            let f = std::fs::File::create(&docx_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("word/document.xml", opts).unwrap();
            zw.write_all(
                br#"<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>Hello Docx</w:t></w:r></w:p></w:body></w:document>"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }
        let docx_out = extract_document_text(&docx_path, None, None).unwrap();
        assert!(docx_out.contains("Hello Docx"));

        let pdf_path = root.join("simple.pdf");
        std::fs::write(&pdf_path, b"%PDF-1.4\nBT /F1 12 Tf (Hello PDF Summary) Tj ET\n%%EOF")
            .unwrap();
        let pdf_out = extract_document_text(&pdf_path, None, None).unwrap();
        assert!(pdf_out.contains("Hello PDF Summary"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn summarize_documents_silently_errors_cleanly_without_agy_cli() {
        let root = temp_test_dir("no_agy");
        let doc = root.join("memo.md");
        std::fs::write(&doc, "# 会议纪要\n明天上午十点开会").unwrap();
        let preset = PresetConfig::default();
        let st = LocalState::new_installed(root.clone(), &preset);

        let err = summarize_documents_silently(
            &root,
            &st,
            &[doc],
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("AGY") || msg.contains("agy"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
