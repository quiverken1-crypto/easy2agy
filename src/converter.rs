use crate::mihomo::{set_progress, stream_download_to_file, ProgressState};
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use anyhow::{anyhow, bail, Context, Result};
use rand::Rng;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::sync::{Mutex as TokioMutex, RwLock};
use url::Url;

const GITHUB_MIRRORS: &[&str] = &["", "https://ghfast.top/", "https://gh-proxy.com/"];
const MAX_JOB_HISTORY: usize = 60;

const AUDIO_FORMATS: &[&str] = &["mp3", "wav", "m4a", "aac", "flac", "ogg", "opus"];
const VIDEO_FORMATS: &[&str] = &["mp4", "mkv", "mov", "avi", "webm", "gif"];
const IMAGE_FORMATS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "gif", "tiff", "ico", "pdf",
];
const DOCUMENT_FORMATS: &[&str] = &[
    "md", "txt", "html", "docx", "rtf", "epub", "odt", "pdf",
];

#[derive(Debug, Clone, Serialize)]
pub struct ToolItemStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub downloading: bool,
    pub progress_pct: u8,
    pub path: Option<String>,
    pub detail: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FormatMatrix {
    pub audio: Vec<String>,
    pub video: Vec<String>,
    pub image: Vec<String>,
    pub document: Vec<String>,
}

