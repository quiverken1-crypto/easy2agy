use crate::config::normalize_github_repo;
use crate::mihomo::{set_progress, stream_download_to_file, ProgressState};
use crate::APP_VERSION;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const GITHUB_MIRRORS: &[&str] = &[
    "",
    "https://ghfast.top/",
    "https://gh-proxy.com/",
];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppUpdateInfo {
    pub current_version: String,
    pub github_repo: Option<String>,
    pub update_available: bool,
    pub latest_tag: Option<String>,
    pub release_name: Option<String>,
    pub release_notes: Option<String>,
    pub html_url: Option<String>,
    pub published_at: Option<String>,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    pub sha256_url: Option<String>,
    pub is_prerelease: bool,
    pub last_checked: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Remove any leftover `Easy2AGY.exe.old` binary from a previous atomic self-update.
pub fn cleanup_old_update_artifacts(current_exe: &Path) {
    let old = old_backup_path(current_exe);
    if old.exists() {
        let _ = std::fs::remove_file(&old);
    }
}

fn old_backup_path(current_exe: &Path) -> PathBuf {
    let mut name = current_exe.as_os_str().to_os_string();
    name.push(".old");
    PathBuf::from(name)
}

/// Compare version strings including optional prerelease suffixes (`3.0.0-beta.1` < `3.0.0-beta.2` < `3.0.0`).
/// Returns `-1` if `a < b`, `0` if equal, `1` if `a > b`.
pub fn compare_app_version(a: &str, b: &str) -> i32 {
    let (a_core, a_pre) = split_version(a);
    let (b_core, b_pre) = split_version(b);

    for i in 0..3 {
        let va = a_core[i];
        let vb = b_core[i];
        if va < vb {
            return -1;
        }
        if va > vb {
            return 1;
        }
    }

    match (a_pre, b_pre) {
        (None, None) => 0,
        (Some(_), None) => -1, // prerelease < stable of same major.minor.patch
        (None, Some(_)) => 1,
        (Some(pa), Some(pb)) => compare_prerelease(&pa, &pb),
    }
}

fn split_version(raw: &str) -> ([u32; 3], Option<String>) {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let (main_part, pre_part) = match s.split_once('-') {
        Some((m, p)) => (m, Some(p.trim().to_ascii_lowercase())),
        None => (s, None),
    };
    let mut nums = [0u32; 3];
    for (idx, seg) in main_part.split('.').take(3).enumerate() {
        nums[idx] = seg
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap_or(0);
    }
    (nums, pre_part)
}

fn compare_prerelease(a: &str, b: &str) -> i32 {
    let pa: Vec<&str> = a.split('.').collect();
    let pb: Vec<&str> = b.split('.').collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        match (pa.get(i), pb.get(i)) {
            (None, None) => return 0,
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (Some(sa), Some(sb)) => {
                if let (Ok(na), Ok(nb)) = (sa.parse::<u32>(), sb.parse::<u32>()) {
                    if na < nb { return -1; }
                    if na > nb { return 1; }
                } else {
                    match sa.cmp(sb) {
                        std::cmp::Ordering::Less => return -1,
                        std::cmp::Ordering::Greater => return 1,
                        std::cmp::Ordering::Equal => {}
                    }
                }
            }
        }
    }
    0
}

fn expected_asset_candidates() -> &'static [&'static str] {
    match (cfg!(target_os = "macos"), cfg!(target_arch = "aarch64")) {
        (true, true) => &["easy2agy-macos-arm64", "easy2agy-macos-aarch64", "easy2agy-darwin-arm64"],
        (true, false) => &["easy2agy-macos-x64", "easy2agy-macos-x86_64", "easy2agy-darwin-x64"],
        (false, true) => &["easy2agy-windows-arm64.exe", "easy2agy-windows-aarch64.exe"],
        (false, false) => &["easy2agy-windows-x64.exe", "easy2agy-windows-x86_64.exe", "easy2agy.exe"],
    }
}

