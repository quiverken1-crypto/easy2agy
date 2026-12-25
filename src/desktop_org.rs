use crate::auth::{find_agy_cli, strip_ansi};
use crate::tools::format_size_human;
#[cfg(target_os = "windows")]
use crate::win_sys::CREATE_NO_WINDOW;
use anyhow::{anyhow, bail, Context, Result};
#[cfg(target_os = "windows")]
use base64::Engine;
use chrono::Local;
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const BUILTIN_ICON_KEYS: [&str; 8] = [
    "default", "ai", "apps", "work", "study", "media", "archive", "star",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopItemPlan {
    pub id: String,
    pub name: String,
    pub src_path: String,
    /// "app" | "doc" | "image" | "media" | "archive" | "folder" | "other"
    pub item_kind: String,
    pub ext: String,
    pub is_shortcut: bool,
    pub is_dir: bool,
    pub app_target: Option<String>,
    pub size_bytes: u64,
    pub size_label: String,
    pub grid_col: Option<u32>,
    pub grid_row: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopFolderPlan {
    pub id: String,
    /// Editable in UI preview
    pub name: String,
    /// "default"|"ai"|"apps"|"work"|"study"|"media"|"archive"|"star"|"custom"
    pub icon_key: String,
    pub custom_icon_path: Option<String>,
    pub description: String,
    pub items: Vec<DesktopItemPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopOrganizePlan {
    pub plan_id: String,
    pub desktop_dir: String,
    /// "agy_cli" | "local_fallback"
    pub analysis_source: String,
    pub folders: Vec<DesktopFolderPlan>,
    pub kept_items: Vec<DesktopItemPlan>,
    pub total_items_scanned: usize,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopMoveRecord {
    pub src_path: String,
    pub dest_path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopIconPos {
    pub name: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopBackupRecord {
    pub id: String,
    pub created_at: String,
    pub desktop_dir: String,
    pub summary: String,
    pub moved_count: usize,
    pub moves: Vec<DesktopMoveRecord>,
    pub created_folders: Vec<String>,
    pub icon_positions: Vec<DesktopIconPos>,
    pub reg_bags_backup_hex: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopBackupSummary {
    pub id: String,
    pub created_at: String,
    pub moved_count: usize,
    pub folder_count: usize,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopApplyResult {
    pub backup_id: String,
    pub backup_path: String,
    pub desktop_dir: String,
    pub moved_count: usize,
    pub failed_count: usize,
    pub created_folders: Vec<String>,
    pub output_files: Vec<String>,
    pub output_dir: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopRestoreResult {
    pub backup_id: String,
    pub restored_count: usize,
    pub failed_count: usize,
    pub removed_empty_folders: usize,
    pub positions_restored: usize,
    pub summary: String,
}

// ============================================================================
// BUILT-IN .ICO GENERATOR & CUSTOM ICON HELPER
// ============================================================================

/// Ensure the 8 built-in 48x48 multi-color Antigravity folder `.ico` files exist under
/// `<install_dir>/data/folder_icons/`. Pure Rust RGBA -> Windows ICO writer.
pub fn ensure_folder_icons(install_dir: &Path) -> Result<PathBuf> {
    let icons_dir = install_dir.join("data").join("folder_icons");
    std::fs::create_dir_all(&icons_dir)?;
    for key in BUILTIN_ICON_KEYS {
        let target = icons_dir.join(format!("{}.ico", key));
        let needs_write = match std::fs::read(&target) {
            Ok(bytes) => bytes.len() < 100 || bytes[..4] != [0x00, 0x00, 0x01, 0x00],
            Err(_) => true,
        };
        if needs_write {
            let rgba = render_builtin_folder_rgba(key);
            write_rgba_to_ico(&rgba, 48, 48, &target)?;
        }
    }
    Ok(icons_dir)
}

/// Prepare a user-selected custom icon for folder application.
/// On Windows, `.png`/`.jpg`/`.bmp`/`.gif`/`.webp` images are converted to `.ico` inside
/// `<install_dir>/data/folder_icons/` because `desktop.ini` `IconResource=` requires `.ico`/`.exe`/`.dll`.
pub fn prepare_custom_icon(install_dir: &Path, src_path: &Path) -> Result<PathBuf> {
    if !src_path.exists() || !src_path.is_file() {
        bail!("所选图标文件不存在：{}", src_path.display());
    }
    let icons_dir = ensure_folder_icons(install_dir)?;
    let ext = src_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    #[cfg(target_os = "windows")]
    {
        if matches!(ext.as_str(), "exe" | "dll") {
            return Ok(src_path.to_path_buf());
        }
        let hash = short_path_hash(src_path);
        let out_ico = icons_dir.join(format!("custom_{}.ico", hash));
        if ext == "ico" {
            std::fs::copy(src_path, &out_ico)
                .with_context(|| format!("复制图标文件失败：{}", src_path.display()))?;
            return Ok(out_ico);
        }
        if matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tiff" | "tif"
        ) {
            convert_image_to_ico_windows(install_dir, src_path, &out_ico)?;
            return Ok(out_ico);
        }
        bail!("不支持的图标格式 .{}，请选择 .ico 或 .png 图片", ext);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = icons_dir;
        if matches!(
            ext.as_str(),
            "icns" | "png" | "jpg" | "jpeg" | "ico" | "bmp" | "webp"
        ) {
            return Ok(src_path.to_path_buf());
        }
        bail!("不支持的图标格式 .{}", ext);
    }
}

#[cfg(target_os = "windows")]
fn short_path_hash(p: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(p.display().to_string().as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for b in digest.iter().take(6) {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{:02x}", b);
    }
    hex
}

#[cfg(target_os = "windows")]
fn convert_image_to_ico_windows(install_dir: &Path, src: &Path, out_ico: &Path) -> Result<()> {
    // 1. Prefer bundled ffmpeg if already present
    let ffmpeg = install_dir.join("tools").join("ffmpeg").join("ffmpeg.exe");
    if ffmpeg.exists() {
        let status = Command::new(&ffmpeg)
            .args(["-y", "-i"])
            .arg(src)
            .args([
                "-vf",
                "scale='min(256,iw)':'min(256,ih)':force_original_aspect_ratio=decrease",
            ])
            .arg(out_ico)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        if let Ok(st) = status {
            if st.success() {
                if let Ok(bytes) = std::fs::read(out_ico) {
                    if bytes.len() >= 22 && bytes[..4] == [0x00, 0x00, 0x01, 0x00] {
                        return Ok(());
                    }
                }
            }
        }
    }

    // 2. Hidden PowerShell System.Drawing GDI+ 48x48 RGBA extraction -> pure-Rust ICO writer
    let ps_script = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$src = [Console]::In.ReadLine()
if ([string]::IsNullOrWhiteSpace($src)) { exit 1 }
Add-Type -AssemblyName System.Drawing
$img = [System.Drawing.Image]::FromFile($src)
try {
    $bmp = New-Object System.Drawing.Bitmap 48, 48, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.Clear([System.Drawing.Color]::Transparent)
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $scale = [Math]::Min(44.0 / [Math]::Max(1, $img.Width), 44.0 / [Math]::Max(1, $img.Height))
        $w = [int][Math]::Max(1, [Math]::Round($img.Width * $scale))
        $h = [int][Math]::Max(1, [Math]::Round($img.Height * $scale))
        $ox = [int]((48 - $w) / 2)
        $oy = [int]((48 - $h) / 2)
        $g.DrawImage($img, $ox, $oy, $w, $h)
        $g.Dispose()
        $bytes = New-Object byte[] (48 * 48 * 4)
        $idx = 0
        for ($y = 0; $y -lt 48; $y++) {
            for ($x = 0; $x -lt 48; $x++) {
                $c = $bmp.GetPixel($x, $y)
                $bytes[$idx]     = $c.R
                $bytes[$idx + 1] = $c.G
                $bytes[$idx + 2] = $c.B
                $bytes[$idx + 3] = $c.A
                $idx += 4
            }
        }
        [Console]::Out.Write([Convert]::ToBase64String($bytes))
    } finally {
        $bmp.Dispose()
    }
} finally {
    $img.Dispose()
}
"#;

    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            ps_script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("启动图标转换助手失败")?;

    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = writeln!(stdin, "{}", src.display());
    }
    let output = child.wait_with_output().context("等待图标转换失败")?;
    if !output.status.success() {
        bail!(
            "转换自定义图标失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let b64 = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let rgba = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .context("解码图标像素失败")?;
    if rgba.len() != 48 * 48 * 4 {
        bail!("转换后的图标尺寸无效");
    }
    write_rgba_to_ico(&rgba, 48, 48, out_ico)
}

/// Write a 32-bit BGRA DIB Windows `.ico` file from top-down RGBA bytes.
pub fn write_rgba_to_ico(rgba: &[u8], width: u32, height: u32, dest: &Path) -> Result<()> {
    if width == 0 || height == 0 || width > 256 || height > 256 {
        bail!("ICO 尺寸必须在 1..=256 之间");
    }
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        bail!("RGBA 数据长度不匹配");
    }

    let mask_row_bytes = ((width as usize + 31) / 32) * 4;
    let xor_size = expected;
    let and_size = mask_row_bytes * (height as usize);
    let dib_size = 40 + xor_size + and_size;

    let mut out = Vec::with_capacity(6 + 16 + dib_size);
    // ICONDIR (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    out.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (icon)
    out.extend_from_slice(&1u16.to_le_bytes()); // idCount = 1

    // ICONDIRENTRY (16 bytes)
    out.push(if width == 256 { 0 } else { width as u8 });
    out.push(if height == 256 { 0 } else { height as u8 });
    out.push(0); // bColorCount
    out.push(0); // bReserved
    out.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
    out.extend_from_slice(&(dib_size as u32).to_le_bytes()); // dwBytesInRes
    out.extend_from_slice(&22u32.to_le_bytes()); // dwImageOffset = 6 + 16

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&((height * 2) as i32).to_le_bytes()); // XOR + AND height
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&(xor_size as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // XOR pixel data (bottom-up, BGRA)
    for y in (0..height as usize).rev() {
        for x in 0..width as usize {
            let idx = (y * (width as usize) + x) * 4;
            let r = rgba[idx];
            let g = rgba[idx + 1];
            let b = rgba[idx + 2];
            let a = rgba[idx + 3];
            out.push(b);
            out.push(g);
            out.push(r);
            out.push(a);
        }
    }

    // AND mask (bottom-up, 1bpp padded to 4-byte rows)
    for y in (0..height as usize).rev() {
        let mut row = vec![0u8; mask_row_bytes];
        for x in 0..width as usize {
            let idx = (y * (width as usize) + x) * 4;
            let a = rgba[idx + 3];
            if a < 128 {
                row[x / 8] |= 1 << (7 - (x % 8));
            }
        }
        out.extend_from_slice(&row);
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dest, &out)?;
    Ok(())
}

fn folder_palette(key: &str) -> ([u8; 3], [u8; 3]) {
    // (back_tab_color, front_body_color)
    match key {
        "ai" => ([79, 57, 168], [110, 86, 207]),
        "apps" => ([15, 118, 110], [20, 154, 142]),
        "work" => ([29, 78, 216], [59, 130, 246]),
        "study" => ([21, 128, 61], [34, 175, 88]),
        "media" => ([190, 18, 60], [235, 62, 102]),
        "archive" => ([180, 83, 9], [234, 138, 28]),
        "star" => ([161, 98, 7], [228, 172, 24]),
        _ => ([51, 88, 158], [75, 131, 242]),
    }
}

fn blend_pixel(buf: &mut [u8], width: usize, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= 48 {
        return;
    }
    let idx = ((y as usize) * width + (x as usize)) * 4;
    let sa = color[3] as f32 / 255.0;
    let da = buf[idx + 3] as f32 / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0001 {
        return;
    }
    for c in 0..3 {
        let sc = color[c] as f32;
        let dc = buf[idx + c] as f32;
        buf[idx + c] = ((sc * sa + dc * da * (1.0 - sa)) / out_a).clamp(0.0, 255.0) as u8;
    }
    buf[idx + 3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
}

fn rounded_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = (x1 - x0) * 0.5 - r;
    let hy = (y1 - y0) * 0.5 - r;
    let dx = (px - cx).abs() - hx;
    let dy = (py - cy).abs() - hy;
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0) - r
}

fn render_builtin_folder_rgba(key: &str) -> Vec<u8> {
    let w = 48usize;
    let h = 48usize;
    let mut buf = vec![0u8; w * h * 4];
    let (back_rgb, front_rgb) = folder_palette(key);

    for y in 0..h {
        for x in 0..w {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            // Back folder plate + top-left tab
            let tab_d = rounded_rect_sdf(px, py, 4.0, 8.0, 22.0, 20.0, 3.5);
            let back_d = rounded_rect_sdf(px, py, 4.0, 12.0, 44.0, 40.0, 4.5);
            let back_sdf = tab_d.min(back_d);
            let back_cov = (0.75 - back_sdf).clamp(0.0, 1.0);
            if back_cov > 0.0 {
                blend_pixel(
                    &mut buf,
                    w,
                    x as i32,
                    y as i32,
                    [back_rgb[0], back_rgb[1], back_rgb[2], (back_cov * 255.0) as u8],
                );
            }

            // Subtle white paper edge peeking out
            let paper_d = rounded_rect_sdf(px, py, 7.5, 14.5, 40.5, 23.0, 2.0);
            let paper_cov = (0.7 - paper_d).clamp(0.0, 1.0);
            if paper_cov > 0.0 {
                blend_pixel(
                    &mut buf,
                    w,
                    x as i32,
                    y as i32,
                    [246, 248, 252, (paper_cov * 225.0) as u8],
                );
            }

            // Front folder flap with gentle top-to-bottom shading
            let front_d = rounded_rect_sdf(px, py, 4.0, 17.5, 44.0, 40.5, 4.5);
            let front_cov = (0.75 - front_d).clamp(0.0, 1.0);
            if front_cov > 0.0 {
                let t = ((py - 17.5) / 23.0).clamp(0.0, 1.0);
                let shade = 1.08 - t * 0.16;
                let r = (front_rgb[0] as f32 * shade).clamp(0.0, 255.0) as u8;
                let g = (front_rgb[1] as f32 * shade).clamp(0.0, 255.0) as u8;
                let b = (front_rgb[2] as f32 * shade).clamp(0.0, 255.0) as u8;
                blend_pixel(
                    &mut buf,
                    w,
                    x as i32,
                    y as i32,
                    [r, g, b, (front_cov * 255.0) as u8],
                );

                // Subtle top highlight line
                if py >= 17.5 && py <= 19.0 {
                    blend_pixel(&mut buf, w, x as i32, y as i32, [255, 255, 255, 55]);
                }
            }

            // Centered crisp white vector glyph on the front flap (centered around 24, 29)
            let gx = px - 24.0;
            let gy = py - 29.0;
            let glyph_cov = match key {
                "ai" => {
                    // 4-point sparkle star
                    let d = (gx.abs().powf(0.65) + gy.abs().powf(0.65)) - 3.3;
                    (0.7 - d).clamp(0.0, 1.0)
                }
                "apps" => {
                    // 2x2 rounded grid
                    let s1 = rounded_rect_sdf(gx, gy, -5.5, -5.5, -1.0, -1.0, 1.0);
                    let s2 = rounded_rect_sdf(gx, gy, 1.0, -5.5, 5.5, -1.0, 1.0);
                    let s3 = rounded_rect_sdf(gx, gy, -5.5, 1.0, -1.0, 5.5, 1.0);
                    let s4 = rounded_rect_sdf(gx, gy, 1.0, 1.0, 5.5, 5.5, 1.0);
                    (0.7 - s1.min(s2).min(s3).min(s4)).clamp(0.0, 1.0)
                }
                "work" => {
                    // Document lines
                    let l1 = rounded_rect_sdf(gx, gy, -5.5, -4.5, 5.5, -2.5, 0.8);
                    let l2 = rounded_rect_sdf(gx, gy, -5.5, -0.5, 5.5, 1.5, 0.8);
                    let l3 = rounded_rect_sdf(gx, gy, -5.5, 3.5, 2.5, 5.5, 0.8);
                    (0.7 - l1.min(l2).min(l3)).clamp(0.0, 1.0)
                }
                "study" => {
                    // Open book / two side-by-side pages
                    let p1 = rounded_rect_sdf(gx, gy, -6.0, -4.5, -0.8, 4.5, 1.0);
                    let p2 = rounded_rect_sdf(gx, gy, 0.8, -4.5, 6.0, 4.5, 1.0);
                    (0.7 - p1.min(p2)).clamp(0.0, 1.0)
                }
                "media" => {
                    // Right-pointing play triangle
                    if gx >= -3.5 && gx <= 5.0 {
                        let max_y = (5.0 - gx) * 0.62;
                        let d = gy.abs() - max_y;
                        (0.7 - d).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                }
                "archive" => {
                    // Archive box + clasp
                    let outer = rounded_rect_sdf(gx, gy, -5.5, -4.5, 5.5, 4.5, 1.4);
                    let inner = rounded_rect_sdf(gx, gy, -3.3, -2.3, 3.3, 2.3, 0.6);
                    let ring = outer.max(-inner);
                    let bar = rounded_rect_sdf(gx, gy, -2.0, -1.0, 2.0, 1.0, 0.4);
                    (0.7 - ring.min(bar)).clamp(0.0, 1.0)
                }
                "star" => {
                    // Crisp diamond emblem
                    let d = (gx.abs() * 0.95 + gy.abs() * 0.95) - 5.2;
                    (0.7 - d).clamp(0.0, 1.0)
                }
                _ => {
                    // Minimalist horizontal accent pill
                    let d = rounded_rect_sdf(gx, gy, -5.5, -1.2, 5.5, 1.2, 1.0);
                    (0.7 - d).clamp(0.0, 1.0)
                }
            };
            if glyph_cov > 0.0 {
                blend_pixel(
                    &mut buf,
                    w,
                    x as i32,
                    y as i32,
                    [255, 255, 255, (glyph_cov * 235.0) as u8],
                );
            }
        }
    }
    buf
}

// ============================================================================
// DESKTOP SCANNING & AGY / FALLBACK CLASSIFICATION
// ============================================================================

fn classify_desktop_item_kind(ext: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    match ext {
        "lnk" | "url" | "exe" | "msi" | "bat" | "cmd" | "command" | "app" | "appref-ms" => "app",
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "heic" | "svg" | "ico" | "tiff" => {
            "image"
        }
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg"
        | "opus" => "media",
        "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "iso" | "dmg" => "archive",
        "pdf" | "doc" | "docx" | "txt" | "md" | "rtf" | "pages" | "epub" | "odt" | "xls"
        | "xlsx" | "csv" | "ppt" | "pptx" | "numbers" | "key" => "doc",
        _ => "other",
    }
}

fn is_protected_desktop_item(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low == "antigravity ai 助手.lnk"
        || low == "antigravity ai 助手.command"
        || low == "antigravity ai 助手"
        || low.starts_with("easy2agy")
}

#[cfg(target_os = "windows")]
#[derive(Debug, Deserialize)]
struct ShortcutMeta {
    path: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    desc: Option<String>,
}

fn resolve_lnk_targets_batch(paths: &[PathBuf]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    #[cfg(target_os = "windows")]
    {
        if paths.is_empty() {
            return map;
        }
        let ps = r#"
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ws = New-Object -ComObject WScript.Shell
$res = @()
while ($null -ne ($p = [Console]::In.ReadLine())) {
    if ([string]::IsNullOrWhiteSpace($p)) { continue }
    try {
        $s = $ws.CreateShortcut($p)
        $res += [PSCustomObject]@{ path = $p; target = $s.TargetPath; desc = $s.Description }
    } catch {}
}
ConvertTo-Json -InputObject @($res) -Compress
"#;
        let Ok(mut child) = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        else {
            return map;
        };

        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            for p in paths {
                let _ = writeln!(stdin, "{}", p.display());
            }
        }
        if let Ok(out) = child.wait_with_output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Ok(items) = serde_json::from_str::<Vec<ShortcutMeta>>(text.trim()) {
                    for it in items {
                        let target_name = it
                            .target
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .and_then(|t| {
                                Path::new(t)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .map(|s| s.to_string())
                            });
                        let desc = it.desc.filter(|s| !s.trim().is_empty());
                        let label = match (target_name, desc) {
                            (Some(t), Some(d)) => format!("{} ({})", t, d),
                            (Some(t), None) => t,
                            (None, Some(d)) => d,
                            (None, None) => continue,
                        };
                        map.insert(it.path.to_lowercase(), label);
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = paths;
    }
    map
}

fn scan_desktop_items(desktop_dir: &Path, include_live_positions: bool) -> Vec<DesktopItemPlan> {
    let mut raw_entries: Vec<(String, PathBuf, bool, u64)> = Vec::new();
    let Ok(rd) = std::fs::read_dir(desktop_dir) else {
        return Vec::new();
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.starts_with('.') || fname.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let is_dir = path.is_dir();
        let size_bytes = if is_dir {
            0
        } else {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        };
        raw_entries.push((fname.to_string(), path, is_dir, size_bytes));
    }

    raw_entries.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let lnk_paths: Vec<PathBuf> = raw_entries
        .iter()
        .filter(|(_, p, is_dir, _)| {
            !is_dir
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|e| e.eq_ignore_ascii_case("lnk"))
                    .unwrap_or(false)
        })
        .map(|(_, p, _, _)| p.clone())
        .collect();
    let lnk_map = resolve_lnk_targets_batch(&lnk_paths);

    let mut pos_map: HashMap<String, (i32, i32)> = HashMap::new();
    if include_live_positions {
        for pos in capture_desktop_icon_positions() {
            pos_map.insert(pos.name.trim().to_lowercase(), (pos.x, pos.y));
        }
    }

    let mut items = Vec::with_capacity(raw_entries.len());
    for (idx, (name, path, is_dir, size_bytes)) in raw_entries.into_iter().enumerate() {
        let ext = if is_dir {
            String::new()
        } else {
            path.extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let is_shortcut = !is_dir && matches!(ext.as_str(), "lnk" | "url" | "command" | "app");
        let item_kind = classify_desktop_item_kind(&ext, is_dir).to_string();
        let src_str = path.display().to_string();
        let app_target = lnk_map.get(&src_str.to_lowercase()).cloned();

        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_lowercase();
        let coords = pos_map
            .get(&name.to_lowercase())
            .or_else(|| pos_map.get(&stem))
            .copied();

        let (grid_col, grid_row) = match coords {
            Some((x, y)) => (
                Some((x.max(0) as u32) / 96),
                Some((y.max(0) as u32) / 104),
            ),
            None => (None, None),
        };

        items.push(DesktopItemPlan {
            id: format!("item_{}", idx),
            name,
            src_path: src_str,
            item_kind,
            ext,
            is_shortcut,
            is_dir,
            app_target,
            size_bytes,
            size_label: if is_dir {
                "文件夹".to_string()
            } else {
                format_size_human(size_bytes)
            },
            grid_col,
            grid_row,
        });
    }
    items
}

/// Analyze the user's real desktop (`dirs::desktop_dir()`) using silent `agy` CLI (when enabled
/// and available) or intelligent local fallback. Never touches `Public\Desktop`.
pub fn analyze_desktop(
    install_dir: &Path,
    proxy_port: Option<u16>,
    use_agy: bool,
) -> DesktopOrganizePlan {
    let Some(desktop_dir) = dirs::desktop_dir() else {
        return DesktopOrganizePlan {
            plan_id: format!("plan_{}", Local::now().format("%Y%m%d_%H%M%S")),
            desktop_dir: String::new(),
            analysis_source: "local_fallback".into(),
            folders: Vec::new(),
            kept_items: Vec::new(),
            total_items_scanned: 0,
            summary: "无法定位当前用户的桌面文件夹。".into(),
        };
    };
    analyze_desktop_in_dir(install_dir, &desktop_dir, proxy_port, use_agy, true)
}

pub fn analyze_desktop_in_dir(
    install_dir: &Path,
    desktop_dir: &Path,
    proxy_port: Option<u16>,
    use_agy: bool,
    include_live_positions: bool,
) -> DesktopOrganizePlan {
    let scanned = scan_desktop_items(desktop_dir, include_live_positions);
    if scanned.is_empty() {
        return DesktopOrganizePlan {
            plan_id: format!("plan_{}", Local::now().format("%Y%m%d_%H%M%S")),
            desktop_dir: desktop_dir.display().to_string(),
            analysis_source: "local_fallback".into(),
            folders: Vec::new(),
            kept_items: Vec::new(),
            total_items_scanned: 0,
            summary: "桌面目前没有任何散落文件，非常整洁。".into(),
        };
    }

    if use_agy {
        if let Some(agy_exe) = find_agy_cli(install_dir) {
            if let Ok(plan) = analyze_with_agy_cli(&agy_exe, desktop_dir, proxy_port, &scanned) {
                return plan;
            }
        }
    }

    build_local_fallback_plan(desktop_dir, &scanned)
}

#[derive(Debug, Serialize)]
struct AgyManifestItem<'a> {
    id: &'a str,
    name: &'a str,
    kind: &'a str,
    ext: &'a str,
    is_dir: bool,
    app_target: Option<&'a str>,
    protected: bool,
}

#[derive(Debug, Deserialize)]
struct AgyRawFolder {
    name: String,
    #[serde(default)]
    icon_key: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    item_ids: Vec<String>,
    #[serde(default)]
    items: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AgyRawResponse {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    folders: Vec<AgyRawFolder>,
    #[serde(default)]
    kept_ids: Vec<String>,
}

fn analyze_with_agy_cli(
    agy_exe: &Path,
    desktop_dir: &Path,
    proxy_port: Option<u16>,
    scanned: &[DesktopItemPlan],
) -> Result<DesktopOrganizePlan> {
    let manifest: Vec<AgyManifestItem> = scanned
        .iter()
        .take(120)
        .map(|it| AgyManifestItem {
            id: &it.id,
            name: &it.name,
            kind: &it.item_kind,
            ext: &it.ext,
            is_dir: it.is_dir,
            app_target: it.app_target.as_deref(),
            protected: is_protected_desktop_item(&it.name),
        })
        .collect();
    let manifest_json = serde_json::to_string(&manifest)?;

    let prompt = format!(
        "你是桌面整理规划助手。请根据下方桌面文件与软件快捷方式清单，设计简洁清晰的中文文件夹收纳方案。\n\
        规则：\n\
        1. 只能使用清单中已有的 id（放在 folders[].item_ids 或 kept_ids 中），禁止编造不存在的 id 或文件路径。\n\
        2. protected 为 true 的项目（如 Antigravity AI 助手）以及已整理文件夹必须保留在 kept_ids 中，不要移动。\n\
        3. icon_key 只能从以下 8 个中选择：default, ai, apps, work, study, media, archive, star。\n\
        4. 请按常见家庭/办公习惯分组（例如：常用软件、AI 工具、工作文档、学习资料、影音图片、压缩与安装包），只创建实际有内容的文件夹（3~6 个为宜）。\n\
        5. 只输出一个合法 JSON 对象，不要附加解释文字，格式：\n\
        {{\"summary\":\"一句话概括\",\"folders\":[{{\"name\":\"文件夹名\",\"icon_key\":\"apps\",\"description\":\"说明\",\"item_ids\":[\"item_0\"]}}],\"kept_ids\":[\"item_1\"]}}\n\n\
        桌面清单：{}",
        manifest_json
    );

    let raw_out = run_agy_prompt_with_timeout(
        agy_exe,
        desktop_dir,
        proxy_port,
        &prompt,
        Duration::from_secs(45),
    )?;
    parse_agy_plan_json(&raw_out, desktop_dir, scanned)
}

fn run_agy_prompt_with_timeout(
    agy_exe: &Path,
    working_dir: &Path,
    proxy_port: Option<u16>,
    prompt: &str,
    timeout: Duration,
) -> Result<String> {
    let mut cmd = Command::new(agy_exe);
    cmd.args([
        "-p",
        prompt,
        "--output-format",
        "text",
        "--disable-slash-commands",
        "--effort",
        "low",
        "--print-timeout",
        "45s",
    ]);
    if let Some(pid) = crate::antigravity::family_project_cli_arg() {
        cmd.args(["--project", pid]);
    }
    cmd.current_dir(working_dir)
        .env("NO_PROXY", "localhost,127.0.0.1,::1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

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

    let mut child = cmd.spawn().context("启动独立 agy CLI 失败")?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).to_string()
    });
    let err_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).to_string()
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("agy 桌面分析超时");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                bail!("等待 agy 失败：{}", e);
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    if !status.success() && stdout.trim().is_empty() {
        bail!("agy 返回错误：{}", stderr.trim());
    }
    Ok(stdout)
}

/// Strip markdown code fences and extract JSON object from `agy` CLI output,
/// then validate every returned item ID/path against `scanned` so nothing can be
/// hallucinated or dropped.
pub fn parse_agy_plan_json(
    raw_output: &str,
    desktop_dir: &Path,
    scanned: &[DesktopItemPlan],
) -> Result<DesktopOrganizePlan> {
    let clean = strip_ansi(raw_output);
    let mut trimmed = clean.trim();
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let after_lang = if let Some(nl) = after.find('\n') {
            &after[nl + 1..]
        } else {
            after
        };
        if let Some(end) = after_lang.rfind("```") {
            trimmed = after_lang[..end].trim();
        } else {
            trimmed = after_lang.trim();
        }
    }
    let json_slice = match (trimmed.find('{'), trimmed.rfind('}')) {
        (Some(s), Some(e)) if e >= s => &trimmed[s..=e],
        _ => bail!("agy 返回内容未包含合法 JSON"),
    };

    let parsed: AgyRawResponse =
        serde_json::from_str(json_slice).context("解析 agy 返回 JSON 失败")?;

    let mut by_id: HashMap<&str, &DesktopItemPlan> = HashMap::new();
    let mut by_path: HashMap<String, &DesktopItemPlan> = HashMap::new();
    let mut by_name: HashMap<String, &DesktopItemPlan> = HashMap::new();
    for it in scanned {
        by_id.insert(it.id.as_str(), it);
        by_path.insert(it.src_path.to_lowercase(), it);
        by_name.insert(it.name.to_lowercase(), it);
    }

    let mut assigned_ids: HashSet<String> = HashSet::new();
    let mut used_folder_names: HashSet<String> = HashSet::new();
    let mut folders: Vec<DesktopFolderPlan> = Vec::new();

    for (idx, raw_f) in parsed.folders.into_iter().enumerate() {
        let clean_name = unique_folder_name(
            &sanitize_folder_name(&raw_f.name),
            &mut used_folder_names,
        );
        let mut items: Vec<DesktopItemPlan> = Vec::new();
        for token in raw_f.item_ids.into_iter().chain(raw_f.items.into_iter()) {
            let key = token.trim();
            let resolved = by_id
                .get(key)
                .copied()
                .or_else(|| by_path.get(&key.to_lowercase()).copied())
                .or_else(|| by_name.get(&key.to_lowercase()).copied());
            let Some(item) = resolved else {
                continue;
            };
            if is_protected_desktop_item(&item.name) {
                continue;
            }
            if assigned_ids.insert(item.id.clone()) {
                items.push(item.clone());
            }
        }
        if items.is_empty() {
            continue;
        }
        let icon_key = normalize_icon_key(raw_f.icon_key.as_deref().unwrap_or("default"));
        folders.push(DesktopFolderPlan {
            id: format!("folder_{}", idx),
            name: clean_name,
            icon_key,
            custom_icon_path: None,
            description: raw_f
                .description
                .unwrap_or_else(|| format!("包含 {} 个桌面项目", items.len())),
            items,
        });
    }

    if folders.is_empty() {
        bail!("agy 未给出有效的可收纳文件夹");
    }

    // Keep any unmapped or protected items on desktop so zero items are lost
    let mut kept_items = Vec::new();
    let _ = parsed.kept_ids;
    for it in scanned {
        if !assigned_ids.contains(&it.id) {
            kept_items.push(it.clone());
        }
    }

    let move_total: usize = folders.iter().map(|f| f.items.len()).sum();
    let summary = parsed
        .summary
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "已为您生成桌面整理方案：将 {} 项归类到 {} 个文件夹，保留 {} 项在桌面。",
                move_total,
                folders.len(),
                kept_items.len()
            )
        });

    Ok(DesktopOrganizePlan {
        plan_id: format!("plan_{}", Local::now().format("%Y%m%d_%H%M%S")),
        desktop_dir: desktop_dir.display().to_string(),
        analysis_source: "agy_cli".into(),
        folders,
        kept_items,
        total_items_scanned: scanned.len(),
        summary,
    })
}

fn is_ai_app_item(item: &DesktopItemPlan) -> bool {
    let haystack = format!(
        "{} {}",
        item.name.to_ascii_lowercase(),
        item.app_target.as_deref().unwrap_or("").to_ascii_lowercase()
    );
    [
        "gemini",
        "chatgpt",
        "claude",
        "cursor",
        "antigravity",
        "ollama",
        "deepseek",
        "kimi",
        "doubao",
        "copilot",
        "notebooklm",
        "perplexity",
    ]
    .iter()
    .any(|kw| haystack.contains(kw))
}

fn is_study_doc_item(item: &DesktopItemPlan) -> bool {
    let low = item.name.to_ascii_lowercase();
    item.ext == "epub"
        || [
            "学习", "笔记", "复习", "考研", "课件", "教材", "作业", "论文", "真题", "习题", "课程",
            "study", "notes", "lecture", "course", "exam",
        ]
        .iter()
        .any(|kw| low.contains(kw))
}

pub fn build_local_fallback_plan(
    desktop_dir: &Path,
    scanned: &[DesktopItemPlan],
) -> DesktopOrganizePlan {
    let mut kept_items: Vec<DesktopItemPlan> = Vec::new();
    let mut buckets: BTreeMap<&'static str, Vec<DesktopItemPlan>> = BTreeMap::new();

    for it in scanned {
        if is_protected_desktop_item(&it.name) || it.is_dir {
            kept_items.push(it.clone());
            continue;
        }
        let bucket = match it.item_kind.as_str() {
            "app" => {
                if is_ai_app_item(it) {
                    "ai"
                } else {
                    "apps"
                }
            }
            "doc" => {
                if is_study_doc_item(it) {
                    "study"
                } else {
                    "work"
                }
            }
            "image" | "media" => "media",
            "archive" => "archive",
            _ => "other",
        };
        buckets.entry(bucket).or_default().push(it.clone());
    }

    let specs = [
        ("ai", "AI 工具", "ai", "AI 助手与智能应用快捷方式"),
        ("apps", "常用软件", "apps", "日常软件快捷方式与启动项"),
        ("work", "工作文档", "work", "文档、表格与演示文稿"),
        ("study", "学习资料", "study", "笔记、教程与电子书资料"),
        ("media", "影音图片", "media", "图片、视频与音频文件"),
        ("archive", "压缩与安装包", "archive", "压缩包与安装包"),
        ("other", "其他文件", "default", "其他桌面散落文件"),
    ];

    let mut folders = Vec::new();
    for (idx, (key, name, icon_key, desc)) in specs.into_iter().enumerate() {
        if let Some(items) = buckets.remove(key) {
            if !items.is_empty() {
                folders.push(DesktopFolderPlan {
                    id: format!("folder_{}", idx),
                    name: name.to_string(),
                    icon_key: icon_key.to_string(),
                    custom_icon_path: None,
                    description: desc.to_string(),
                    items,
                });
            }
        }
    }

    let move_total: usize = folders.iter().map(|f| f.items.len()).sum();
    let summary = if move_total == 0 {
        format!(
            "桌面无需归类（已保留 {} 个常用项目与文件夹）。",
            kept_items.len()
        )
    } else {
        format!(
            "已为您生成桌面整理方案：将 {} 项归类到 {} 个文件夹，保留 {} 项在桌面。",
            move_total,
            folders.len(),
            kept_items.len()
        )
    };

    DesktopOrganizePlan {
        plan_id: format!("plan_{}", Local::now().format("%Y%m%d_%H%M%S")),
        desktop_dir: desktop_dir.display().to_string(),
        analysis_source: "local_fallback".into(),
        folders,
        kept_items,
        total_items_scanned: scanned.len(),
        summary,
    }
}

fn normalize_icon_key(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if BUILTIN_ICON_KEYS.contains(&low.as_str()) || low == "custom" {
        low
    } else {
        "default".to_string()
    }
}

pub fn sanitize_folder_name(raw: &str) -> String {
    let mut cleaned: String = raw
        .replace("..", "")
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return "整理文件夹".to_string();
    }
    let upper = cleaned.to_ascii_uppercase();
    let reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
            | "DESKTOP.INI"
    );
    if reserved {
        format!("{}_文件夹", cleaned)
    } else {
        cleaned
    }
}