impl Default for FormatMatrix {
    fn default() -> Self {
        Self {
            audio: AUDIO_FORMATS.iter().map(|s| (*s).to_string()).collect(),
            video: VIDEO_FORMATS.iter().map(|s| (*s).to_string()).collect(),
            image: IMAGE_FORMATS.iter().map(|s| (*s).to_string()).collect(),
            document: DOCUMENT_FORMATS.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConverterStatus {
    pub tools_dir: String,
    pub tools: Vec<ToolItemStatus>,
    pub formats: FormatMatrix,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConverterJob {
    pub job_id: String,
    pub status: String,
    pub stage: String,
    pub percent: u8,
    pub target_format: String,
    pub total_files: usize,
    pub completed_files: usize,
    pub output_dir: String,
    pub output_files: Vec<String>,
    pub failed_files: Vec<String>,
    pub summary: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ToolRuntimeState {
    downloading: bool,
    progress_pct: u8,
    detail: String,
    error: Option<String>,
}

#[derive(Clone)]
pub struct ConverterManager {
    install_dir: PathBuf,
    jobs: Arc<StdRwLock<Vec<ConverterJob>>>,
    tool_states: Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    download_locks: Arc<StdRwLock<HashMap<String, Arc<TokioMutex<()>>>>>,
}

impl ConverterManager {
    pub fn new(install_dir: PathBuf) -> Self {
        ensure_tool_dirs(&install_dir);
        let mut locks = HashMap::new();
        for id in ["ffmpeg", "pandoc", "pdf"] {
            locks.insert(id.to_string(), Arc::new(TokioMutex::new(())));
        }
        Self {
            install_dir,
            jobs: Arc::new(StdRwLock::new(Vec::new())),
            tool_states: Arc::new(StdRwLock::new(HashMap::new())),
            download_locks: Arc::new(StdRwLock::new(locks)),
        }
    }

    pub fn tool_exe_path(&self, tool: &str) -> Option<PathBuf> {
        tool_exe_path(&self.install_dir, tool)
    }

    pub fn status(&self) -> ConverterStatus {
        ensure_tool_dirs(&self.install_dir);
        let states = self
            .tool_states
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        let defs = [
            ("ffmpeg", "FFmpeg 音视频与图片引擎"),
            ("pandoc", "Pandoc 文档排版转换引擎"),
            ("pdf", "PDF 提取与渲染引擎 (Poppler/Xpdf)"),
        ];

        let mut tools = Vec::with_capacity(defs.len());
        for (id, name) in defs {
            let exe = tool_exe_path(&self.install_dir, id);
            let installed = exe.is_some();
            let rt = states.get(id).cloned().unwrap_or_default();
            let detail = if rt.downloading {
                if rt.detail.is_empty() {
                    "正在后台静默准备中...".to_string()
                } else {
                    rt.detail.clone()
                }
            } else if installed {
                "已就绪（本地按需调用）".to_string()
            } else if let Some(ref err) = rt.error {
                format!("上次下载未完成：{}", err)
            } else {
                "未下载（首次转换对应格式时将自动静默安装）".to_string()
            };

            tools.push(ToolItemStatus {
                id: id.to_string(),
                name: name.to_string(),
                installed,
                downloading: rt.downloading,
                progress_pct: if installed { 100 } else { rt.progress_pct },
                path: exe.map(|p| p.display().to_string()),
                detail,
                error: rt.error,
            });
        }

        ConverterStatus {
            tools_dir: self.install_dir.join("tools").display().to_string(),
            tools,
            formats: FormatMatrix::default(),
        }
    }

    pub fn prepare_tools_bg(
        &self,
        tools: Vec<String>,
        proxy_port: Option<u16>,
        progress: Arc<RwLock<ProgressState>>,
    ) -> ConverterStatus {
        ensure_tool_dirs(&self.install_dir);
        let requested: Vec<String> = if tools.is_empty() {
            vec!["ffmpeg".into(), "pandoc".into(), "pdf".into()]
        } else {
            normalize_tool_list(&tools)
        };

        for id in &requested {
            if tool_exe_path(&self.install_dir, id).is_some() {
                continue;
            }
            let already_downloading = self
                .tool_states
                .read()
                .ok()
                .and_then(|g| g.get(id).map(|s| s.downloading))
                .unwrap_or(false);
            if already_downloading {
                continue;
            }

            set_tool_runtime_state(
                &self.tool_states,
                id,
                ToolRuntimeState {
                    downloading: true,
                    progress_pct: 5,
                    detail: "已加入后台准备队列...".to_string(),
                    error: None,
                },
            );

            let mgr = self.clone();
            let tool_id = id.clone();
            let prog = progress.clone();
            spawn_bg(async move {
                let _ = mgr.ensure_tool_ready(&tool_id, proxy_port, prog).await;
            });
        }

        self.status()
    }

    pub fn enqueue_convert(
        &self,
        paths: Vec<PathBuf>,
        target_format: String,
        output_dir: PathBuf,
        quality: Option<String>,
        proxy_port: Option<u16>,
        progress: Arc<RwLock<ProgressState>>,
    ) -> Result<ConverterJob> {
        ensure_tool_dirs(&self.install_dir);

        let target = normalize_ext(&target_format);
        if target.is_empty() {
            bail!("请先选择目标输出格式");
        }
        if !is_supported_target_format(&target) {
            bail!("暂不支持转换为「.{}」格式", target);
        }

        let valid_paths: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
        if valid_paths.is_empty() {
            bail!("请先选择或拖入至少一个有效文件");
        }

        let mut required_tools: Vec<String> = Vec::new();
        let mut seen_tools: HashSet<String> = HashSet::new();
        let mut has_compatible_file = false;

        for p in &valid_paths {
            let src_ext = file_ext_normalized(p);
            if let Ok(plan) = plan_conversion_route(p, &src_ext, &target) {
                has_compatible_file = true;
                for t in plan.required_tools {
                    if seen_tools.insert(t.clone()) {
                        required_tools.push(t);
                    }
                }
            }
        }

        if !has_compatible_file {
            bail!(
                "所选文件无法转换为「.{}」（请确认源格式与目标格式属于同一大类或受支持的跨类转换）",
                target
            );
        }

        std::fs::create_dir_all(&output_dir)
            .with_context(|| format!("无法创建输出文件夹：{}", output_dir.display()))?;

        let job_id = format!("conv_{}", rand::thread_rng().gen::<u32>());
        let missing_tools: Vec<String> = required_tools
            .iter()
            .filter(|t| tool_exe_path(&self.install_dir, t).is_none())
            .cloned()
            .collect();

        let (initial_status, initial_stage) = if missing_tools.is_empty() {
            ("queued".to_string(), "已加入转换队列...".to_string())
        } else {
            (
                "downloading_tools".to_string(),
                format!("正在后台静默准备所需工具（{}）...", missing_tools.join("、")),
            )
        };

        let job = ConverterJob {
            job_id: job_id.clone(),
            status: initial_status,
            stage: initial_stage.clone(),
            percent: 2,
            target_format: target.clone(),
            total_files: valid_paths.len(),
            completed_files: 0,
            output_dir: output_dir.display().to_string(),
            output_files: Vec::new(),
            failed_files: Vec::new(),
            summary: initial_stage,
            error: None,
        };

        self.insert_job(job.clone());

        let mgr = self.clone();
        let job_id_bg = job_id.clone();
        let prog = progress.clone();
        spawn_bg(async move {
            mgr.run_convert_job(
                job_id_bg,
                valid_paths,
                target,
                output_dir,
                quality,
                required_tools,
                proxy_port,
                prog,
            )
            .await;
        });

        Ok(job)
    }

    pub fn get_job(&self, job_id: &str) -> Option<ConverterJob> {
        self.jobs
            .read()
            .ok()?
            .iter()
            .find(|j| j.job_id == job_id)
            .cloned()
    }

    pub fn list_jobs(&self) -> Vec<ConverterJob> {
        self.jobs
            .read()
            .map(|g| {
                let mut v = g.clone();
                v.reverse();
                v
            })
            .unwrap_or_default()
    }

    fn insert_job(&self, job: ConverterJob) {
        if let Ok(mut g) = self.jobs.write() {
            g.push(job);
            if g.len() > MAX_JOB_HISTORY {
                let drop_n = g.len() - MAX_JOB_HISTORY;
                g.drain(0..drop_n);
            }
        }
    }

    fn update_job<F>(&self, job_id: &str, f: F)
    where
        F: FnOnce(&mut ConverterJob),
    {
        if let Ok(mut g) = self.jobs.write() {
            if let Some(j) = g.iter_mut().find(|j| j.job_id == job_id) {
                f(j);
            }
        }
    }

    async fn ensure_tool_ready(
        &self,
        tool_id: &str,
        proxy_port: Option<u16>,
        progress: Arc<RwLock<ProgressState>>,
    ) -> Result<PathBuf> {
        if let Some(existing) = tool_exe_path(&self.install_dir, tool_id) {
            set_tool_runtime_state(
                &self.tool_states,
                tool_id,
                ToolRuntimeState {
                    downloading: false,
                    progress_pct: 100,
                    detail: "已就绪".to_string(),
                    error: None,
                },
            );
            return Ok(existing);
        }

        let lock = self
            .download_locks
            .read()
            .ok()
            .and_then(|g| g.get(tool_id).cloned())
            .unwrap_or_else(|| Arc::new(TokioMutex::new(())));

        let _guard = lock.lock().await;
        if let Some(existing) = tool_exe_path(&self.install_dir, tool_id) {
            set_tool_runtime_state(
                &self.tool_states,
                tool_id,
                ToolRuntimeState {
                    downloading: false,
                    progress_pct: 100,
                    detail: "已就绪".to_string(),
                    error: None,
                },
            );
            return Ok(existing);
        }

        set_tool_runtime_state(
            &self.tool_states,
            tool_id,
            ToolRuntimeState {
                downloading: true,
                progress_pct: 8,
                detail: format!("正在获取 {} 下载地址...", tool_id),
                error: None,
            },
        );

        let res = match tool_id {
            "ffmpeg" => {
                download_ffmpeg(&self.install_dir, proxy_port, &self.tool_states, &progress).await
            }
            "pandoc" => {
                download_pandoc(&self.install_dir, proxy_port, &self.tool_states, &progress).await
            }
            "pdf" => {
                download_pdf_tools(&self.install_dir, proxy_port, &self.tool_states, &progress).await
            }
            other => bail!("未知工具组件：{}", other),
        };

        match res {
            Ok(path) => {
                set_tool_runtime_state(
                    &self.tool_states,
                    tool_id,
                    ToolRuntimeState {
                        downloading: false,
                        progress_pct: 100,
                        detail: "已就绪".to_string(),
                        error: None,
                    },
                );
                let _ = set_progress(&progress, false, "转换工具已就绪", "", 100).await;
                Ok(path)
            }
            Err(e) => {
                let msg = e.to_string();
                set_tool_runtime_state(
                    &self.tool_states,
                    tool_id,
                    ToolRuntimeState {
                        downloading: false,
                        progress_pct: 0,
                        detail: format!("下载失败：{}", msg),
                        error: Some(msg.clone()),
                    },
                );
                let _ = set_progress(&progress, false, "转换工具准备失败", &msg, 0).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_convert_job(
        &self,
        job_id: String,
        paths: Vec<PathBuf>,
        target: String,
        output_dir: PathBuf,
        quality: Option<String>,
        required_tools: Vec<String>,
        proxy_port: Option<u16>,
        progress: Arc<RwLock<ProgressState>>,
    ) {
        // Phase 1: Silently provision missing tools
        let missing: Vec<String> = required_tools
            .iter()
            .filter(|t| tool_exe_path(&self.install_dir, t).is_none())
            .cloned()
            .collect();

        if !missing.is_empty() {
            for (idx, tool_id) in missing.iter().enumerate() {
                let stage = format!(
                    "首次使用，正在后台静默下载 {}（{}/{}）...",
                    tool_id,
                    idx + 1,
                    missing.len()
                );
                let pct = (5 + idx * 35 / missing.len().max(1)) as u8;
                self.update_job(&job_id, |j| {
                    j.status = "downloading_tools".to_string();
                    j.stage = stage.clone();
                    j.percent = pct;
                    j.summary = stage;
                });

                if let Err(e) = self
                    .ensure_tool_ready(tool_id, proxy_port, progress.clone())
                    .await
                {
                    let err_msg = format!("自动安装转换工具 {} 失败：{}", tool_id, e);
                    self.update_job(&job_id, |j| {
                        j.status = "error".to_string();
                        j.stage = "工具安装失败".to_string();
                        j.percent = 0;
                        j.error = Some(err_msg.clone());
                        j.summary = err_msg;
                    });
                    return;
                }
            }
        }

        // Phase 2: Execute file conversions
        let total = paths.len();
        let mut output_files: Vec<String> = Vec::new();
        let mut failed_files: Vec<String> = Vec::new();
        let mut last_err: Option<String> = None;

        for (idx, src_path) in paths.iter().enumerate() {
            let file_name = src_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("文件")
                .to_string();
            let pct_base = if missing.is_empty() { 10 } else { 45 };
            let pct = (pct_base + ((idx * (95 - pct_base)) / total.max(1))).min(95) as u8;
            let stage = format!("正在转换（{}/{}）：{}", idx + 1, total, file_name);

            self.update_job(&job_id, |j| {
                j.status = "converting".to_string();
                j.stage = stage.clone();
                j.percent = pct;
                j.completed_files = idx;
                j.summary = stage.clone();
            });
            set_progress(&progress, true, "正在进行格式转换", &stage, pct).await;

            let install_dir = self.install_dir.clone();
            let src_clone = src_path.clone();
            let out_dir_clone = output_dir.clone();
            let target_clone = target.clone();
            let qual_clone = quality.clone();

            let conv_res = tokio::task::spawn_blocking(move || {
                convert_single_file(
                    &install_dir,
                    &src_clone,
                    &target_clone,
                    &out_dir_clone,
                    qual_clone.as_deref(),
                )
            })
            .await;

            match conv_res {
                Ok(Ok(generated)) => {
                    for p in generated {
                        output_files.push(p.display().to_string());
                    }
                }
                Ok(Err(e)) => {
                    last_err = Some(format!("{}: {}", file_name, e));
                    failed_files.push(format!("{}（{}）", file_name, e));
                }
                Err(e) => {
                    last_err = Some(format!("{}: 任务执行异常 {}", file_name, e));
                    failed_files.push(file_name);
                }
            }

            let done_count = idx + 1;
            let out_snapshot = output_files.clone();
            let fail_snapshot = failed_files.clone();
            self.update_job(&job_id, |j| {
                j.completed_files = done_count;
                j.output_files = out_snapshot;
                j.failed_files = fail_snapshot;
            });
        }

        set_progress(&progress, false, "格式转换完成", "", 100).await;

        if output_files.is_empty() {
            let err_msg = last_err.unwrap_or_else(|| "未能成功输出任何转换文件".to_string());
            self.update_job(&job_id, |j| {
                j.status = "error".to_string();
                j.stage = "转换失败".to_string();
                j.percent = 0;
                j.error = Some(err_msg.clone());
                j.summary = format!("转换失败：{}", err_msg);
            });
        } else {
            let summary = if failed_files.is_empty() {
                format!(
                    "转换完成！共输出 {} 个 .{} 文件，已保存至 {}",
                    output_files.len(),
                    target,
                    output_dir.display()
                )
            } else {
                format!(
                    "部分完成：成功输出 {} 个文件，{} 个失败（{}）",
                    output_files.len(),
                    failed_files.len(),
                    failed_files.join("、")
                )
            };
            self.update_job(&job_id, |j| {
                j.status = "done".to_string();
                j.stage = "转换完成".to_string();
                j.percent = 100;
                j.summary = summary;
                j.error = if failed_files.is_empty() {
                    None
                } else {
                    last_err
                };
            });
        }
    }
}

pub fn ensure_tool_dirs(install_dir: &Path) {
    let tools_root = install_dir.join("tools");
    for sub in ["ffmpeg", "pandoc", "pdf", "cache"] {
        let _ = std::fs::create_dir_all(tools_root.join(sub));
    }
}

pub fn tool_exe_path(install_dir: &Path, tool: &str) -> Option<PathBuf> {
    let normalized = tool.trim().to_ascii_lowercase();
    let (subdir, bin_base) = match normalized.as_str() {
        "ffmpeg" => ("ffmpeg", "ffmpeg"),
        "ffprobe" => ("ffmpeg", "ffprobe"),
        "pandoc" => ("pandoc", "pandoc"),
        "pdf" | "pdftotext" => ("pdf", "pdftotext"),
        "pdftoppm" => ("pdf", "pdftoppm"),
        _ => return None,
    };

    let bin_name = exe_file_name(bin_base);
    let local = install_dir.join("tools").join(subdir).join(&bin_name);
    if is_usable_binary(&local) {
        return Some(local);
    }

    find_in_system_path(&bin_name)
}

fn exe_file_name(base: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{}.exe", base)
    } else {
        base.to_string()
    }
}

fn is_usable_binary(path: &Path) -> bool {
    path.is_file()
        && std::fs::metadata(path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
}

fn find_in_system_path(bin_name: &str) -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(bin_name);
            if is_usable_binary(&p) {
                return Some(p);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for prefix in ["/opt/homebrew/bin", "/usr/local/bin"] {
            let p = Path::new(prefix).join(bin_name);
            if is_usable_binary(&p) {
                return Some(p);
            }
        }
    }

    None
}

fn spawn_bg<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(fut);
            }
        });
    }
}

fn set_tool_runtime_state(
    map: &Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    id: &str,
    state: ToolRuntimeState,
) {
    if let Ok(mut g) = map.write() {
        g.insert(id.to_string(), state);
    }
}

fn normalize_tool_list(tools: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in tools {
        let low = t.trim().to_ascii_lowercase();
        let canonical = match low.as_str() {
            "ffmpeg" | "ffprobe" => "ffmpeg",
            "pandoc" => "pandoc",
            "pdf" | "pdftotext" | "pdftoppm" | "poppler" | "xpdf" => "pdf",
            _ => continue,
        };
        if seen.insert(canonical.to_string()) {
            out.push(canonical.to_string());
        }
    }
    out
}

fn normalize_ext(ext: &str) -> String {
    let s = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    match s.as_str() {
        "markdown" => "md".to_string(),
        "htm" => "html".to_string(),
        "tif" => "tiff".to_string(),
        _ => s,
    }
}

fn file_ext_normalized(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(normalize_ext)
        .unwrap_or_default()
}

pub fn is_supported_target_format(ext: &str) -> bool {
    let n = normalize_ext(ext);
    AUDIO_FORMATS.contains(&n.as_str())
        || VIDEO_FORMATS.contains(&n.as_str())
        || IMAGE_FORMATS.contains(&n.as_str())
        || DOCUMENT_FORMATS.contains(&n.as_str())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConversionKind {
    AudioToAudio,
    VideoToVideo,
    VideoToAudio,
    ImageToImage,
    ImageToPdf,
    PureTextMarkup,
    PandocDoc,
    DocToPdf,
    PdfToTextDoc,
    PdfToImage,
}

#[derive(Debug, Clone)]
struct ConversionPlan {
    kind: ConversionKind,
    required_tools: Vec<String>,
}

fn is_audio_ext(ext: &str) -> bool {
    AUDIO_FORMATS.contains(&ext)
}

fn is_video_only_ext(ext: &str) -> bool {
    matches!(ext, "mp4" | "mkv" | "mov" | "avi" | "webm")
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tiff" | "ico"
    )
}

fn is_plain_markup_ext(ext: &str) -> bool {
    matches!(ext, "txt" | "md" | "html")
}

fn is_rich_doc_ext(ext: &str) -> bool {
    matches!(ext, "docx" | "rtf" | "epub" | "odt")
}

fn plan_conversion_route(
    _src_path: &Path,
    src_ext: &str,
    target_ext: &str,
) -> Result<ConversionPlan> {
    if src_ext.is_empty() {
        bail!("无法识别源文件扩展名");
    }

    if src_ext == "pdf" {
        if matches!(target_ext, "txt" | "md" | "html") {
            return Ok(ConversionPlan {
                kind: ConversionKind::PdfToTextDoc,
                required_tools: vec!["pdf".into()],
            });
        }
        if target_ext == "docx" {
            return Ok(ConversionPlan {
                kind: ConversionKind::PdfToTextDoc,
                required_tools: vec!["pdf".into(), "pandoc".into()],
            });
        }
        if matches!(target_ext, "png" | "jpg" | "jpeg") {
            return Ok(ConversionPlan {
                kind: ConversionKind::PdfToImage,
                required_tools: vec!["pdf".into()],
            });
        }
        bail!("暂不支持从 PDF 转换为 .{}", target_ext);
    }

    if is_audio_ext(src_ext) && is_audio_ext(target_ext) {
        return Ok(ConversionPlan {
            kind: ConversionKind::AudioToAudio,
            required_tools: vec!["ffmpeg".into()],
        });
    }

    if is_video_only_ext(src_ext) {
        if is_audio_ext(target_ext) {
            return Ok(ConversionPlan {
                kind: ConversionKind::VideoToAudio,
                required_tools: vec!["ffmpeg".into()],
            });
        }
        if VIDEO_FORMATS.contains(&target_ext) {
            return Ok(ConversionPlan {
                kind: ConversionKind::VideoToVideo,
                required_tools: vec!["ffmpeg".into()],
            });
        }
    }

    if is_image_ext(src_ext) {
        if target_ext == "pdf" {
            let mut tools = Vec::new();
            if find_headless_browser().is_none() && !matches!(src_ext, "jpg" | "jpeg") {
                tools.push("ffmpeg".to_string());
            }
            return Ok(ConversionPlan {
                kind: ConversionKind::ImageToPdf,
                required_tools: tools,
            });
        }
        if is_image_ext(target_ext) {
            return Ok(ConversionPlan {
                kind: ConversionKind::ImageToImage,
                required_tools: vec!["ffmpeg".into()],
            });
        }
        if is_video_only_ext(target_ext) && src_ext == "gif" {
            return Ok(ConversionPlan {
                kind: ConversionKind::VideoToVideo,
                required_tools: vec!["ffmpeg".into()],
            });
        }
    }

    if target_ext == "pdf" && (is_plain_markup_ext(src_ext) || is_rich_doc_ext(src_ext)) {
        let mut tools = Vec::new();
        if is_rich_doc_ext(src_ext) {
            tools.push("pandoc".to_string());
        }
        return Ok(ConversionPlan {
            kind: ConversionKind::DocToPdf,
            required_tools: tools,
        });
    }

    if is_plain_markup_ext(src_ext) && is_plain_markup_ext(target_ext) {
        return Ok(ConversionPlan {
            kind: ConversionKind::PureTextMarkup,
            required_tools: Vec::new(),
        });
    }

    if (is_plain_markup_ext(src_ext) || is_rich_doc_ext(src_ext))
        && (is_plain_markup_ext(target_ext) || is_rich_doc_ext(target_ext))
    {
        return Ok(ConversionPlan {
            kind: ConversionKind::PandocDoc,
            required_tools: vec!["pandoc".into()],
        });
    }

    bail!("不支持从 .{} 转换为 .{}", src_ext, target_ext)
}

pub fn build_ffmpeg_args(
    src: &Path,
    dst: &Path,
    src_ext: &str,
    target_ext: &str,
    quality: Option<&str>,
) -> Vec<String> {
    let q = quality
        .unwrap_or("medium")
        .trim()
        .to_ascii_lowercase();
    let src_s = src.display().to_string();
    let dst_s = dst.display().to_string();

    let mut args = vec!["-y".to_string(), "-i".to_string(), src_s];

    if is_audio_ext(target_ext) {
        if is_video_only_ext(src_ext) {
            args.push("-vn".to_string());
        }
        match target_ext {
            "mp3" => {
                let qval = match q.as_str() {
                    "high" => "0",
                    "low" => "5",
                    _ => "2",
                };
                args.extend(["-c:a".into(), "libmp3lame".into(), "-q:a".into(), qval.into()]);
            }
            "wav" => {
                args.extend(["-c:a".into(), "pcm_s16le".into()]);
            }
            "m4a" | "aac" => {
                let br = match q.as_str() {
                    "high" => "256k",
                    "low" => "128k",
                    _ => "192k",
                };
                args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), br.into()]);
            }
            "flac" => {
                args.extend(["-c:a".into(), "flac".into()]);
            }
            "ogg" => {
                let qval = match q.as_str() {
                    "high" => "7",
                    "low" => "3",
                    _ => "5",
                };
                args.extend(["-c:a".into(), "libvorbis".into(), "-q:a".into(), qval.into()]);
            }
            "opus" => {
                let br = match q.as_str() {
                    "high" => "192k",
                    "low" => "96k",
                    _ => "128k",
                };
                args.extend(["-c:a".into(), "libopus".into(), "-b:a".into(), br.into()]);
            }
            _ => {}
        }
    } else if is_image_ext(target_ext) && !is_video_only_ext(src_ext) {
        match target_ext {
            "ico" => {
                args.extend([
                    "-vf".into(),
                    "scale='min(256,iw)':'min(256,ih)':force_original_aspect_ratio=decrease".into(),
                    "-frames:v".into(),
                    "1".into(),
                ]);
            }
            "jpg" | "jpeg" => {
                let qval = match q.as_str() {
                    "high" => "2",
                    "low" => "8",
                    _ => "3",
                };
                args.extend(["-frames:v".into(), "1".into(), "-q:v".into(), qval.into()]);
            }
            "webp" => {
                let qval = match q.as_str() {
                    "high" => "95",
                    "low" => "70",
                    _ => "86",
                };
                args.extend(["-frames:v".into(), "1".into(), "-quality".into(), qval.into()]);
            }
            _ => {
                args.extend(["-frames:v".into(), "1".into()]);
            }
        }
    } else {
        // Video output (or video -> gif)
        match target_ext {
            "gif" => {
                args.extend([
                    "-vf".into(),
                    "fps=12,scale='min(720,iw)':-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse".into(),
                ]);
            }
            "mp4" | "mov" => {
                let crf = match q.as_str() {
                    "high" => "18",
                    "low" => "27",
                    _ => "22",
                };
                args.extend([
                    "-vf".into(),
                    "scale=trunc(iw/2)*2:trunc(ih/2)*2".into(),
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    "medium".into(),
                    "-crf".into(),
                    crf.into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-c:a".into(),
                    "aac".into(),
                    "-b:a".into(),
                    "160k".into(),
                ]);
                if target_ext == "mp4" {
                    args.extend(["-movflags".into(), "+faststart".into()]);
                }
            }
            "mkv" => {
                let crf = match q.as_str() {
                    "high" => "18",
                    "low" => "27",
                    _ => "22",
                };
                args.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-crf".into(),
                    crf.into(),
                    "-c:a".into(),
                    "aac".into(),
                ]);
            }
            "avi" => {
                let qval = match q.as_str() {
                    "high" => "2",
                    "low" => "7",
                    _ => "4",
                };
                args.extend([
                    "-c:v".into(),
                    "mpeg4".into(),
                    "-q:v".into(),
                    qval.into(),
                    "-c:a".into(),
                    "libmp3lame".into(),
                    "-q:a".into(),
                    "4".into(),
                ]);
            }
            "webm" => {
                let crf = match q.as_str() {
                    "high" => "26",
                    "low" => "38",
                    _ => "32",
                };
                args.extend([
                    "-c:v".into(),
                    "libvpx-vp9".into(),
                    "-crf".into(),
                    crf.into(),
                    "-b:v".into(),
                    "0".into(),
                    "-c:a".into(),
                    "libopus".into(),
                ]);
            }
            _ => {}
        }
    }

    args.push(dst_s);
    args
}