fn select_matching_asset(assets: &[GhAsset]) -> (Option<&GhAsset>, Option<&GhAsset>) {
    let candidates = expected_asset_candidates();
    let mut chosen: Option<&GhAsset> = None;
    'outer: for pat in candidates {
        for a in assets {
            if a.name.to_ascii_lowercase() == *pat {
                chosen = Some(a);
                break 'outer;
            }
        }
    }
    if chosen.is_none() {
        for a in assets {
            let low = a.name.to_ascii_lowercase();
            if cfg!(target_os = "windows")
                && low.starts_with("easy2agy")
                && low.ends_with(".exe")
                && !low.contains("setup")
                && !low.contains("packer")
                && (cfg!(target_arch = "aarch64") == low.contains("arm64"))
            {
                chosen = Some(a);
                break;
            }
        }
    }
    let sha_asset = assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().contains("sha256"));
    (chosen, sha_asset)
}

/// Query GitHub Releases for the configured `owner/repo`.
/// Tries through local proxy first (if running), automatically falling back to direct network so startup checks are fast & resilient.
pub async fn check_github_release(
    repo_raw: &str,
    proxy_port: Option<u16>,
) -> Result<AppUpdateInfo> {
    let repo = normalize_github_repo(repo_raw)
        .ok_or_else(|| anyhow!("GitHub 仓库格式不正确，应为 用户名/仓库名（例如 quiverken1-crypto/easy2agy）"))?;

    let api_url = format!("https://api.github.com/repos/{}/releases?per_page=8", repo);
    let mut attempts: Vec<Option<u16>> = Vec::new();
    if let Some(p) = proxy_port {
        attempts.push(Some(p));
    }
    attempts.push(None);

    let mut releases_opt: Option<Vec<GhRelease>> = None;
    let mut last_err = anyhow!("连接 GitHub Releases API 失败");

    for p_opt in attempts {
        let mut builder = reqwest::Client::builder()
            .user_agent(format!("Easy2AGY/{}", APP_VERSION))
            .timeout(Duration::from_secs(12));
        if let Some(p) = p_opt {
            if let Ok(pr) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p)) {
                builder = builder.proxy(pr);
            }
        } else {
            builder = builder.no_proxy();
        }
        let Ok(client) = builder.build() else { continue; };
        match client
            .get(&api_url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(resp) if resp.status().as_u16() == 404 => {
                bail!("未找到 GitHub 仓库「{}」或该仓库尚未发布 Release", repo);
            }
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<Vec<GhRelease>>().await {
                    Ok(list) => {
                        releases_opt = Some(list);
                        break;
                    }
                    Err(e) => last_err = anyhow!("解析 GitHub Release 列表失败: {}", e),
                }
            }
            Ok(resp) => {
                last_err = anyhow!("GitHub API 返回状态 {}", resp.status());
            }
            Err(e) => {
                last_err = anyhow!("连接 GitHub 失败: {}", e);
            }
        }
    }

    let releases = releases_opt.ok_or(last_err)?;

    let allow_prerelease = APP_VERSION.contains('-');
    let picked = releases
        .into_iter()
        .find(|r| !r.draft && (allow_prerelease || !r.prerelease));

    let checked_ts = chrono::Local::now().format("%m-%d %H:%M").to_string();
    let Some(rel) = picked else {
        return Ok(AppUpdateInfo {
            current_version: APP_VERSION.to_string(),
            github_repo: Some(repo),
            update_available: false,
            last_checked: Some(checked_ts),
            ..Default::default()
        });
    };

    let (bin_asset, sha_asset) = select_matching_asset(&rel.assets);
    let is_newer = compare_app_version(APP_VERSION, &rel.tag_name) < 0;

    Ok(AppUpdateInfo {
        current_version: APP_VERSION.to_string(),
        github_repo: Some(repo),
        update_available: is_newer && bin_asset.is_some(),
        latest_tag: Some(rel.tag_name),
        release_name: rel.name,
        release_notes: rel.body,
        html_url: rel.html_url,
        published_at: rel.published_at,
        download_url: bin_asset.map(|a| a.browser_download_url.clone()),
        asset_name: bin_asset.map(|a| a.name.clone()),
        sha256_url: sha_asset.map(|a| a.browser_download_url.clone()),
        is_prerelease: rel.prerelease,
        last_checked: Some(checked_ts),
        last_error: if is_newer && bin_asset.is_none() {
            Some("检测到新版本，但该 Release 尚未包含适配本机架构的可执行文件".into())
        } else {
            None
        },
    })
}