fn unique_folder_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_lowercase()) {
        return base.to_string();
    }
    for n in 2..1000 {
        let candidate = format!("{}_{}", base, n);
        if used.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    base.to_string()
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

// ============================================================================
// APPLY PLAN + PRE-MOVE BACKUP + RESTORE
// ============================================================================

fn backups_dir(install_dir: &Path) -> PathBuf {
    install_dir.join("data").join("desktop_backups")
}

fn write_backup_atomic(path: &Path, record: &DesktopBackupRecord) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(record)?;
    std::fs::write(&tmp, text)?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn resolve_folder_icon_path(
    install_dir: &Path,
    icons_dir: &Path,
    folder: &DesktopFolderPlan,
) -> Option<PathBuf> {
    if let Some(ref custom) = folder.custom_icon_path {
        let p = PathBuf::from(custom);
        if p.exists() {
            if let Ok(prepared) = prepare_custom_icon(install_dir, &p) {
                return Some(prepared);
            }
        }
    }
    let key = normalize_icon_key(&folder.icon_key);
    let candidate = icons_dir.join(format!("{}.ico", key));
    if candidate.exists() {
        Some(candidate)
    } else {
        let fallback = icons_dir.join("default.ico");
        fallback.exists().then_some(fallback)
    }
}

/// Apply a previewed (and optionally user-customized) desktop organization plan.
/// Automatically writes a layout + move backup BEFORE moving any file.
pub fn apply_desktop_plan(
    install_dir: &Path,
    plan: DesktopOrganizePlan,
) -> Result<DesktopApplyResult> {
    let desktop_dir = if plan.desktop_dir.trim().is_empty() {
        dirs::desktop_dir().ok_or_else(|| anyhow!("找不到系统桌面目录"))?
    } else {
        PathBuf::from(&plan.desktop_dir)
    };
    if !desktop_dir.exists() || !desktop_dir.is_dir() {
        bail!("目标桌面目录不存在：{}", desktop_dir.display());
    }
    let canonical_desktop = std::fs::canonicalize(&desktop_dir)
        .with_context(|| format!("无法规范化桌面目录路径：{}", desktop_dir.display()))?;

    let contains_parent_dir = |p: &Path| -> bool {
        p.components().any(|c| matches!(c, Component::ParentDir))
    };
    let validate_src_containment = |src: &Path| -> Result<bool> {
        if contains_parent_dir(src)
            || src
                .to_string_lossy()
                .split(['\\', '/'])
                .any(|seg| seg == "..")
        {
            bail!("非法的桌面文件路径（包含上级目录引用）：{}", src.display());
        }
        if !src.exists() {
            return Ok(false);
        }
        let canon_src = std::fs::canonicalize(src)
            .with_context(|| format!("无法解析桌面文件路径：{}", src.display()))?;
        if !canon_src.starts_with(&canonical_desktop) || canon_src == canonical_desktop {
            bail!("非法的桌面文件路径（超出桌面目录范围）：{}", src.display());
        }
        Ok(true)
    };

    let icons_dir = ensure_folder_icons(install_dir)?;
    let b_dir = backups_dir(install_dir);
    std::fs::create_dir_all(&b_dir)?;

    let stamp = Local::now().format("%Y%m%d_%H%M%S").to_string();
    let mut backup_id = format!("backup_{}", stamp);
    let mut backup_path = b_dir.join(format!("{}.json", backup_id));
    let mut suffix = 1u32;
    while backup_path.exists() {
        backup_id = format!("backup_{}_{}", stamp, suffix);
        backup_path = b_dir.join(format!("{}.json", backup_id));
        suffix += 1;
    }

    // Sanitize & deduplicate folder targets
    let mut used_names = HashSet::new();
    let mut resolved_folders: Vec<(DesktopFolderPlan, PathBuf, bool)> = Vec::new();
    let mut created_folders: Vec<String> = Vec::new();

    for folder in plan.folders {
        if folder.items.is_empty() {
            continue;
        }
        if contains_parent_dir(Path::new(&folder.name))
            || folder.name.split(['\\', '/']).any(|seg| seg == "..")
        {
            bail!("非法的目标文件夹名称（包含上级目录引用）：{}", folder.name);
        }
        for item in &folder.items {
            let _ = validate_src_containment(Path::new(&item.src_path))?;
        }
        let clean_name = unique_folder_name(&sanitize_folder_name(&folder.name), &mut used_names);
        let target_folder = desktop_dir.join(&clean_name);
        if contains_parent_dir(&target_folder) {
            bail!("非法的目标文件夹路径：{}", target_folder.display());
        }
        let existed_before = target_folder.exists();
        if !existed_before {
            created_folders.push(target_folder.display().to_string());
        }
        let mut updated = folder;
        updated.name = clean_name;
        resolved_folders.push((updated, target_folder, existed_before));
    }

    // Capture live icon positions & registry snapshot BEFORE creating folders or moving files
    let icon_positions = capture_desktop_icon_positions();
    let reg_bags_backup_hex = capture_reg_bags_hex();

    // Build initial planned backup BEFORE moving any file
    let mut initial_moves: Vec<DesktopMoveRecord> = Vec::new();
    for (folder, target_folder, _) in &resolved_folders {
        for item in &folder.items {
            let src = PathBuf::from(&item.src_path);
            if let Some(fname) = src.file_name().and_then(|s| s.to_str()) {
                let dest = target_folder.join(fname);
                initial_moves.push(DesktopMoveRecord {
                    src_path: item.src_path.clone(),
                    dest_path: dest.display().to_string(),
                    is_dir: item.is_dir,
                });
            }
        }
    }

    let mut backup_record = DesktopBackupRecord {
        id: backup_id.clone(),
        created_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        desktop_dir: desktop_dir.display().to_string(),
        summary: format!(
            "整理前备份（共 {} 个待移动项目，{} 个新文件夹）",
            initial_moves.len(),
            created_folders.len()
        ),
        moved_count: 0,
        moves: initial_moves,
        created_folders: created_folders.clone(),
        icon_positions,
        reg_bags_backup_hex,
    };
    write_backup_atomic(&backup_path, &backup_record)?;

    // Execute folder creation, icon setup (strictly on newly created folders only), and moves
    let mut actual_moves: Vec<DesktopMoveRecord> = Vec::new();
    let mut actual_created: Vec<String> = Vec::new();
    let mut moved_count = 0usize;
    let mut failed_count = 0usize;

    for (folder, target_folder, existed_before) in &resolved_folders {
        if !existed_before {
            if let Err(e) = std::fs::create_dir_all(target_folder) {
                tracing::warn!("创建桌面文件夹失败 {}: {}", target_folder.display(), e);
                failed_count += folder.items.len();
                continue;
            }
            actual_created.push(target_folder.display().to_string());
            if let Some(ico) = resolve_folder_icon_path(install_dir, &icons_dir, folder) {
                let _ = apply_folder_icon(target_folder, &ico);
            }
        }

        for item in &folder.items {
            if is_protected_desktop_item(&item.name) {
                continue;
            }
            let src = PathBuf::from(&item.src_path);
            if !validate_src_containment(&src)? {
                continue;
            }
            let Some(fname) = src.file_name().and_then(|s| s.to_str()) else {
                failed_count += 1;
                continue;
            };
            let dest = unique_dest_path(target_folder, fname);
            if src == dest {
                continue;
            }
            if std::fs::rename(&src, &dest).is_ok() {
                moved_count += 1;
                actual_moves.push(DesktopMoveRecord {
                    src_path: src.display().to_string(),
                    dest_path: dest.display().to_string(),
                    is_dir: item.is_dir,
                });
            } else {
                failed_count += 1;
            }
        }
    }

    backup_record.moved_count = moved_count;
    backup_record.moves = actual_moves;
    backup_record.created_folders = actual_created.clone();
    backup_record.summary = format!(
        "整理了 {} 个项目到 {} 个文件夹（新创建 {} 个）",
        moved_count,
        resolved_folders.len(),
        actual_created.len()
    );
    write_backup_atomic(&backup_path, &backup_record)?;

    notify_desktop_updated(&desktop_dir);

    let output_files = if !actual_created.is_empty() {
        actual_created.clone()
    } else {
        resolved_folders
            .iter()
            .map(|(_, p, _)| p.display().to_string())
            .collect()
    };
    let summary = if failed_count > 0 {
        format!(
            "桌面整理完成：已移动 {} 个项目，{} 个因占用跳过；已自动保存恢复备份（{}）。",
            moved_count, failed_count, backup_id
        )
    } else {
        format!(
            "桌面整理完成：已安全归类 {} 个项目，已自动保存恢复备份（{}）。",
            moved_count, backup_id
        )
    };

    Ok(DesktopApplyResult {
        backup_id,
        backup_path: backup_path.display().to_string(),
        desktop_dir: desktop_dir.display().to_string(),
        moved_count,
        failed_count,
        created_folders: actual_created,
        output_files,
        output_dir: desktop_dir.display().to_string(),
        summary,
    })
}

pub fn list_desktop_backups(install_dir: &Path) -> Vec<DesktopBackupSummary> {
    let dir = backups_dir(install_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(rec) = serde_json::from_str::<DesktopBackupRecord>(&text) else {
            continue;
        };
        out.push(DesktopBackupSummary {
            id: rec.id,
            created_at: rec.created_at,
            moved_count: rec.moved_count,
            folder_count: rec.created_folders.len(),
            summary: rec.summary,
        });
    }
    out.sort_by(|a, b| b.id.cmp(&a.id));
    out
}

fn find_backup_record(install_dir: &Path, backup_id: Option<&str>) -> Result<DesktopBackupRecord> {
    let dir = backups_dir(install_dir);
    if !dir.exists() {
        bail!("尚未找到任何桌面整理备份");
    }

    if let Some(id) = backup_id.map(str::trim).filter(|s| !s.is_empty()) {
        if id.contains(['\\', '/', '.']) {
            bail!("非法的备份编号");
        }
        let direct = dir.join(format!("{}.json", id));
        if direct.exists() {
            let text = std::fs::read_to_string(&direct)?;
            return serde_json::from_str(&text).context("解析备份文件失败");
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if let Ok(rec) = serde_json::from_str::<DesktopBackupRecord>(&text) {
                        if rec.id == id {
                            return Ok(rec);
                        }
                    }
                }
            }
        }
        bail!("找不到备份记录：{}", id);
    }

    let summaries = list_desktop_backups(install_dir);
    let latest = summaries
        .first()
        .ok_or_else(|| anyhow!("尚未找到任何桌面整理备份"))?;
    find_backup_record(install_dir, Some(&latest.id))
}