fn convert_single_file(
    install_dir: &Path,
    src_path: &Path,
    target_ext: &str,
    output_dir: &Path,
    quality: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let src_ext = file_ext_normalized(src_path);
    let plan = plan_conversion_route(src_path, &src_ext, target_ext)?;
    let stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("converted");
    let out_name = format!("{}.{}", stem, target_ext);
    let dst_path = unique_dest_path(output_dir, &out_name);

    match plan.kind {
        ConversionKind::AudioToAudio
        | ConversionKind::VideoToVideo
        | ConversionKind::VideoToAudio
        | ConversionKind::ImageToImage => {
            let ffmpeg = tool_exe_path(install_dir, "ffmpeg")
                .ok_or_else(|| anyhow!("未找到 ffmpeg，请重试自动安装"))?;
            let args = build_ffmpeg_args(src_path, &dst_path, &src_ext, target_ext, quality);
            run_tool_command(&ffmpeg, &args, None)?;
            if !dst_path.exists() {
                bail!("ffmpeg 未生成输出文件");
            }
            Ok(vec![dst_path])
        }
        ConversionKind::PureTextMarkup => {
            if let Some(pandoc) = tool_exe_path(install_dir, "pandoc") {
                if src_ext != "txt" && target_ext != "txt" {
                    if run_pandoc_convert(&pandoc, src_path, &src_ext, &dst_path, target_ext).is_ok()
                        && dst_path.exists()
                    {
                        return Ok(vec![dst_path]);
                    }
                }
            }
            let input_text = read_text_lossy(src_path)?;
            let converted = convert_text_markup_pure_rust(&input_text, &src_ext, target_ext)?;
            std::fs::write(&dst_path, converted.as_bytes())?;
            Ok(vec![dst_path])
        }
        ConversionKind::PandocDoc => {
            let pandoc = tool_exe_path(install_dir, "pandoc")
                .ok_or_else(|| anyhow!("未找到 pandoc，请重试自动安装"))?;
            run_pandoc_convert(&pandoc, src_path, &src_ext, &dst_path, target_ext)?;
            if !dst_path.exists() {
                bail!("pandoc 未生成输出文件");
            }
            Ok(vec![dst_path])
        }
        ConversionKind::ImageToPdf => {
            convert_image_to_pdf(install_dir, src_path, &src_ext, &dst_path)?;
            Ok(vec![dst_path])
        }
        ConversionKind::DocToPdf => {
            convert_doc_to_pdf(install_dir, src_path, &src_ext, &dst_path)?;
            Ok(vec![dst_path])
        }
        ConversionKind::PdfToTextDoc => {
            convert_pdf_to_text_doc(install_dir, src_path, &dst_path, target_ext)?;
            Ok(vec![dst_path])
        }
        ConversionKind::PdfToImage => {
            convert_pdf_to_images(install_dir, src_path, output_dir, stem, target_ext)
        }
    }
}