/// Download the new `Easy2AGY` binary from GitHub Release, verify header & optional SHA-256,
/// atomically swap the running executable, and prepare to launch the updated version.
pub async fn download_and_stage_update(
    install_dir: &Path,
    current_exe: &Path,
    info: &AppUpdateInfo,
    proxy_port: Option<u16>,
    progress: Arc<RwLock<ProgressState>>,
) -> Result<PathBuf> {
    let dl_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| anyhow!("该版本没有可下载的程序附件"))?;
    let tag = info.latest_tag.as_deref().unwrap_or("latest");

    let upd_dir = install_dir.join("data").join("updates");
    std::fs::create_dir_all(&upd_dir)?;
    let staged = upd_dir.join(if cfg!(target_os = "windows") {
        format!("Easy2AGY-{}.new.exe", tag.replace(['/', '\\', ':'], "_"))
    } else {
        format!("Easy2AGY-{}.new", tag.replace(['/', '\\', ':'], "_"))
    });

    set_progress(
        &progress,
        true,
        &format!("正在从 GitHub 下载新版本 {}", tag),
        "连接 GitHub Releases...",
        8,
    )
    .await;

    let mut downloaded = false;
    let mut last_err = anyhow!("下载失败");

    // Try through local proxy first (if running), then direct/mirrors
    let mut attempts: Vec<(Option<u16>, String)> = Vec::new();
    if let Some(p) = proxy_port {
        attempts.push((Some(p), dl_url.to_string()));
    }
    for m in GITHUB_MIRRORS {
        attempts.push((None, format!("{}{}", m, dl_url)));
    }

    for (p_opt, url) in attempts {
        let mut b = reqwest::Client::builder()
            .user_agent(format!("Easy2AGY/{}", APP_VERSION))
            .timeout(Duration::from_secs(180));
        if let Some(p) = p_opt {
            if let Ok(pr) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p)) {
                b = b.proxy(pr);
            }
        }
        let Ok(client) = b.build() else { continue; };
        match stream_download_to_file(
            &client,
            &url,
            &staged,
            &progress,
            &format!("正在下载更新 {}", tag),
            12,
            85,
        )
        .await
        {
            Ok(_) => {
                downloaded = true;
                break;
            }
            Err(e) => {
                last_err = e;
            }
        }
    }

    if !downloaded {
        set_progress(&progress, false, "", "", 0).await;
        return Err(last_err.context("从 GitHub 下载新版本失败，请确认网络或切换线路后重试"));
    }

    set_progress(&progress, true, "正在校验更新包完整性", "校验可执行文件头与哈希...", 90).await;
    verify_binary_header(&staged)?;

    if let (Some(sha_url), Some(asset_name)) = (info.sha256_url.as_deref(), info.asset_name.as_deref()) {
        let mut b = reqwest::Client::builder()
            .user_agent(format!("Easy2AGY/{}", APP_VERSION))
            .timeout(Duration::from_secs(15));
        if let Some(p) = proxy_port {
            if let Ok(pr) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p)) {
                b = b.proxy(pr);
            }
        }
        if let Ok(client) = b.build() {
            if let Ok(resp) = client.get(sha_url).send().await {
                if resp.status().is_success() {
                    if let Ok(body) = resp.text().await {
                        if let Some(expected_hex) = parse_sha256_for_asset(&body, asset_name) {
                            let st_c = staged.clone();
                            let actual = tokio::task::spawn_blocking(move || compute_sha256_hex(&st_c))
                                .await
                                .map_err(|e| anyhow!(e))??;
                            if !actual.eq_ignore_ascii_case(&expected_hex) {
                                let _ = std::fs::remove_file(&staged);
                                set_progress(&progress, false, "", "", 0).await;
                                bail!("更新文件 SHA-256 校验不通过，已中止升级以保障安全");
                            }
                        }
                    }
                }
            }
        }
    }

    set_progress(&progress, true, "正在替换程序并准备重启", "保留所有配置与工作区数据...", 96).await;
    swap_executable_atomically(current_exe, &staged)?;
    set_progress(&progress, false, "更新完成，即将重启", "", 100).await;
    Ok(current_exe.to_path_buf())
}