/// Restore files, remove newly created empty folders (preserving pre-existing folders
/// and user-added files), and restore original desktop icon positions without moving
/// the physical mouse cursor.
pub fn restore_desktop_backup(
    install_dir: &Path,
    backup_id: Option<&str>,
) -> Result<DesktopRestoreResult> {
    let record = find_backup_record(install_dir, backup_id)?;

    let mut restored_count = 0usize;
    let mut failed_count = 0usize;
    let mut skipped_missing = 0usize;

    for m in record.moves.iter().rev() {
        let dest = PathBuf::from(&m.dest_path);
        if !dest.exists() {
            skipped_missing += 1;
            continue;
        }
        let orig_src = PathBuf::from(&m.src_path);
        let Some(parent) = orig_src.parent() else {
            failed_count += 1;
            continue;
        };
        if std::fs::create_dir_all(parent).is_err() {
            failed_count += 1;
            continue;
        }
        let actual_target = if orig_src.exists() {
            let fname = orig_src
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("restored_item");
            unique_dest_path(parent, fname)
        } else {
            orig_src
        };

        if std::fs::rename(&dest, &actual_target).is_ok() {
            restored_count += 1;
        } else {
            failed_count += 1;
        }
    }

    let mut removed_empty_folders = 0usize;
    for folder_str in record.created_folders.iter().rev() {
        let folder = PathBuf::from(folder_str);
        if !folder.exists() || !folder.is_dir() {
            continue;
        }
        let desktop_ini = folder.join("desktop.ini");
        if desktop_ini.exists() {
            clear_hidden_system_readonly(&desktop_ini);
            let _ = std::fs::remove_file(&desktop_ini);
        }
        clear_readonly_attr(&folder);
        if std::fs::remove_dir(&folder).is_ok() {
            removed_empty_folders += 1;
        }
    }

    let desktop_dir = PathBuf::from(&record.desktop_dir);
    if desktop_dir.exists() {
        notify_desktop_updated(&desktop_dir);
    }

    let positions_restored = if !record.icon_positions.is_empty() {
        #[cfg(target_os = "windows")]
        std::thread::sleep(Duration::from_millis(250));
        restore_desktop_icon_positions(&record.icon_positions)
    } else {
        0
    };

    let mut parts = vec![format!("已还原 {} 个桌面项目", restored_count)];
    if removed_empty_folders > 0 {
        parts.push(format!("清理 {} 个空归类文件夹", removed_empty_folders));
    }
    if positions_restored > 0 {
        parts.push(format!("恢复 {} 个图标位置", positions_restored));
    }
    if skipped_missing > 0 {
        parts.push(format!("跳过 {} 个已由用户移动或删除的项目", skipped_missing));
    }
    if failed_count > 0 {
        parts.push(format!("{} 个项目因占用未还原", failed_count));
    }

    Ok(DesktopRestoreResult {
        backup_id: record.id,
        restored_count,
        failed_count,
        removed_empty_folders,
        positions_restored,
        summary: format!("{}。", parts.join("，")),
    })
}