fn run_pandoc_convert(
    pandoc: &Path,
    src_path: &Path,
    src_ext: &str,
    dst_path: &Path,
    target_ext: &str,
) -> Result<()> {
    let mut args = Vec::new();
    if src_ext == "txt" {
        // Pandoc has no `txt` reader; treat plain text as markdown with preserved line breaks
        args.extend(["-f".to_string(), "markdown+hard_line_breaks".to_string()]);
    }
    args.push(src_path.display().to_string());

    match target_ext {
        "txt" => {
            args.extend(["-t".into(), "plain".into()]);
        }
        "md" => {
            args.extend(["-t".into(), "gfm".into()]);
        }
        "html" => {
            args.extend(["-s".into(), "-t".into(), "html5".into()]);
        }
        _ => {}
    }

    args.extend(["-o".into(), dst_path.display().to_string()]);
    run_tool_command(pandoc, &args, pandoc.parent())
}

fn convert_image_to_pdf(
    install_dir: &Path,
    src_path: &Path,
    src_ext: &str,
    dst_path: &Path,
) -> Result<()> {
    let cache_dir = install_dir.join("tools").join("cache");
    let _ = std::fs::create_dir_all(&cache_dir);

    if find_headless_browser().is_some() {
        let html_path = cache_dir.join(format!("img_pdf_{}.html", rand::thread_rng().gen::<u32>()));
        let file_uri = path_to_file_uri(src_path)?;
        let html = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>@page{{margin:10mm;}}body{{margin:0;display:flex;align-items:center;justify-content:center;min-height:100vh;}}img{{max-width:100%;max-height:96vh;object-fit:contain;}}</style></head><body><img src=\"{}\" alt=\"image\"></body></html>",
            html_escape(&file_uri)
        );
        std::fs::write(&html_path, html.as_bytes())?;
        let res = render_html_to_pdf_via_browser(&cache_dir, &html_path, dst_path);
        let _ = std::fs::remove_file(&html_path);
        if res.is_ok() && dst_path.exists() {
            return Ok(());
        }
    }

    // Fallback: pure-Rust JPEG-in-PDF writer
    if matches!(src_ext, "jpg" | "jpeg") {
        let jpeg_bytes = std::fs::read(src_path)?;
        return write_jpeg_pdf(&jpeg_bytes, dst_path);
    }

    let ffmpeg = tool_exe_path(install_dir, "ffmpeg")
        .ok_or_else(|| anyhow!("系统未找到 Edge/Chrome 浏览器且未安装 ffmpeg，无法将图片转为 PDF"))?;
    let tmp_jpg = cache_dir.join(format!("img_pdf_{}.jpg", rand::thread_rng().gen::<u32>()));
    let args = build_ffmpeg_args(src_path, &tmp_jpg, src_ext, "jpg", Some("high"));
    let ff_res = run_tool_command(&ffmpeg, &args, None);
    let pdf_res = if ff_res.is_ok() && tmp_jpg.exists() {
        let jpeg_bytes = std::fs::read(&tmp_jpg)?;
        write_jpeg_pdf(&jpeg_bytes, dst_path)
    } else {
        ff_res
    };
    let _ = std::fs::remove_file(&tmp_jpg);
    pdf_res
}

fn convert_doc_to_pdf(
    install_dir: &Path,
    src_path: &Path,
    src_ext: &str,
    dst_path: &Path,
) -> Result<()> {
    let cache_dir = install_dir.join("tools").join("cache");
    let _ = std::fs::create_dir_all(&cache_dir);
    let tmp_html = cache_dir.join(format!("doc_pdf_{}.html", rand::thread_rng().gen::<u32>()));

    let mut plain_fallback = String::new();
    let html_ready = if is_rich_doc_ext(src_ext) {
        let pandoc = tool_exe_path(install_dir, "pandoc")
            .ok_or_else(|| anyhow!("转换 .{} 为 PDF 需要 Pandoc 组件", src_ext))?;
        let args = vec![
            src_path.display().to_string(),
            "-s".to_string(),
            "-t".to_string(),
            "html5".to_string(),
            "-o".to_string(),
            tmp_html.display().to_string(),
        ];
        run_tool_command(&pandoc, &args, pandoc.parent())?;
        // Also prepare plain text in case fallback PDF is ever needed
        if let Ok(raw_html) = std::fs::read_to_string(&tmp_html) {
            plain_fallback = strip_html_tags(&raw_html);
        }
        tmp_html.exists()
    } else {
        let raw_text = read_text_lossy(src_path)?;
        plain_fallback = if src_ext == "html" {
            strip_html_tags(&raw_text)
        } else {
            raw_text.clone()
        };

        let mut created_with_pandoc = false;
        if src_ext == "md" {
            if let Some(pandoc) = tool_exe_path(install_dir, "pandoc") {
                if run_pandoc_convert(&pandoc, src_path, src_ext, &tmp_html, "html").is_ok()
                    && tmp_html.exists()
                {
                    created_with_pandoc = true;
                }
            }
        }
        if !created_with_pandoc {
            let styled_html = if src_ext == "html" {
                ensure_utf8_html(&raw_text)
            } else {
                convert_text_markup_pure_rust(&raw_text, src_ext, "html")?
            };
            std::fs::write(&tmp_html, styled_html.as_bytes())?;
        }
        true
    };

    if html_ready {
        let browser_res = render_html_to_pdf_via_browser(&cache_dir, &tmp_html, dst_path);
        if browser_res.is_ok() && dst_path.exists() {
            let _ = std::fs::remove_file(&tmp_html);
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        {
            if run_macos_cupsfilter_pdf(&tmp_html, dst_path).is_ok() && dst_path.exists() {
                let _ = std::fs::remove_file(&tmp_html);
                return Ok(());
            }
        }
    }

    let _ = std::fs::remove_file(&tmp_html);
    write_minimal_text_pdf(&plain_fallback, dst_path)
}

fn convert_pdf_to_text_doc(
    install_dir: &Path,
    src_path: &Path,
    dst_path: &Path,
    target_ext: &str,
) -> Result<()> {
    let pdftotext = tool_exe_path(install_dir, "pdftotext")
        .ok_or_else(|| anyhow!("未找到 pdftotext 工具，请重试自动安装"))?;
    let cache_dir = install_dir.join("tools").join("cache");
    let _ = std::fs::create_dir_all(&cache_dir);
    let tmp_txt = cache_dir.join(format!("pdf_txt_{}.txt", rand::thread_rng().gen::<u32>()));

    let args = vec![
        "-enc".to_string(),
        "UTF-8".to_string(),
        src_path.display().to_string(),
        tmp_txt.display().to_string(),
    ];
    let res = run_tool_command(&pdftotext, &args, pdftotext.parent());
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp_txt);
        return Err(e);
    }

    let extracted = read_text_lossy(&tmp_txt).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp_txt);

    match target_ext {
        "txt" => {
            std::fs::write(dst_path, extracted.as_bytes())?;
            Ok(())
        }
        "md" | "html" => {
            let content = convert_text_markup_pure_rust(&extracted, "txt", target_ext)?;
            std::fs::write(dst_path, content.as_bytes())?;
            Ok(())
        }
        "docx" => {
            let pandoc = tool_exe_path(install_dir, "pandoc")
                .ok_or_else(|| anyhow!("PDF 转 Word (.docx) 需要 Pandoc 组件"))?;
            let tmp_md = cache_dir.join(format!("pdf_md_{}.md", rand::thread_rng().gen::<u32>()));
            let md_text = convert_text_markup_pure_rust(&extracted, "txt", "md")?;
            std::fs::write(&tmp_md, md_text.as_bytes())?;
            let p_res = run_pandoc_convert(&pandoc, &tmp_md, "md", dst_path, "docx");
            let _ = std::fs::remove_file(&tmp_md);
            p_res
        }
        _ => bail!("不支持的 PDF 文本目标格式：{}", target_ext),
    }
}