pub fn spawn_restarted_app(exe_path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        // Use a hidden cmd delay so the exiting process cleanly releases its SingleInstanceGuard mutex
        // and WebView2 folder lock BEFORE the updated EXE starts and shows its main window!
        use crate::win_sys::CREATE_NO_WINDOW;
        use std::os::windows::process::CommandExt;
        let escaped = exe_path.display().to_string().replace('"', "");
        let script = format!("ping 127.0.0.1 -n 2 >nul & start \"\" \"{}\" --post-update", escaped);
        Command::new("cmd.exe")
            .args(["/C", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .with_context(|| format!("无法安排新版本重启：{}", exe_path.display()))?;
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let escaped = exe_path.display().to_string().replace('\'', "'\\''");
        let script = format!("sleep 1; '{}' --post-update >/dev/null 2>&1 &", escaped);
        Command::new("sh")
            .args(["-c", &script])
            .spawn()
            .with_context(|| format!("无法安排新版本重启：{}", exe_path.display()))?;
        Ok(())
    }
}

fn verify_binary_header(path: &Path) -> Result<()> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len < 512 * 1024 {
        bail!("下载的更新文件过小（{} 字节），可能不完整", len);
    }
    let mut hdr = [0u8; 4];
    f.read_exact(&mut hdr)?;
    #[cfg(target_os = "windows")]
    if &hdr[0..2] != b"MZ" {
        bail!("更新文件不是有效的 Windows 可执行程序");
    }
    #[cfg(target_os = "macos")]
    {
        let valid_macho = matches!(
            hdr,
            [0xCF, 0xFA, 0xED, 0xFE] | [0xFE, 0xED, 0xFA, 0xCF] | [0xCA, 0xFE, 0xBA, 0xBE]
        );
        if !valid_macho {
            bail!("更新文件不是有效的 macOS 可执行程序");
        }
    }
    Ok(())
}

fn swap_executable_atomically(current_exe: &Path, new_exe: &Path) -> Result<()> {
    let backup = old_backup_path(current_exe);
    if backup.exists() {
        let _ = std::fs::remove_file(&backup);
    }
    // Windows allows renaming a currently running executable!
    std::fs::rename(current_exe, &backup)
        .with_context(|| format!("无法备份旧版本程序（可能缺少目录写权限）：{}", current_exe.display()))?;

    if let Err(e) = std::fs::rename(new_exe, current_exe) {
        // Cross-volume fallback: copy then remove
        if let Err(e2) = std::fs::copy(new_exe, current_exe) {
            let _ = std::fs::rename(&backup, current_exe);
            bail!("替换新版本失败：{} / {}", e, e2);
        }
        let _ = std::fs::remove_file(new_exe);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(current_exe, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

fn parse_sha256_for_asset(content: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.to_ascii_lowercase();
    for line in content.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim();
            let fname = parts[1].trim().trim_start_matches('*').to_ascii_lowercase();
            if hash.len() == 64 && (fname == target || fname.ends_with(&format!("/{}", target))) {
                return Some(hash.to_string());
            }
        }
    }
    None
}

fn compute_sha256_hex(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_version_semver_and_beta_ordering() {
        assert_eq!(compare_app_version("3.0.0-beta.1", "3.0.0-beta.2"), -1);
        assert_eq!(compare_app_version("3.0.0-beta.2", "3.0.0-beta.10"), -1);
        assert_eq!(compare_app_version("3.0.0-beta.9", "3.0.0"), -1);
        assert_eq!(compare_app_version("v3.0.0", "3.0.0"), 0);
        assert_eq!(compare_app_version("3.0.1", "3.0.0"), 1);
    }

    #[test]
    fn parse_sha256_checksum_table() {
        let body = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Easy2AGY-windows-x64.exe\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *Easy2AGY-macos-arm64\n";
        assert_eq!(
            parse_sha256_for_asset(body, "Easy2AGY-windows-x64.exe"),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into())
        );
        assert_eq!(
            parse_sha256_for_asset(body, "Easy2AGY-macos-arm64"),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into())
        );
    }
}