// ============================================================================
// PLATFORM BACKENDS (WINDOWS WIN32 IPC / macOS APPLESCRIPT) — ZERO MOUSE HIJACK
// ============================================================================

#[cfg(target_os = "windows")]
mod platform_desktop {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
    use winreg::RegKey;

    type HWND = isize;
    type HANDLE = isize;
    type BOOL = i32;

    const LVM_FIRST: u32 = 0x1000;
    const LVM_GETITEMCOUNT: u32 = LVM_FIRST + 4;
    const LVM_SETITEMPOSITION: u32 = LVM_FIRST + 15;
    const LVM_GETITEMPOSITION: u32 = LVM_FIRST + 16;
    const LVM_GETITEMTEXTW: u32 = LVM_FIRST + 115;

    const LVIF_TEXT: u32 = 0x0001;
    const LVS_AUTOARRANGE: isize = 0x0100;
    const GWL_STYLE: i32 = -16;

    const PROCESS_VM_OPERATION: u32 = 0x0008;
    const PROCESS_VM_READ: u32 = 0x0010;
    const PROCESS_VM_WRITE: u32 = 0x0020;
    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;

    const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFF_FFFF;

    const SHCNE_UPDATEDIR: i32 = 0x0000_1000;
    const SHCNF_PATHW: u32 = 0x0005;
    const SHCNF_FLUSH: u32 = 0x1000;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    pub(super) struct LVITEMW {
        mask: u32,
        i_item: i32,
        i_sub_item: i32,
        state: u32,
        state_mask: u32,
        psz_text: *mut u16,
        cch_text_max: i32,
        i_image: i32,
        l_param: isize,
        i_indent: i32,
        i_group_id: i32,
        c_columns: u32,
        pu_columns: *mut u32,
        pi_col_fmt: *mut i32,
        i_group: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> HWND;
        fn FindWindowExW(
            hwnd_parent: HWND,
            hwnd_child_after: HWND,
            lpsz_class: *const u16,
            lpsz_window: *const u16,
        ) -> HWND;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(HWND, isize) -> BOOL,
            l_param: isize,
        ) -> BOOL;
        fn GetWindowThreadProcessId(hwnd: HWND, lpdw_process_id: *mut u32) -> u32;
        fn SendMessageW(hwnd: HWND, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: HWND, n_index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: HWND, n_index: i32, dw_new_long: isize) -> isize;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: BOOL, dw_process_id: u32) -> HANDLE;
        fn CloseHandle(h_object: HANDLE) -> BOOL;
        fn VirtualAllocEx(
            h_process: HANDLE,
            lp_address: *mut c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut c_void;
        fn VirtualFreeEx(
            h_process: HANDLE,
            lp_address: *mut c_void,
            dw_size: usize,
            dw_free_type: u32,
        ) -> BOOL;
        fn WriteProcessMemory(
            h_process: HANDLE,
            lp_base_address: *mut c_void,
            lp_buffer: *const c_void,
            n_size: usize,
            lp_number_of_bytes_written: *mut usize,
        ) -> BOOL;
        fn ReadProcessMemory(
            h_process: HANDLE,
            lp_base_address: *const c_void,
            lp_buffer: *mut c_void,
            n_size: usize,
            lp_number_of_bytes_read: *mut usize,
        ) -> BOOL;
        fn GetFileAttributesW(lp_file_name: *const u16) -> u32;
        fn SetFileAttributesW(lp_file_name: *const u16, dw_file_attributes: u32) -> BOOL;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(w_event_id: i32, u_flags: u32, dw_item1: *const c_void, dw_item2: *const c_void);
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    unsafe extern "system" fn enum_workerw_cb(hwnd: HWND, l_param: isize) -> BOOL {
        let cls_def = to_wide("SHELLDLL_DefView");
        let cls_lv = to_wide("SysListView32");
        let def_view = FindWindowExW(hwnd, 0, cls_def.as_ptr(), std::ptr::null());
        if def_view != 0 {
            let lv = FindWindowExW(def_view, 0, cls_lv.as_ptr(), std::ptr::null());
            if lv != 0 {
                let out_ptr = l_param as *mut HWND;
                if !out_ptr.is_null() {
                    *out_ptr = lv;
                }
                return 0;
            }
        }
        1
    }

    fn find_desktop_listview() -> Option<HWND> {
        let cls_progman = to_wide("Progman");
        let cls_def = to_wide("SHELLDLL_DefView");
        let cls_lv = to_wide("SysListView32");

        unsafe {
            let progman = FindWindowW(cls_progman.as_ptr(), std::ptr::null());
            if progman != 0 {
                let def_view = FindWindowExW(progman, 0, cls_def.as_ptr(), std::ptr::null());
                if def_view != 0 {
                    let lv = FindWindowExW(def_view, 0, cls_lv.as_ptr(), std::ptr::null());
                    if lv != 0 {
                        return Some(lv);
                    }
                }
            }
            let mut found: HWND = 0;
            EnumWindows(enum_workerw_cb, &mut found as *mut HWND as isize);
            if found != 0 {
                Some(found)
            } else {
                None
            }
        }
    }

    struct RemoteBuf {
        proc_handle: HANDLE,
        ptr: *mut c_void,
    }

    impl Drop for RemoteBuf {
        fn drop(&mut self) {
            unsafe {
                if !self.ptr.is_null() {
                    VirtualFreeEx(self.proc_handle, self.ptr, 0, MEM_RELEASE);
                }
                if self.proc_handle != 0 {
                    CloseHandle(self.proc_handle);
                }
            }
        }
    }

    fn open_desktop_lv_remote(lv: HWND, alloc_bytes: usize) -> Option<(RemoteBuf, usize)> {
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(lv, &mut pid);
            if pid == 0 {
                return None;
            }
            let proc_handle = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
                0,
                pid,
            );
            if proc_handle == 0 {
                return None;
            }
            let ptr = VirtualAllocEx(
                proc_handle,
                std::ptr::null_mut(),
                alloc_bytes,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if ptr.is_null() {
                CloseHandle(proc_handle);
                return None;
            }
            let count = SendMessageW(lv, LVM_GETITEMCOUNT, 0, 0).max(0) as usize;
            Some((RemoteBuf { proc_handle, ptr }, count))
        }
    }

    fn read_lv_item_text(lv: HWND, proc_handle: HANDLE, remote_base: *mut c_void, index: usize) -> Option<String> {
        const MAX_CHARS: usize = 260;
        let item_size = std::mem::size_of::<LVITEMW>();
        let text_remote = unsafe { (remote_base as *mut u8).add(item_size + 32) } as *mut u16;

        let mut lvi: LVITEMW = unsafe { std::mem::zeroed() };
        lvi.mask = LVIF_TEXT;
        lvi.i_item = index as i32;
        lvi.i_sub_item = 0;
        lvi.psz_text = text_remote;
        lvi.cch_text_max = MAX_CHARS as i32;

        unsafe {
            if WriteProcessMemory(
                proc_handle,
                remote_base,
                &lvi as *const LVITEMW as *const c_void,
                item_size,
                std::ptr::null_mut(),
            ) == 0
            {
                return None;
            }
            let len = SendMessageW(lv, LVM_GETITEMTEXTW, index, remote_base as isize);
            if len <= 0 {
                return None;
            }
            let mut wbuf = vec![0u16; MAX_CHARS];
            if ReadProcessMemory(
                proc_handle,
                text_remote as *const c_void,
                wbuf.as_mut_ptr() as *mut c_void,
                MAX_CHARS * 2,
                std::ptr::null_mut(),
            ) == 0
            {
                return None;
            }
            let end = wbuf.iter().position(|&c| c == 0).unwrap_or(wbuf.len());
            let s = String::from_utf16_lossy(&wbuf[..end]).trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
    }

    pub fn capture_desktop_icon_positions() -> Vec<DesktopIconPos> {
        let Some(lv) = find_desktop_listview() else {
            return Vec::new();
        };
        let alloc_bytes = std::mem::size_of::<LVITEMW>() + 32 + 260 * 2 + 32;
        let Some((remote, count)) = open_desktop_lv_remote(lv, alloc_bytes) else {
            return Vec::new();
        };

        let pt_remote = unsafe { (remote.ptr as *mut u8).add(std::mem::size_of::<LVITEMW>()) } as *mut c_void;
        let mut out = Vec::with_capacity(count.min(512));

        for idx in 0..count.min(512) {
            let Some(name) = read_lv_item_text(lv, remote.proc_handle, remote.ptr, idx) else {
                continue;
            };
            unsafe {
                let ok = SendMessageW(lv, LVM_GETITEMPOSITION, idx, pt_remote as isize);
                if ok == 0 {
                    continue;
                }
                let mut pt = POINT::default();
                if ReadProcessMemory(
                    remote.proc_handle,
                    pt_remote,
                    &mut pt as *mut POINT as *mut c_void,
                    std::mem::size_of::<POINT>(),
                    std::ptr::null_mut(),
                ) != 0
                {
                    out.push(DesktopIconPos {
                        name,
                        x: pt.x,
                        y: pt.y,
                    });
                }
            }
        }
        out
    }

    pub fn restore_desktop_icon_positions(positions: &[DesktopIconPos]) -> usize {
        if positions.is_empty() {
            return 0;
        }
        let Some(lv) = find_desktop_listview() else {
            return 0;
        };
        let alloc_bytes = std::mem::size_of::<LVITEMW>() + 32 + 260 * 2 + 32;
        let Some((remote, count)) = open_desktop_lv_remote(lv, alloc_bytes) else {
            return 0;
        };

        let mut name_to_idx: HashMap<String, usize> = HashMap::new();
        for idx in 0..count.min(512) {
            if let Some(name) = read_lv_item_text(lv, remote.proc_handle, remote.ptr, idx) {
                name_to_idx.entry(name.to_lowercase()).or_insert(idx);
            }
        }
        if name_to_idx.is_empty() {
            return 0;
        }

        let orig_style = unsafe { GetWindowLongPtrW(lv, GWL_STYLE) };
        let had_auto_arrange = (orig_style & LVS_AUTOARRANGE) != 0;
        if had_auto_arrange {
            unsafe {
                SetWindowLongPtrW(lv, GWL_STYLE, orig_style & !LVS_AUTOARRANGE);
            }
        }

        let mut restored = 0usize;
        for pos in positions {
            let key = pos.name.trim().to_lowercase();
            let stem_key = Path::new(&key)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&key)
                .to_string();
            let idx_opt = name_to_idx.get(&key).or_else(|| name_to_idx.get(&stem_key));
            if let Some(&idx) = idx_opt {
                let lx = (pos.x.clamp(i16::MIN as i32, i16::MAX as i32) as i16) as u16 as usize;
                let ly = (pos.y.clamp(i16::MIN as i32, i16::MAX as i32) as i16) as u16 as usize;
                let lparam = (lx | (ly << 16)) as isize;
                let ok = unsafe { SendMessageW(lv, LVM_SETITEMPOSITION, idx, lparam) };
                if ok != 0 {
                    restored += 1;
                }
            }
        }

        if had_auto_arrange {
            unsafe {
                SetWindowLongPtrW(lv, GWL_STYLE, orig_style);
            }
        }
        restored
    }

    pub fn capture_reg_bags_hex() -> Option<String> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = hkcu
            .open_subkey_with_flags(r"Software\Microsoft\Windows\Shell\Bags\1\Desktop", KEY_READ)
            .ok()?;
        let mut map: BTreeMap<String, String> = BTreeMap::new();
        for (name, val) in key.enum_values().flatten() {
            if name.starts_with("ItemPos") || name == "FFlags" || name == "IconSize" {
                let mut hex = String::with_capacity(val.bytes.len() * 2);
                for b in val.bytes {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{:02x}", b);
                }
                map.insert(name, hex);
            }
        }
        if map.is_empty() {
            None
        } else {
            serde_json::to_string(&map).ok()
        }
    }

    pub fn apply_folder_icon(folder: &Path, ico_path: &Path) -> Result<()> {
        let ini_path = folder.join("desktop.ini");
        let content = format!(
            "[.ShellClassInfo]\r\nIconResource={},0\r\n",
            ico_path.display()
        );
        if ini_path.exists() {
            clear_hidden_system_readonly(&ini_path);
        }
        std::fs::write(&ini_path, content.as_bytes())?;

        let ini_w = to_wide(&ini_path.display().to_string());
        let folder_w = to_wide(&folder.display().to_string());
        unsafe {
            SetFileAttributesW(ini_w.as_ptr(), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
            let cur = GetFileAttributesW(folder_w.as_ptr());
            let next = if cur == INVALID_FILE_ATTRIBUTES {
                FILE_ATTRIBUTE_READONLY
            } else {
                cur | FILE_ATTRIBUTE_READONLY
            };
            SetFileAttributesW(folder_w.as_ptr(), next);
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW | SHCNF_FLUSH,
                folder_w.as_ptr() as *const c_void,
                std::ptr::null(),
            );
        }
        Ok(())
    }

    pub fn notify_desktop_updated(desktop_dir: &Path) {
        let w = to_wide(&desktop_dir.display().to_string());
        unsafe {
            SHChangeNotify(
                SHCNE_UPDATEDIR,
                SHCNF_PATHW,
                w.as_ptr() as *const c_void,
                std::ptr::null(),
            );
        }
    }

    pub fn clear_hidden_system_readonly(path: &Path) {
        let w = to_wide(&path.display().to_string());
        unsafe {
            SetFileAttributesW(w.as_ptr(), FILE_ATTRIBUTE_NORMAL);
        }
    }

    pub fn clear_readonly_attr(path: &Path) {
        let w = to_wide(&path.display().to_string());
        unsafe {
            let cur = GetFileAttributesW(w.as_ptr());
            if cur != INVALID_FILE_ATTRIBUTES {
                SetFileAttributesW(w.as_ptr(), cur & !FILE_ATTRIBUTE_READONLY);
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform_desktop {
    use super::*;

    pub fn capture_desktop_icon_positions() -> Vec<DesktopIconPos> {
        let script = r#"
tell application "Finder"
    set outList to {}
    repeat with itm in (every item of desktop)
        try
            set p to desktop position of itm
            set nm to name of itm
            set end of outList to nm & tab & (item 1 of p) & tab & (item 2 of p)
        end try
    end repeat
    set AppleScript's text item delimiters to linefeed
    return outList as text
end tell
"#;
        let Ok(out) = Command::new("osascript").args(["-e", script]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let mut res = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() == 3 {
                if let (Ok(x), Ok(y)) = (cols[1].trim().parse::<i32>(), cols[2].trim().parse::<i32>()) {
                    res.push(DesktopIconPos {
                        name: cols[0].to_string(),
                        x,
                        y,
                    });
                }
            }
        }
        res
    }

    pub fn restore_desktop_icon_positions(positions: &[DesktopIconPos]) -> usize {
        if positions.is_empty() {
            return 0;
        }
        let mut lines = Vec::with_capacity(positions.len() + 3);
        lines.push("tell application \"Finder\"".to_string());
        for p in positions {
            let esc = p.name.replace('\\', "\\\\").replace('"', "\\\"");
            lines.push(format!(
                "try\nset desktop position of item \"{}\" of desktop to {{{}, {}}}\nend try",
                esc, p.x, p.y
            ));
        }
        lines.push("end tell".to_string());
        let ok = Command::new("osascript")
            .args(["-e", &lines.join("\n")])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok { positions.len() } else { 0 }
    }

    pub fn capture_reg_bags_hex() -> Option<String> {
        None
    }

    pub fn apply_folder_icon(_folder: &Path, _ico_path: &Path) -> Result<()> {
        Ok(())
    }

    pub fn notify_desktop_updated(_desktop_dir: &Path) {}
    pub fn clear_hidden_system_readonly(_path: &Path) {}
    pub fn clear_readonly_attr(_path: &Path) {}
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod platform_desktop {
    use super::*;

    pub fn capture_desktop_icon_positions() -> Vec<DesktopIconPos> {
        Vec::new()
    }
    pub fn restore_desktop_icon_positions(_positions: &[DesktopIconPos]) -> usize {
        0
    }
    pub fn capture_reg_bags_hex() -> Option<String> {
        None
    }
    pub fn apply_folder_icon(_folder: &Path, _ico_path: &Path) -> Result<()> {
        Ok(())
    }
    pub fn notify_desktop_updated(_desktop_dir: &Path) {}
    pub fn clear_hidden_system_readonly(_path: &Path) {}
    pub fn clear_readonly_attr(_path: &Path) {}
}

use platform_desktop::*;

// ============================================================================
// UNIT TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_folder_icons_writes_valid_windows_ico_headers() {
        let base = std::env::temp_dir().join(format!("e2agy_ico_test_{}", rand::random::<u32>()));
        let icons_dir = ensure_folder_icons(&base).unwrap();
        for key in BUILTIN_ICON_KEYS {
            let p = icons_dir.join(format!("{}.ico", key));
            assert!(p.exists(), "missing icon {}", key);
            let bytes = std::fs::read(&p).unwrap();
            // ICONDIR: 00 00 01 00 01 00
            assert_eq!(&bytes[0..6], &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]);
            // ICONDIRENTRY: 48x48, 32-bit
            assert_eq!(bytes[6], 48);
            assert_eq!(bytes[7], 48);
            assert_eq!(u16::from_le_bytes([bytes[12], bytes[13]]), 32);
            // Exact expected size: 6 + 16 + 40 + 48*48*4 + 48*8 = 9662 bytes
            assert_eq!(bytes.len(), 9662);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_agy_fenced_json_validates_paths_and_protects_assistant() {
        let desktop = PathBuf::from(r"C:\Users\Demo\Desktop");
        let scanned = vec![
            DesktopItemPlan {
                id: "item_0".into(),
                name: "Antigravity AI 助手.lnk".into(),
                src_path: desktop.join("Antigravity AI 助手.lnk").display().to_string(),
                item_kind: "app".into(),
                ext: "lnk".into(),
                is_shortcut: true,
                is_dir: false,
                app_target: Some("Easy2AGY.exe".into()),
                size_bytes: 1024,
                size_label: "1 KB".into(),
                grid_col: None,
                grid_row: None,
            },
            DesktopItemPlan {
                id: "item_1".into(),
                name: "WeChat.lnk".into(),
                src_path: desktop.join("WeChat.lnk").display().to_string(),
                item_kind: "app".into(),
                ext: "lnk".into(),
                is_shortcut: true,
                is_dir: false,
                app_target: Some("WeChat.exe".into()),
                size_bytes: 1024,
                size_label: "1 KB".into(),
                grid_col: None,
                grid_row: None,
            },
            DesktopItemPlan {
                id: "item_2".into(),
                name: "报销单.xlsx".into(),
                src_path: desktop.join("报销单.xlsx").display().to_string(),
                item_kind: "doc".into(),
                ext: "xlsx".into(),
                is_shortcut: false,
                is_dir: false,
                app_target: None,
                size_bytes: 2048,
                size_label: "2 KB".into(),
                grid_col: None,
                grid_row: None,
            },
        ];

        let raw = r#"
好的，这是整理方案：
```json
{
  "summary": "已按软件和文档分类",
  "folders": [
    {
      "name": "常用软件",
      "icon_key": "apps",
      "description": "社交与办公软件",
      "item_ids": ["item_0", "item_1", "hallucinated_999"]
    },
    {
      "name": "bad:name*?",
      "icon_key": "invalid_key",
      "item_ids": ["item_1"]
    }
  ],
  "kept_ids": []
}
```
"#;

        let plan = parse_agy_plan_json(raw, &desktop, &scanned).unwrap();
        assert_eq!(plan.analysis_source, "agy_cli");
        assert_eq!(plan.folders.len(), 1);
        assert_eq!(plan.folders[0].name, "常用软件");
        assert_eq!(plan.folders[0].items.len(), 1);
        assert_eq!(plan.folders[0].items[0].id, "item_1");
        // Protected item_0 and unmapped item_2 must remain in kept_items
        let kept_ids: Vec<&str> = plan.kept_items.iter().map(|i| i.id.as_str()).collect();
        assert!(kept_ids.contains(&"item_0"));
        assert!(kept_ids.contains(&"item_2"));
    }

    #[test]
    fn local_fallback_classifies_apps_docs_media_and_protects_assistant() {
        let base = std::env::temp_dir().join(format!("e2agy_fb_test_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("Antigravity AI 助手.lnk"), b"lnk").unwrap();
        std::fs::write(base.join("Chrome.lnk"), b"lnk").unwrap();
        std::fs::write(base.join("工作计划.docx"), b"doc").unwrap();
        std::fs::write(base.join("全家福.jpg"), b"jpg").unwrap();
        std::fs::write(base.join("backup.zip"), b"zip").unwrap();

        let plan = analyze_desktop_in_dir(&base, &base, None, false, false);
        assert_eq!(plan.analysis_source, "local_fallback");
        assert_eq!(plan.total_items_scanned, 5);
        assert_eq!(plan.kept_items.len(), 1);
        assert_eq!(plan.kept_items[0].name, "Antigravity AI 助手.lnk");
        assert!(plan.folders.iter().any(|f| f.name == "常用软件" && f.items.len() == 1));
        assert!(plan.folders.iter().any(|f| f.name == "工作文档" && f.items.len() == 1));
        assert!(plan.folders.iter().any(|f| f.name == "影音图片" && f.items.len() == 1));
        assert!(plan.folders.iter().any(|f| f.name == "压缩与安装包" && f.items.len() == 1));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn apply_and_restore_full_roundtrip_preserves_existing_folder_and_skips_missing() {
        let root = std::env::temp_dir().join(format!("e2agy_roundtrip_{}", rand::random::<u32>()));
        let install_dir = root.join("app");
        let desktop_dir = root.join("desktop");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&desktop_dir).unwrap();

        // Pre-existing folder with custom file and desktop.ini that MUST NOT be touched or deleted
        let pre_existing = desktop_dir.join("已有工作");
        std::fs::create_dir_all(&pre_existing).unwrap();
        std::fs::write(pre_existing.join("旧文件.txt"), b"keep").unwrap();
        std::fs::write(pre_existing.join("desktop.ini"), b"custom_ini").unwrap();

        // Loose files on desktop
        std::fs::write(desktop_dir.join("Antigravity AI 助手.lnk"), b"protected").unwrap();
        std::fs::write(desktop_dir.join("新报告.docx"), b"report").unwrap();
        std::fs::write(desktop_dir.join("照片.png"), b"pic").unwrap();
        std::fs::write(desktop_dir.join("歌曲.mp3"), b"mp3").unwrap();

        let scanned = scan_desktop_items(&desktop_dir, false);
        let item_report = scanned.iter().find(|i| i.name == "新报告.docx").unwrap().clone();
        let item_pic = scanned.iter().find(|i| i.name == "照片.png").unwrap().clone();
        let item_mp3 = scanned.iter().find(|i| i.name == "歌曲.mp3").unwrap().clone();

        let plan = DesktopOrganizePlan {
            plan_id: "test_plan".into(),
            desktop_dir: desktop_dir.display().to_string(),
            analysis_source: "local_fallback".into(),
            folders: vec![
                DesktopFolderPlan {
                    id: "f1".into(),
                    name: "已有工作".into(),
                    icon_key: "work".into(),
                    custom_icon_path: None,
                    description: "合并到已有文件夹".into(),
                    items: vec![item_report],
                },
                DesktopFolderPlan {
                    id: "f2".into(),
                    name: "新建影音".into(),
                    icon_key: "media".into(),
                    custom_icon_path: None,
                    description: "新文件夹".into(),
                    items: vec![item_pic, item_mp3],
                },
            ],
            kept_items: Vec::new(),
            total_items_scanned: scanned.len(),
            summary: "test".into(),
        };

        let apply_res = apply_desktop_plan(&install_dir, plan).unwrap();
        assert_eq!(apply_res.moved_count, 3);
        assert_eq!(apply_res.failed_count, 0);
        // Only "新建影音" should be in created_folders; pre-existing "已有工作" must NOT!
        assert_eq!(apply_res.created_folders.len(), 1);
        assert!(apply_res.created_folders[0].ends_with("新建影音"));
        // Pre-existing desktop.ini must not be overwritten
        assert_eq!(
            std::fs::read_to_string(pre_existing.join("desktop.ini")).unwrap(),
            "custom_ini"
        );
        // Newly created folder has desktop.ini (on Windows) and backup JSON exists
        assert!(Path::new(&apply_res.backup_path).exists());
        assert!(desktop_dir.join("已有工作").join("新报告.docx").exists());
        assert!(desktop_dir.join("新建影音").join("照片.png").exists());
        assert!(desktop_dir.join("新建影音").join("歌曲.mp3").exists());
        assert!(desktop_dir.join("Antigravity AI 助手.lnk").exists());

        // Simulate user deleting one moved file before restoring -> restore must gracefully skip it
        std::fs::remove_file(desktop_dir.join("新建影音").join("歌曲.mp3")).unwrap();

        let backups = list_desktop_backups(&install_dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].id, apply_res.backup_id);

        let restore_res = restore_desktop_backup(&install_dir, Some(&apply_res.backup_id)).unwrap();
        assert_eq!(restore_res.restored_count, 2);
        assert_eq!(restore_res.failed_count, 0);
        assert_eq!(restore_res.removed_empty_folders, 1);
        assert!(desktop_dir.join("新报告.docx").exists());
        assert!(desktop_dir.join("照片.png").exists());
        assert!(!desktop_dir.join("新建影音").exists());
        // Pre-existing folder and its files remain untouched
        assert!(pre_existing.exists());
        assert!(pre_existing.join("旧文件.txt").exists());
        assert!(pre_existing.join("desktop.ini").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_folder_name_handles_reserved_and_illegal_chars() {
        assert_eq!(sanitize_folder_name("../工作:计划*?.|"), "工作计划");
        assert_eq!(sanitize_folder_name("CON"), "CON_文件夹");
        assert_eq!(sanitize_folder_name("desktop.ini"), "desktop.ini_文件夹");
        assert_eq!(sanitize_folder_name("..."), "整理文件夹");
    }

    #[test]
    fn apply_desktop_plan_rejects_parent_dir_escape() {
        let root = std::env::temp_dir().join(format!("e2agy_escape_{}", rand::random::<u32>()));
        let install_dir = root.join("app");
        let desktop_dir = root.join("desktop");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&desktop_dir).unwrap();

        let outside_file = root.join("secret.txt");
        std::fs::write(&outside_file, b"sensitive").unwrap();
        let escaped_src = desktop_dir.join("..").join("secret.txt");

        let plan = DesktopOrganizePlan {
            plan_id: "escape_plan".into(),
            desktop_dir: desktop_dir.display().to_string(),
            analysis_source: "local_fallback".into(),
            folders: vec![DesktopFolderPlan {
                id: "f1".into(),
                name: "整理".into(),
                icon_key: "work".into(),
                custom_icon_path: None,
                description: "test".into(),
                items: vec![DesktopItemPlan {
                    id: "item_0".into(),
                    name: "secret.txt".into(),
                    src_path: escaped_src.display().to_string(),
                    item_kind: "doc".into(),
                    ext: "txt".into(),
                    is_shortcut: false,
                    is_dir: false,
                    app_target: None,
                    size_bytes: 9,
                    size_label: "9 B".into(),
                    grid_col: None,
                    grid_row: None,
                }],
            }],
            kept_items: Vec::new(),
            total_items_scanned: 1,
            summary: "test".into(),
        };

        let res = apply_desktop_plan(&install_dir, plan);
        assert!(res.is_err());
        assert!(outside_file.exists());
        assert!(!desktop_dir.join("整理").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_lvitemw_64bit_layout_and_png_custom_icon_conversion() {
        assert_eq!(std::mem::size_of::<platform_desktop::LVITEMW>(), 88);

        let root = std::env::temp_dir().join(format!("e2agy_png_ico_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&root).unwrap();
        // Minimal valid 1x1 red RGBA PNG
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99,
            0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let png_path = root.join("sample.png");
        std::fs::write(&png_path, png_bytes).unwrap();

        let ico_path = prepare_custom_icon(&root, &png_path).unwrap();
        assert!(ico_path.exists());
        let ico_bytes = std::fs::read(&ico_path).unwrap();
        assert_eq!(&ico_bytes[0..6], &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]);
        assert_eq!(ico_bytes.len(), 9662);

        let _ = std::fs::remove_dir_all(&root);
    }
}