fn convert_pdf_to_images(
    install_dir: &Path,
    src_path: &Path,
    output_dir: &Path,
    stem: &str,
    target_ext: &str,
) -> Result<Vec<PathBuf>> {
    let pdftoppm = tool_exe_path(install_dir, "pdftoppm")
        .ok_or_else(|| anyhow!("未找到 pdftoppm 工具，请重试自动安装"))?;
    let cache_dir = install_dir.join("tools").join("cache");
    let work_dir = cache_dir.join(format!("pdf_img_{}", rand::thread_rng().gen::<u32>()));
    std::fs::create_dir_all(&work_dir)?;

    let flag = if target_ext == "png" { "-png" } else { "-jpeg" };
    let prefix = work_dir.join("page");
    let args = vec![
        flag.to_string(),
        "-r".to_string(),
        "150".to_string(),
        src_path.display().to_string(),
        prefix.display().to_string(),
    ];

    let cmd_res = run_tool_command(&pdftoppm, &args, pdftoppm.parent());
    if let Err(e) = cmd_res {
        let _ = std::fs::remove_dir_all(&work_dir);
        return Err(e);
    }

    let mut pages: Vec<PathBuf> = std::fs::read_dir(&work_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    pages.sort();

    if pages.is_empty() {
        let _ = std::fs::remove_dir_all(&work_dir);
        bail!("pdftoppm 未输出任何页面图片");
    }

    let out_ext = if target_ext == "png" { "png" } else { "jpg" };
    let mut moved: Vec<PathBuf> = Vec::with_capacity(pages.len());
    let single = pages.len() == 1;

    for (idx, p) in pages.into_iter().enumerate() {
        let target_name = if single {
            format!("{}.{}", stem, out_ext)
        } else {
            format!("{}_p{}.{}", stem, idx + 1, out_ext)
        };
        let dst = unique_dest_path(output_dir, &target_name);
        if std::fs::rename(&p, &dst).is_err() {
            std::fs::copy(&p, &dst)?;
        }
        moved.push(dst);
    }

    let _ = std::fs::remove_dir_all(&work_dir);
    Ok(moved)
}

fn run_tool_command(exe: &Path, args: &[String], work_dir: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    if let Some(dir) = work_dir {
        cmd.current_dir(dir);
    }
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd
        .output()
        .with_context(|| format!("无法运行转换工具 {}", exe.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let tail: String = stderr
            .lines()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" ");
        bail!(
            "{} 执行失败（退出码 {:?}）{}",
            exe.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("tool"),
            out.status.code(),
            if tail.is_empty() {
                String::new()
            } else {
                format!("：{}", tail)
            }
        );
    }
    Ok(())
}

fn find_headless_browser() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates: Vec<PathBuf> = vec![
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
            PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
        ];
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(local.join(r"Google\Chrome\Application\chrome.exe"));
        }
        return candidates.into_iter().find(|p| p.is_file());
    }

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ];
        return candidates
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for bin in ["microsoft-edge", "google-chrome", "chromium", "chromium-browser"] {
            if let Some(p) = find_in_system_path(bin) {
                return Some(p);
            }
        }
        None
    }
}

fn render_html_to_pdf_via_browser(
    cache_dir: &Path,
    html_path: &Path,
    pdf_out: &Path,
) -> Result<()> {
    let browser = find_headless_browser().ok_or_else(|| anyhow!("未找到 Edge 或 Chrome"))?;
    let user_data_dir = cache_dir.join(format!("browser_pdf_{}", rand::thread_rng().gen::<u32>()));
    std::fs::create_dir_all(&user_data_dir)?;
    let file_uri = path_to_file_uri(html_path)?;

    let mut cmd = Command::new(&browser);
    cmd.arg("--headless")
        .arg("--disable-gpu")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(format!("--user-data-dir={}", user_data_dir.display()))
        .arg(format!("--print-to-pdf={}", pdf_out.display()))
        .arg("--no-pdf-header-footer")
        .arg(&file_uri);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd.output();
    let _ = std::fs::remove_dir_all(&user_data_dir);

    let out = out.context("调用无头浏览器生成 PDF 失败")?;
    if !out.status.success() || !pdf_out.is_file() {
        bail!("无头浏览器生成 PDF 未成功");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn run_macos_cupsfilter_pdf(html_path: &Path, pdf_out: &Path) -> Result<()> {
    let out = Command::new("/usr/sbin/cupsfilter")
        .args(["-m", "application/pdf", &html_path.display().to_string()])
        .output()?;
    if out.status.success() && out.stdout.starts_with(b"%PDF") {
        std::fs::write(pdf_out, &out.stdout)?;
        return Ok(());
    }
    bail!("cupsfilter 转换 PDF 失败")
}

fn path_to_file_uri(path: &Path) -> Result<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Url::from_file_path(&abs)
        .map(|u| u.to_string())
        .map_err(|_| anyhow!("无法生成文件路径 URI: {}", abs.display()))
}

// ============================================================================
// PURE-RUST TEXT / MARKDOWN / HTML & MINIMAL PDF FALLBACKS
// ============================================================================

fn read_text_lossy(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn convert_text_markup_pure_rust(
    input: &str,
    src_ext: &str,
    target_ext: &str,
) -> Result<String> {
    let src = normalize_ext(src_ext);
    let dst = normalize_ext(target_ext);
    if src == dst {
        return Ok(input.to_string());
    }
    match (src.as_str(), dst.as_str()) {
        ("txt", "md") => Ok(txt_to_markdown(input)),
        ("txt", "html") => Ok(wrap_html_doc(&txt_to_html_body(input), "文档")),
        ("md", "txt") => Ok(markdown_to_plain_text(input)),
        ("md", "html") => Ok(wrap_html_doc(&markdown_to_html_body(input), "Markdown 文档")),
        ("html", "txt") => Ok(strip_html_tags(input)),
        ("html", "md") => Ok(html_to_markdown(input)),
        _ => bail!("纯文本引擎不支持 .{} -> .{}", src, dst),
    }
}

fn txt_to_markdown(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n");
    normalized
        .lines()
        .map(|line| line.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

fn txt_to_html_body(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n");
    let mut out = String::new();
    for para in normalized.split("\n\n") {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lines = trimmed
            .lines()
            .map(html_escape)
            .collect::<Vec<_>>()
            .join("<br>\n");
        out.push_str("<p>");
        out.push_str(&lines);
        out.push_str("</p>\n");
    }
    if out.is_empty() {
        "<p></p>\n".to_string()
    } else {
        out
    }
}

fn markdown_to_html_body(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n");
    let mut out = String::new();
    let mut in_code = false;
    let mut in_ul = false;
    let mut in_ol = false;

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim_end();
        if trimmed.trim_start().starts_with("```") {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            if in_code {
                out.push_str("</code></pre>\n");
                in_code = false;
            } else {
                out.push_str("<pre><code>");
                in_code = true;
            }
            continue;
        }
        if in_code {
            out.push_str(&html_escape(raw_line));
            out.push('\n');
            continue;
        }

        let t = trimmed.trim();
        if t.is_empty() {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            continue;
        }

        if let Some(h) = parse_md_heading(t) {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            out.push_str(&format!("<h{}>{}</h{}>\n", h.0, render_md_inline(h.1), h.0));
        } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            if !in_ul {
                out.push_str("<ul>\n");
                in_ul = true;
            }
            out.push_str(&format!("<li>{}</li>\n", render_md_inline(item)));
        } else if let Some(item) = strip_ordered_prefix(t) {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if !in_ol {
                out.push_str("<ol>\n");
                in_ol = true;
            }
            out.push_str(&format!("<li>{}</li>\n", render_md_inline(item)));
        } else if let Some(quote) = t.strip_prefix("> ") {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            out.push_str(&format!("<blockquote>{}</blockquote>\n", render_md_inline(quote)));
        } else if t == "---" || t == "***" {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            out.push_str("<hr>\n");
        } else {
            if in_ul {
                out.push_str("</ul>\n");
                in_ul = false;
            }
            if in_ol {
                out.push_str("</ol>\n");
                in_ol = false;
            }
            out.push_str(&format!("<p>{}</p>\n", render_md_inline(t)));
        }
    }

    if in_code {
        out.push_str("</code></pre>\n");
    }
    if in_ul {
        out.push_str("</ul>\n");
    }
    if in_ol {
        out.push_str("</ol>\n");
    }
    out
}

fn parse_md_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') {
            return Some((hashes, rest.trim()));
        }
    }
    None
}

fn strip_ordered_prefix(line: &str) -> Option<&str> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && line[digits..].starts_with(". ") {
        Some(line[digits + 2..].trim())
    } else {
        None
    }
}

fn render_md_inline(text: &str) -> String {
    let mut s = html_escape(text);
    // Bold **...**
    if let Ok(re_bold) = regex::Regex::new(r"\*\*(.+?)\*\*") {
        s = re_bold.replace_all(&s, "<strong>$1</strong>").into_owned();
    }
    // Inline code `...`
    if let Ok(re_code) = regex::Regex::new(r"`([^`]+)`") {
        s = re_code.replace_all(&s, "<code>$1</code>").into_owned();
    }
    // Links [text](url)
    if let Ok(re_link) = regex::Regex::new(r"\[([^\]]+)\]\(([^)]+)\)") {
        s = re_link.replace_all(&s, "<a href=\"$2\">$1</a>").into_owned();
    }
    s
}

fn markdown_to_plain_text(input: &str) -> String {
    let mut lines_out = Vec::new();
    for line in input.replace("\r\n", "\n").lines() {
        let t = line.trim();
        if t.starts_with("```") {
            continue;
        }
        let cleaned = t
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim()
            .replace("**", "")
            .replace("__", "")
            .replace('`', "");
        lines_out.push(cleaned);
    }
    lines_out.join("\n")
}

fn html_to_markdown(input: &str) -> String {
    let mut s = input.replace("\r\n", "\n");
    for (open, close, prefix) in [
        ("<h1", "</h1>", "\n# "),
        ("<h2", "</h2>", "\n## "),
        ("<h3", "</h3>", "\n### "),
        ("<h4", "</h4>", "\n#### "),
        ("<li", "</li>", "\n- "),
        ("<blockquote", "</blockquote>", "\n> "),
    ] {
        if let Ok(re) = regex::Regex::new(&format!(r"(?is){open}[^>]*>(.*?){close}")) {
            s = re
                .replace_all(&s, |caps: &regex::Captures| {
                    format!("{}{}\n", prefix, strip_html_tags(&caps[1]).trim())
                })
                .into_owned();
        }
    }
    if let Ok(re_p) = regex::Regex::new(r"(?is)<p[^>]*>(.*?)</p>") {
        s = re_p
            .replace_all(&s, |caps: &regex::Captures| {
                format!("\n{}\n", strip_html_tags(&caps[1]).trim())
            })
            .into_owned();
    }
    if let Ok(re_br) = regex::Regex::new(r"(?is)<br\s*/?>") {
        s = re_br.replace_all(&s, "\n").into_owned();
    }
    let plain = strip_html_tags(&s);
    plain
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn strip_html_tags(input: &str) -> String {
    let mut s = input.to_string();
    if let Ok(re_ignore) = regex::Regex::new(r"(?is)<(script|style)[^>]*>.*?</(script|style)>") {
        s = re_ignore.replace_all(&s, "").into_owned();
    }
    if let Ok(re_block) = regex::Regex::new(r"(?is)</(p|div|li|h[1-6]|tr|blockquote)>|<br\s*/?>") {
        s = re_block.replace_all(&s, "\n").into_owned();
    }
    if let Ok(re_tags) = regex::Regex::new(r"(?is)<[^>]+>") {
        s = re_tags.replace_all(&s, "").into_owned();
    }
    let decoded = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    decoded
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn wrap_html_doc(body: &str, title: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n<style>@page{{margin:18mm;}}body{{font-family:\"Microsoft YaHei\",\"PingFang SC\",\"Noto Sans CJK SC\",sans-serif;font-size:14px;line-height:1.7;color:#1b1d21;max-width:780px;margin:24px auto;padding:0 16px;}}h1,h2,h3,h4{{color:#111317;margin:1.1em 0 .45em;}}pre{{background:#f4f5f7;padding:12px;border-radius:8px;overflow:auto;}}code{{font-family:Consolas,monospace;background:#f4f5f7;padding:1px 4px;border-radius:4px;}}blockquote{{border-left:3px solid #cbd5e1;margin:8px 0;padding:4px 12px;color:#475569;}}</style>\n</head>\n<body>\n{}\n</body>\n</html>\n",
        html_escape(title),
        body
    )
}

fn ensure_utf8_html(raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("charset=") {
        raw.to_string()
    } else if let Some(pos) = low.find("<head>") {
        let mut out = String::with_capacity(raw.len() + 32);
        out.push_str(&raw[..pos + 6]);
        out.push_str("<meta charset=\"utf-8\">");
        out.push_str(&raw[pos + 6..]);
        out
    } else {
        wrap_html_doc(raw, "HTML 文档")
    }
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn write_minimal_text_pdf(text: &str, out_path: &Path) -> Result<()> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut wrapped_lines: Vec<String> = Vec::new();
    for raw_line in text.replace("\r\n", "\n").lines() {
        let sanitized = sanitize_pdf_ascii(raw_line);
        if sanitized.is_empty() {
            wrapped_lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for ch in sanitized.chars() {
            cur.push(ch);
            if cur.len() >= 84 {
                wrapped_lines.push(cur);
                cur = String::new();
            }
        }
        if !cur.is_empty() {
            wrapped_lines.push(cur);
        }
    }
    if wrapped_lines.is_empty() {
        wrapped_lines.push("(Empty Document)".to_string());
    }

    let lines_per_page = 46usize;
    let page_chunks: Vec<&[String]> = wrapped_lines.chunks(lines_per_page).collect();
    let page_count = page_chunks.len();

    // Objects:
    // 1 = Catalog
    // 2 = Pages
    // 3 = Font (Helvetica)
    // 4..4+page_count-1 = Page objects
    // 4+page_count..4+2*page_count-1 = Content stream objects
    let first_page_id = 4usize;
    let first_content_id = 4 + page_count;
    let total_objects = 3 + page_count * 2;

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = vec![0; total_objects + 1];

    // Obj 1: Catalog
    offsets[1] = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Obj 2: Pages
    offsets[2] = pdf.len();
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", first_page_id + i))
        .collect();
    pdf.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {} ] /Count {} >>\nendobj\n",
            kids.join(" "),
            page_count
        )
        .as_bytes(),
    );

    // Obj 3: Font
    offsets[3] = pdf.len();
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    // Page objects
    for i in 0..page_count {
        let obj_id = first_page_id + i;
        let content_id = first_content_id + i;
        offsets[obj_id] = pdf.len();
        pdf.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>\nendobj\n",
                obj_id, content_id
            )
            .as_bytes(),
        );
    }

    // Content streams
    for (i, chunk) in page_chunks.iter().enumerate() {
        let obj_id = first_content_id + i;
        let mut stream = String::from("BT\n/F1 11 Tf\n48 790 Td\n15 TL\n");
        for (line_idx, line) in chunk.iter().enumerate() {
            if line_idx > 0 {
                stream.push_str("T*\n");
            }
            stream.push('(');
            stream.push_str(&escape_pdf_literal(line));
            stream.push_str(") Tj\n");
        }
        stream.push_str("ET\n");
        offsets[obj_id] = pdf.len();
        pdf.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                obj_id,
                stream.len(),
                stream
            )
            .as_bytes(),
        );
    }

    let xref_offset = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", total_objects + 1).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{:010} 00000 n \n", offset).as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            total_objects + 1,
            xref_offset
        )
        .as_bytes(),
    );

    std::fs::write(out_path, pdf)?;
    Ok(())
}

pub fn write_jpeg_pdf(jpeg_bytes: &[u8], out_path: &Path) -> Result<()> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        bail!("无效的 JPEG 图片数据");
    }
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let (w, h, components) = parse_jpeg_dimensions(jpeg_bytes).unwrap_or((800, 600, 3));
    let color_space = if components == 1 {
        "/DeviceGray"
    } else {
        "/DeviceRGB"
    };

    let page_w = w.max(1) as f64;
    let page_h = h.max(1) as f64;

    let mut pdf: Vec<u8> = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = [0usize; 6];

    offsets[1] = pdf.len();
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets[2] = pdf.len();
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [ 3 0 R ] /Count 1 >>\nendobj\n");

    offsets[3] = pdf.len();
    pdf.extend_from_slice(
        format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
            page_w, page_h
        )
        .as_bytes(),
    );

    offsets[4] = pdf.len();
    pdf.extend_from_slice(
        format!(
            "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
            w,
            h,
            color_space,
            jpeg_bytes.len()
        )
        .as_bytes(),
    );
    pdf.extend_from_slice(jpeg_bytes);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    let content = format!("q\n{:.2} 0 0 {:.2} 0 0 cm\n/Im0 Do\nQ\n", page_w, page_h);
    offsets[5] = pdf.len();
    pdf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            content.len(),
            content
        )
        .as_bytes(),
    );

    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 6\n");
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{:010} 00000 n \n", offset).as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            xref_offset
        )
        .as_bytes(),
    );

    std::fs::write(out_path, pdf)?;
    Ok(())
}

fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32, u8)> {
    let mut i = 2usize;
    while i + 3 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 || marker == 0x00 {
            i += 2;
            continue;
        }
        if i + 4 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if seg_len < 2 || i + 2 + seg_len > data.len() {
            break;
        }
        if matches!(
            marker,
            0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
        ) && seg_len >= 8
        {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            let comps = data[i + 9];
            return Some((w, h, comps));
        }
        i += 2 + seg_len;
    }
    None
}

fn sanitize_pdf_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else if c == '\t' {
                ' '
            } else {
                '?'
            }
        })
        .collect()
}

fn escape_pdf_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(c),
        }
    }
    out
}

fn unique_dest_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    for idx in 1..1000 {
        let next_name = if ext.is_empty() {
            format!("{}_{}", stem, idx)
        } else {
            format!("{}_{}.{}", stem, idx, ext)
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{}_{}", rand::random::<u32>(), file_name))
}

// ============================================================================
// SILENT BACKGROUND TOOL PROVISIONING (WINDOWS x64/ARM64 & macOS arm64/x64)
// ============================================================================

fn build_http_client(proxy_port: Option<u16>, timeout_secs: u64) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent("Easy2AGY/3.0")
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::limited(8));
    if let Some(port) = proxy_port {
        builder = builder.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", port))?);
    } else {
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

fn candidate_download_urls(raw_url: &str, use_proxy: bool) -> Vec<String> {
    let is_github = raw_url.contains("github.com/")
        || raw_url.contains("githubusercontent.com/");
    if !is_github || use_proxy {
        return vec![raw_url.to_string()];
    }
    GITHUB_MIRRORS
        .iter()
        .map(|m| format!("{}{}", m, raw_url))
        .collect()
}

async fn download_with_proxy_then_direct(
    raw_urls: &[String],
    dest_file: &Path,
    proxy_port: Option<u16>,
    tool_id: &str,
    tool_states: &Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    progress: &Arc<RwLock<ProgressState>>,
    stage: &str,
) -> Result<()> {
    let mut attempts: Vec<Option<u16>> = Vec::new();
    if let Some(p) = proxy_port {
        attempts.push(Some(p));
    }
    attempts.push(None);

    let mut last_err = anyhow!("未找到可用下载地址");
    for port_opt in attempts {
        let Ok(client) = build_http_client(port_opt, 300) else {
            continue;
        };
        for raw in raw_urls {
            for url in candidate_download_urls(raw, port_opt.is_some()) {
                set_tool_runtime_state(
                    tool_states,
                    tool_id,
                    ToolRuntimeState {
                        downloading: true,
                        progress_pct: 22,
                        detail: format!("正在静默下载 {}...", tool_id),
                        error: None,
                    },
                );
                let _ = std::fs::remove_file(dest_file);
                match stream_download_to_file(&client, &url, dest_file, progress, stage, 15, 85).await
                {
                    Ok(bytes) if bytes > 1024 => return Ok(()),
                    Ok(_) => {
                        let _ = std::fs::remove_file(dest_file);
                        last_err = anyhow!("下载文件过小，可能被拦截");
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(dest_file);
                        last_err = e;
                    }
                }
            }
        }
    }
    Err(last_err)
}

async fn query_github_release_asset_urls<F>(
    repo: &str,
    proxy_port: Option<u16>,
    matcher: F,
) -> Vec<String>
where
    F: Fn(&str) -> bool,
{
    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let mut ports: Vec<Option<u16>> = Vec::new();
    if let Some(p) = proxy_port {
        ports.push(Some(p));
    }
    ports.push(None);

    for port_opt in ports {
        let Ok(client) = build_http_client(port_opt, 15) else {
            continue;
        };
        if let Ok(resp) = client.get(&api_url).send().await {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(assets) = json.get("assets").and_then(|v| v.as_array()) {
                        let mut matched = Vec::new();
                        for a in assets {
                            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let dl = a
                                .get("browser_download_url")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !dl.is_empty() && matcher(name) {
                                matched.push(dl.to_string());
                            }
                        }
                        if !matched.is_empty() {
                            return matched;
                        }
                    }
                }
            }
        }
    }
    Vec::new()
}

async fn download_ffmpeg(
    install_dir: &Path,
    proxy_port: Option<u16>,
    tool_states: &Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    progress: &Arc<RwLock<ProgressState>>,
) -> Result<PathBuf> {
    let cache_dir = install_dir.join("tools").join("cache");
    let dest_dir = install_dir.join("tools").join("ffmpeg");
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::create_dir_all(&dest_dir)?;

    let mut candidate_urls: Vec<String> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if cfg!(target_arch = "aarch64") {
            let mut arm_assets = query_github_release_asset_urls("BtbN/FFmpeg-Builds", proxy_port, |name| {
                let low = name.to_ascii_lowercase();
                low.ends_with(".zip") && !low.contains("shared") && low.contains("winarm64") && low.contains("gpl")
            })
            .await;
            candidate_urls.append(&mut arm_assets);
            candidate_urls.push(
                "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-winarm64-gpl.zip"
                    .to_string(),
            );
        }

        let mut win64_assets = query_github_release_asset_urls("BtbN/FFmpeg-Builds", proxy_port, |name| {
            let low = name.to_ascii_lowercase();
            low.ends_with(".zip")
                && !low.contains("shared")
                && low.contains("win64")
                && low.contains("gpl")
                && !low.contains("lgpl")
        })
        .await;
        candidate_urls.append(&mut win64_assets);
        candidate_urls.push(
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"
                .to_string(),
        );
        candidate_urls.push("https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        if cfg!(target_arch = "aarch64") {
            candidate_urls.push(
                "https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/release/ffmpeg.zip"
                    .to_string(),
            );
        } else {
            candidate_urls.push(
                "https://ffmpeg.martin-riedl.de/redirect/latest/macos/amd64/release/ffmpeg.zip"
                    .to_string(),
            );
            candidate_urls.push("https://evermeet.cx/ffmpeg/getrelease/zip".to_string());
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidate_urls.push(
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz"
                .to_string(),
        );
    }

    let archive = cache_dir.join(format!("ffmpeg_dl_{}.zip.part", rand::thread_rng().gen::<u32>()));
    let dl_res = download_with_proxy_then_direct(
        &candidate_urls,
        &archive,
        proxy_port,
        "ffmpeg",
        tool_states,
        progress,
        "正在后台静默下载 FFmpeg 转换引擎",
    )
    .await;

    if let Err(e) = dl_res {
        let _ = std::fs::remove_file(&archive);
        return Err(e);
    }

    set_tool_runtime_state(
        tool_states,
        "ffmpeg",
        ToolRuntimeState {
            downloading: true,
            progress_pct: 90,
            detail: "正在解压 FFmpeg...".to_string(),
            error: None,
        },
    );

    let ffmpeg_bin = exe_file_name("ffmpeg");
    let ffprobe_bin = exe_file_name("ffprobe");
    let extract_res = extract_zip_matching_files(&archive, &dest_dir, |entry_name| {
        let fname = Path::new(entry_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        fname.eq_ignore_ascii_case(&ffmpeg_bin) || fname.eq_ignore_ascii_case(&ffprobe_bin)
    });
    let _ = std::fs::remove_file(&archive);
    extract_res?;

    let target = dest_dir.join(&ffmpeg_bin);
    if !is_usable_binary(&target) {
        bail!("压缩包中未包含有效 ffmpeg 可执行文件");
    }
    Ok(target)
}

async fn download_pandoc(
    install_dir: &Path,
    proxy_port: Option<u16>,
    tool_states: &Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    progress: &Arc<RwLock<ProgressState>>,
) -> Result<PathBuf> {
    let cache_dir = install_dir.join("tools").join("cache");
    let dest_dir = install_dir.join("tools").join("pandoc");
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::create_dir_all(&dest_dir)?;

    let mut candidate_urls = query_github_release_asset_urls("jgm/pandoc", proxy_port, |name| {
        let low = name.to_ascii_lowercase();
        if !low.ends_with(".zip") {
            return false;
        }
        if cfg!(target_os = "macos") {
            if cfg!(target_arch = "aarch64") {
                low.contains("arm64-macos")
            } else {
                low.contains("x86_64-macos")
            }
        } else {
            low.contains("windows-x86_64")
        }
    })
    .await;

    let fallback_ver = "3.6.4";
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            candidate_urls.push(format!(
                "https://github.com/jgm/pandoc/releases/download/{ver}/pandoc-{ver}-arm64-macOS.zip",
                ver = fallback_ver
            ));
        } else {
            candidate_urls.push(format!(
                "https://github.com/jgm/pandoc/releases/download/{ver}/pandoc-{ver}-x86_64-macOS.zip",
                ver = fallback_ver
            ));
        }
    } else {
        candidate_urls.push(format!(
            "https://github.com/jgm/pandoc/releases/download/{ver}/pandoc-{ver}-windows-x86_64.zip",
            ver = fallback_ver
        ));
    }

    let archive = cache_dir.join(format!("pandoc_dl_{}.zip.part", rand::thread_rng().gen::<u32>()));
    let dl_res = download_with_proxy_then_direct(
        &candidate_urls,
        &archive,
        proxy_port,
        "pandoc",
        tool_states,
        progress,
        "正在后台静默下载 Pandoc 文档引擎",
    )
    .await;

    if let Err(e) = dl_res {
        let _ = std::fs::remove_file(&archive);
        return Err(e);
    }

    set_tool_runtime_state(
        tool_states,
        "pandoc",
        ToolRuntimeState {
            downloading: true,
            progress_pct: 90,
            detail: "正在解压 Pandoc...".to_string(),
            error: None,
        },
    );

    let pandoc_bin = exe_file_name("pandoc");
    let extract_res = extract_zip_matching_files(&archive, &dest_dir, |entry_name| {
        let fname = Path::new(entry_name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        fname.eq_ignore_ascii_case(&pandoc_bin)
    });
    let _ = std::fs::remove_file(&archive);
    extract_res?;

    let target = dest_dir.join(&pandoc_bin);
    if !is_usable_binary(&target) {
        bail!("压缩包中未包含有效 pandoc 可执行文件");
    }
    Ok(target)
}

async fn download_pdf_tools(
    install_dir: &Path,
    proxy_port: Option<u16>,
    tool_states: &Arc<StdRwLock<HashMap<String, ToolRuntimeState>>>,
    progress: &Arc<RwLock<ProgressState>>,
) -> Result<PathBuf> {
    let cache_dir = install_dir.join("tools").join("cache");
    let dest_dir = install_dir.join("tools").join("pdf");
    std::fs::create_dir_all(&cache_dir)?;
    std::fs::create_dir_all(&dest_dir)?;

    #[cfg(target_os = "windows")]
    {
        let mut candidate_urls = query_github_release_asset_urls(
            "oschwartz10612/poppler-windows",
            proxy_port,
            |name| {
                let low = name.to_ascii_lowercase();
                low.starts_with("release-") && low.ends_with(".zip")
            },
        )
        .await;
        candidate_urls.push(
            "https://github.com/oschwartz10612/poppler-windows/releases/download/v24.08.0-0/Release-24.08.0-0.zip"
                .to_string(),
        );
        candidate_urls.push("https://dl.xpdfreader.com/xpdf-tools-win-4.05.zip".to_string());

        let archive =
            cache_dir.join(format!("pdf_dl_{}.zip.part", rand::thread_rng().gen::<u32>()));
        let dl_res = download_with_proxy_then_direct(
            &candidate_urls,
            &archive,
            proxy_port,
            "pdf",
            tool_states,
            progress,
            "正在后台静默下载 PDF 处理引擎",
        )
        .await;

        if let Err(e) = dl_res {
            let _ = std::fs::remove_file(&archive);
            return Err(e);
        }

        set_tool_runtime_state(
            tool_states,
            "pdf",
            ToolRuntimeState {
                downloading: true,
                progress_pct: 90,
                detail: "正在解压 PDF 工具及依赖库...".to_string(),
                error: None,
            },
        );

        let extract_res = extract_zip_matching_files(&archive, &dest_dir, |entry_name| {
            let norm = entry_name.replace('\\', "/").to_ascii_lowercase();
            // Avoid 32-bit binaries when xpdf fallback contains both bin32 and bin64
            if norm.contains("/bin32/") {
                return false;
            }
            let fname = Path::new(&norm)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            fname == "pdftotext.exe" || fname == "pdftoppm.exe" || fname.ends_with(".dll")
        });
        let _ = std::fs::remove_file(&archive);
        extract_res?;

        let target = dest_dir.join("pdftotext.exe");
        if !is_usable_binary(&target) {
            bail!("压缩包中未包含 pdftotext.exe");
        }
        return Ok(target);
    }

    #[cfg(target_os = "macos")]
    {
        let candidate_urls = vec!["https://dl.xpdfreader.com/xpdf-tools-mac-4.05.tar.gz".to_string()];
        let archive = cache_dir.join(format!(
            "pdf_dl_{}.tar.gz.part",
            rand::thread_rng().gen::<u32>()
        ));
        let dl_res = download_with_proxy_then_direct(
            &candidate_urls,
            &archive,
            proxy_port,
            "pdf",
            tool_states,
            progress,
            "正在后台静默下载 PDF 处理引擎",
        )
        .await;

        if let Err(e) = dl_res {
            let _ = std::fs::remove_file(&archive);
            return Err(e);
        }

        let unpack_dir = cache_dir.join(format!("pdf_unpack_{}", rand::thread_rng().gen::<u32>()));
        std::fs::create_dir_all(&unpack_dir)?;
        let status = Command::new("tar")
            .args([
                "-xzf",
                &archive.display().to_string(),
                "-C",
                &unpack_dir.display().to_string(),
            ])
            .status()?;
        let _ = std::fs::remove_file(&archive);

        if !status.success() {
            let _ = std::fs::remove_dir_all(&unpack_dir);
            bail!("解压 macOS PDF 工具包失败");
        }

        collect_macos_pdf_binaries(&unpack_dir, &dest_dir)?;
        let _ = std::fs::remove_dir_all(&unpack_dir);

        let target = dest_dir.join("pdftotext");
        if !is_usable_binary(&target) {
            bail!("解压后未找到 pdftotext");
        }
        return Ok(target);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = (proxy_port, tool_states, progress);
        bail!("Linux 平台请通过系统包管理器安装 poppler-utils")
    }
}

#[cfg(target_os = "macos")]
fn collect_macos_pdf_binaries(src_dir: &Path, dest_dir: &Path) -> Result<()> {
    let mut stack = vec![src_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname == "pdftotext" || fname == "pdftoppm" || fname.ends_with(".dylib") {
                let dst = dest_dir.join(fname);
                if std::fs::copy(&p, &dst).is_ok() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755));
                }
            }
        }
    }
    Ok(())
}

fn extract_zip_matching_files<F>(
    zip_path: &Path,
    dest_dir: &Path,
    matcher: F,
) -> Result<Vec<PathBuf>>
where
    F: Fn(&str) -> bool,
{
    let file = std::fs::File::open(zip_path).context("无法打开下载的压缩包")?;
    let mut archive = zip::ZipArchive::new(file).context("下载的压缩包损坏或格式异常")?;
    std::fs::create_dir_all(dest_dir)?;

    let mut extracted = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let entry_name = entry.name().to_string();
        if !matcher(&entry_name) {
            continue;
        }
        let Some(fname) = Path::new(&entry_name)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let target = dest_dir.join(fname);
        let tmp = dest_dir.join(format!("{}.part", fname));
        {
            let mut out = std::fs::File::create(&tmp)?;
            std::io::copy(&mut entry, &mut out)?;
        }
        if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        std::fs::rename(&tmp, &target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
        }
        extracted.push(target);
    }

    if extracted.is_empty() {
        bail!("压缩包中未匹配到所需工具文件");
    }
    Ok(extracted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("e2agy_conv_{}_{}", tag, rand::random::<u32>()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn ensure_tool_dirs_creates_all_reserved_subdirs() {
        let root = temp_test_dir("dirs");
        ensure_tool_dirs(&root);
        assert!(root.join("tools").join("ffmpeg").is_dir());
        assert!(root.join("tools").join("pandoc").is_dir());
        assert!(root.join("tools").join("pdf").is_dir());
        assert!(root.join("tools").join("cache").is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pure_rust_txt_md_html_roundtrip_works() {
        let md = "# Title\n\n- Item A\n- Item **B**\n\nNormal `code` line\n";
        let html = convert_text_markup_pure_rust(md, "md", "html").unwrap();
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<li>Item A</li>"));
        assert!(html.contains("<strong>B</strong>"));
        assert!(html.contains("<code>code</code>"));

        let back_md = convert_text_markup_pure_rust(&html, "html", "md").unwrap();
        assert!(back_md.contains("# Title"));
        assert!(back_md.contains("- Item A"));

        let plain = convert_text_markup_pure_rust(md, "md", "txt").unwrap();
        assert!(plain.contains("Title"));
        assert!(plain.contains("Item A"));

        let md_from_txt = convert_text_markup_pure_rust("hello\r\nworld", "txt", "md").unwrap();
        assert_eq!(md_from_txt, "hello\nworld");
    }

    #[test]
    fn write_minimal_text_pdf_has_valid_header_and_eof() {
        let root = temp_test_dir("pdf");
        let pdf_path = root.join("sample.pdf");
        write_minimal_text_pdf("Hello Easy2AGY\nLine 2 (test)", &pdf_path).unwrap();
        let bytes = std::fs::read(&pdf_path).unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        let tail = String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(32)..]);
        assert!(tail.contains("%%EOF"));
        assert!(String::from_utf8_lossy(&bytes).contains("Hello Easy2AGY"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_jpeg_pdf_embeds_dct_and_valid_eof() {
        let root = temp_test_dir("jpgpdf");
        let pdf_path = root.join("img.pdf");
        // Minimal SOI + SOF0 (10x20, 3 components) + EOI
        let fake_jpg: Vec<u8> = vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x14, 0x00, 0x0A, 0x03, 0x01, 0x11,
            0x00, 0xFF, 0xD9,
        ];
        write_jpeg_pdf(&fake_jpg, &pdf_path).unwrap();
        let bytes = std::fs::read(&pdf_path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(text.contains("/Width 10 /Height 20"));
        assert!(text.contains("/Filter /DCTDecode"));
        assert!(text.trim_end().ends_with("%%EOF"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ico_conversion_args_include_256px_scale_clamp() {
        let args = build_ffmpeg_args(
            Path::new("input.png"),
            Path::new("output.ico"),
            "png",
            "ico",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("min(256,iw)"));
        assert!(joined.contains("min(256,ih)"));
        assert!(joined.contains("force_original_aspect_ratio=decrease"));
        assert!(joined.contains("-frames:v 1"));
    }

    #[test]
    fn gif_to_mp4_args_include_even_dimension_scale_filter() {
        let args = build_ffmpeg_args(
            Path::new("anim.gif"),
            Path::new("anim.mp4"),
            "gif",
            "mp4",
            None,
        );
        let joined = args.join(" ");
        assert!(joined.contains("-vf scale=trunc(iw/2)*2:trunc(ih/2)*2"));
        assert!(joined.contains("-c:v libx264"));
        assert!(joined.contains("-pix_fmt yuv420p"));
        assert!(joined.contains("-movflags +faststart"));
    }

    #[test]
    fn invalid_format_and_empty_paths_are_rejected() {
        let root = temp_test_dir("reject");
        let mgr = ConverterManager::new(root.clone());
        let prog = Arc::new(RwLock::new(ProgressState::default()));

        let src_mp3 = root.join("song.mp3");
        std::fs::write(&src_mp3, b"fake").unwrap();

        let err1 = mgr
            .enqueue_convert(
                vec![src_mp3.clone()],
                "docx".into(),
                root.join("out"),
                None,
                None,
                prog.clone(),
            )
            .unwrap_err();
        assert!(err1.to_string().contains("无法转换"));

        let err2 = mgr
            .enqueue_convert(
                vec![src_mp3],
                "unknownfmt".into(),
                root.join("out"),
                None,
                None,
                prog.clone(),
            )
            .unwrap_err();
        assert!(err2.to_string().contains("暂不支持"));

        let err3 = mgr
            .enqueue_convert(
                vec![root.join("missing.txt")],
                "html".into(),
                root.join("out"),
                None,
                None,
                prog,
            )
            .unwrap_err();
        assert!(err3.to_string().contains("有效文件"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enqueue_convert_pure_rust_tracks_job_to_done() {
        let root = temp_test_dir("job");
        let out_dir = root.join("out");
        let src = root.join("note.md");
        std::fs::write(&src, "# Hello\n\nBody text").unwrap();

        let mgr = ConverterManager::new(root.clone());
        let prog = Arc::new(RwLock::new(ProgressState::default()));

        let job = mgr
            .enqueue_convert(
                vec![src],
                "html".into(),
                out_dir.clone(),
                None,
                None,
                prog,
            )
            .unwrap();
        assert!(!job.job_id.is_empty());

        // Poll in-memory job state until background task completes
        let mut finished = None;
        for _ in 0..200 {
            if let Some(j) = mgr.get_job(&job.job_id) {
                if j.status == "done" || j.status == "error" {
                    finished = Some(j);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let done_job = finished.expect("job should finish quickly");
        assert_eq!(done_job.status, "done", "job error: {:?}", done_job.error);
        assert_eq!(done_job.completed_files, 1);
        assert_eq!(done_job.output_files.len(), 1);
        let out_file = PathBuf::from(&done_job.output_files[0]);
        assert!(out_file.is_file());
        let html = std::fs::read_to_string(&out_file).unwrap();
        assert!(html.contains("Hello</h1>"));

        let list = mgr.list_jobs();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].job_id, job.job_id);

        let _ = std::fs::remove_dir_all(&root);
    }
}
