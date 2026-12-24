use crate::config::PresetConfig;
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC_V2: &[u8; 8] = b"E2AGYB02";
const FOOTER_LEN_V2: u64 = 40;
const BUNDLE_VERSION_V2: u32 = 2;
const FLAG_OBFUSCATED_JSON: u32 = 1 << 0;
const FLAG_HAS_MIHOMO_ZIP: u32 = 1 << 1;
const FLAG_HAS_APP_ZIP: u32 = 1 << 2;

const OBF_KEY: &[u8] = b"Easy2AGY-Family-Preset-Key-2026!";

/// Trailer layout for V2 standalone installer (`Easy2AGY-Setup.exe`):
/// `[base PE bytes][optional app_zip][optional mihomo_zip][obfuscated preset_json][40-byte footer]`
/// Footer:
/// - `[0..8]`   magic `b"E2AGYB02"`
/// - `[8..12]`  version `u32` LE (= 2)
/// - `[12..16]` flags `u32` LE
/// - `[16..24]` app_zip_len `u64` LE
/// - `[24..32]` mihomo_zip_len `u64` LE
/// - `[32..40]` json_len `u64` LE
#[derive(Debug, Clone)]
pub struct BundleMeta {
    pub base_exe_len: u64,
    pub app_offset: u64,
    pub app_len: u64,
    pub mihomo_offset: u64,
    pub mihomo_len: u64,
    pub preset: PresetConfig,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PackStats {
    pub output_path: String,
    pub total_bytes: u64,
    pub embedded_app: bool,
    pub app_bytes: u64,
    pub embedded_mihomo: bool,
    pub mihomo_bytes: u64,
}

fn xor_transform(data: &[u8]) -> Vec<u8> {
    data.iter()
        .enumerate()
        .map(|(i, b)| b ^ OBF_KEY[i % OBF_KEY.len()])
        .collect()
}

pub fn read_bundle_meta(exe_path: &Path) -> Result<Option<BundleMeta>> {
    let mut file = File::open(exe_path)
        .with_context(|| format!("无法打开可执行文件: {}", exe_path.display()))?;
    let total_len = file.metadata()?.len();
    if total_len < FOOTER_LEN_V2 {
        return Ok(None);
    }

    file.seek(SeekFrom::End(-(FOOTER_LEN_V2 as i64)))?;
    let mut footer = [0u8; 40];
    file.read_exact(&mut footer)?;

    if &footer[0..8] != MAGIC_V2 {
        return Ok(None);
    }

    let version = u32::from_le_bytes(footer[8..12].try_into().unwrap());
    if version != BUNDLE_VERSION_V2 {
        bail!("不支持的安装包格式版本: {}", version);
    }
    let flags = u32::from_le_bytes(footer[12..16].try_into().unwrap());
    let app_len = u64::from_le_bytes(footer[16..24].try_into().unwrap());
    let mihomo_len = u64::from_le_bytes(footer[24..32].try_into().unwrap());
    let json_len = u64::from_le_bytes(footer[32..40].try_into().unwrap());

    let payload_total = app_len
        .checked_add(mihomo_len)
        .and_then(|v| v.checked_add(json_len))
        .and_then(|v| v.checked_add(FOOTER_LEN_V2))
        .context("安装包尾部长度溢出")?;
    if payload_total > total_len || json_len > 16 * 1024 * 1024 {
        bail!("安装包附加数据损坏");
    }

    let base_exe_len = total_len - payload_total;
    let app_offset = base_exe_len;
    let mihomo_offset = app_offset + app_len;
    let json_offset = mihomo_offset + mihomo_len;

    file.seek(SeekFrom::Start(json_offset))?;
    let mut raw_json = vec![0u8; json_len as usize];
    file.read_exact(&mut raw_json)?;

    let json_bytes = if (flags & FLAG_OBFUSCATED_JSON) != 0 {
        xor_transform(&raw_json)
    } else {
        raw_json
    };

    let preset: PresetConfig =
        serde_json::from_slice(&json_bytes).context("解析内嵌预设配置失败")?;

    Ok(Some(BundleMeta {
        base_exe_len,
        app_offset,
        app_len: if (flags & FLAG_HAS_APP_ZIP) != 0 {
            app_len
        } else {
            0
        },
        mihomo_offset,
        mihomo_len: if (flags & FLAG_HAS_MIHOMO_ZIP) != 0 {
            mihomo_len
        } else {
            0
        },
        preset,
    }))
}

pub fn extract_embedded_app_exe(installer_exe: &Path, dest_exe: &Path) -> Result<bool> {
    let Some(meta) = read_bundle_meta(installer_exe)? else {
        return Ok(false);
    };
    if meta.app_len == 0 {
        return Ok(false);
    }
    let mut src = File::open(installer_exe)
        .with_context(|| format!("无法读取安装包文件：{}", installer_exe.display()))?;
    src.seek(SeekFrom::Start(meta.app_offset))?;
    let mut zip_bytes = Vec::with_capacity(meta.app_len as usize);
    src.take(meta.app_len).read_to_end(&mut zip_bytes)?;
    extract_first_exe_from_zip_reader(std::io::Cursor::new(zip_bytes), dest_exe)?;
    Ok(true)
}

pub fn extract_embedded_mihomo_zip(exe_path: &Path, dest_zip: &Path) -> Result<bool> {
    let Some(meta) = read_bundle_meta(exe_path)? else {
        return Ok(false);
    };
    if meta.mihomo_len == 0 {
        return Ok(false);
    }
    extract_slice(exe_path, meta.mihomo_offset, meta.mihomo_len, dest_zip)?;
    Ok(true)
}

fn extract_slice(src_path: &Path, offset: u64, len: u64, dest_path: &Path) -> Result<()> {
    let mut src = File::open(src_path)?;
    src.seek(SeekFrom::Start(offset))?;
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut dst = File::create(dest_path)?;
    let mut limited = src.take(len);
    std::io::copy(&mut limited, &mut dst)?;
    Ok(())
}

pub fn extract_first_exe_from_zip(zip_path: &Path, dest_exe: &Path) -> Result<()> {
    let file = File::open(zip_path)?;
    extract_first_exe_from_zip_reader(file, dest_exe)
}

fn extract_first_exe_from_zip_reader<R: Read + Seek>(reader: R, dest_exe: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(reader).context("内嵌程序压缩包损坏")?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let low = entry.name().to_ascii_lowercase();
        let matched = if cfg!(target_os = "windows") {
            low.ends_with(".exe")
        } else {
            !entry.is_dir()
        };
        if matched {
            if let Some(parent) = dest_exe.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut payload = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut payload)?;
            write_exe_resilient(dest_exe, &payload)?;
            return Ok(());
        }
    }
    bail!("压缩包中未找到可执行文件");
}

/// Write an executable safely with retries to handle transient Windows Defender scan locks
/// or an older running instance occupying `dest_exe`.
fn write_exe_resilient(dest_exe: &Path, bytes: &[u8]) -> Result<()> {
    let mut last_err = anyhow::anyhow!("写入目标文件失败");
    for attempt in 0..6 {
        if dest_exe.exists() {
            if std::fs::remove_file(dest_exe).is_err() {
                // On Windows, a running EXE can still be renamed out of the way!
                let old_path = dest_exe.with_extension(format!("old_{}.bak", attempt));
                let _ = std::fs::remove_file(&old_path);
                let _ = std::fs::rename(dest_exe, &old_path);
            }
        }

        match std::fs::write(dest_exe, bytes) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(dest_exe, std::fs::Permissions::from_mode(0o755));
                }
                return Ok(());
            }
            Err(e) => {
                last_err = anyhow::Error::new(e);
                std::thread::sleep(std::time::Duration::from_millis(280));
            }
        }
    }
    Err(last_err.context(format!(
        "无法写入 {}（可能被安全软件实时扫描锁定或旧版程序正在运行，请稍后重试或添加到信任区）",
        dest_exe.display()
    )))
}

/// Pack `Easy2AGY-Setup.exe` + `Easy2AGY.exe` (zipped) + optional `mihomo.zip` + `preset` into one standalone installer EXE.
pub fn write_packed_installer(
    setup_base_exe: &Path,
    out_exe: &Path,
    preset: &PresetConfig,
    app_zip_path: Option<&Path>,
    mihomo_zip_path: Option<&Path>,
) -> Result<PackStats> {
    let existing = read_bundle_meta(setup_base_exe)?;
    let base_len = match existing {
        Some(m) => m.base_exe_len,
        None => std::fs::metadata(setup_base_exe)?.len(),
    };

    if let Some(parent) = out_exe.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_out = out_exe.with_extension("exe.packing");
    let mut app_len: u64 = 0;
    let mut mihomo_len: u64 = 0;

    {
        let src = File::open(setup_base_exe)?;
        let mut dst = File::create(&tmp_out)?;
        let mut limited = src.take(base_len);
        std::io::copy(&mut limited, &mut dst)?;

        let mut flags = FLAG_OBFUSCATED_JSON;

        if let Some(ap) = app_zip_path {
            let mut af = File::open(ap)
                .with_context(|| format!("无法读取 Easy2AGY.exe 压缩包: {}", ap.display()))?;
            app_len = std::io::copy(&mut af, &mut dst)?;
            if app_len > 0 {
                flags |= FLAG_HAS_APP_ZIP;
            }
        }

        if let Some(mp) = mihomo_zip_path {
            let mut mf = File::open(mp)
                .with_context(|| format!("无法读取 Mihomo 压缩包: {}", mp.display()))?;
            mihomo_len = std::io::copy(&mut mf, &mut dst)?;
            if mihomo_len > 0 {
                flags |= FLAG_HAS_MIHOMO_ZIP;
            }
        }

        let json_plain = serde_json::to_vec(preset)?;
        let json_obf = xor_transform(&json_plain);
        let json_len = json_obf.len() as u64;
        dst.write_all(&json_obf)?;

        let mut footer = [0u8; 40];
        footer[0..8].copy_from_slice(MAGIC_V2);
        footer[8..12].copy_from_slice(&BUNDLE_VERSION_V2.to_le_bytes());
        footer[12..16].copy_from_slice(&flags.to_le_bytes());
        footer[16..24].copy_from_slice(&app_len.to_le_bytes());
        footer[24..32].copy_from_slice(&mihomo_len.to_le_bytes());
        footer[32..40].copy_from_slice(&json_len.to_le_bytes());
        dst.write_all(&footer)?;
        dst.flush()?;
    }

    if out_exe.exists() {
        std::fs::remove_file(out_exe)?;
    }
    std::fs::rename(&tmp_out, out_exe)?;
    let total_bytes = std::fs::metadata(out_exe)?.len();

    Ok(PackStats {
        output_path: out_exe.display().to_string(),
        total_bytes,
        embedded_app: app_len > 0,
        app_bytes: app_len,
        embedded_mihomo: mihomo_len > 0,
        mihomo_bytes: mihomo_len,
    })
}

pub fn zip_single_exe(input_path: &Path, entry_name: &str, out_zip: &Path) -> Result<()> {
    let ext = input_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "zip" {
        std::fs::copy(input_path, out_zip)?;
        return Ok(());
    }
    let file = File::create(out_zip)?;
    let mut zip_writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(6));
    zip_writer.start_file(entry_name, options)?;
    let mut src = File::open(input_path)?;
    std::io::copy(&mut src, &mut zip_writer)?;
    zip_writer.finish()?;
    Ok(())
}

pub fn load_preset(exe_path: &Path, install_dir: Option<&Path>) -> (PresetConfig, bool, bool) {
    if let Some(exe_dir) = exe_path.parent() {
        let sidecar = exe_dir.join("preset.json");
        if let Ok(text) = std::fs::read_to_string(&sidecar) {
            if let Ok(p) = serde_json::from_str::<PresetConfig>(&text) {
                let has_mihomo = read_bundle_meta(exe_path)
                    .ok()
                    .flatten()
                    .map(|m| m.mihomo_len > 0)
                    .unwrap_or(false)
                    || exe_dir.join("mihomo.zip").exists()
                    || exe_dir.join("mihomo.exe").exists();
                let has_sub = !p.subscription_url.trim().is_empty();
                return (p, has_sub, has_mihomo);
            }
        }
    }

    if let Ok(Some(meta)) = read_bundle_meta(exe_path) {
        let has_sub = !meta.preset.subscription_url.trim().is_empty();
        return (meta.preset, has_sub, meta.mihomo_len > 0);
    }

    if let Some(dir) = install_dir {
        let saved = dir.join("data").join("preset.json");
        if let Ok(text) = std::fs::read_to_string(&saved) {
            if let Ok(p) = serde_json::from_str::<PresetConfig>(&text) {
                let has_sub = !p.subscription_url.trim().is_empty();
                return (p, has_sub, false);
            }
        }
    }

    (PresetConfig::default(), false, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_pack_extract_and_repack_roundtrip() {
        let dir = std::env::temp_dir().join(format!("easy2agy_v2_test_{}", rand::random::<u32>()));
        std::fs::create_dir_all(&dir).unwrap();

        let base = dir.join("setup.exe");
        let base_bytes = b"MZ_SETUP_BASE_EXE_1234567890".to_vec();
        std::fs::write(&base, &base_bytes).unwrap();

        let app_raw = dir.join("Easy2AGY.exe");
        std::fs::write(&app_raw, b"MZ_APP_BINARY_CONTENT").unwrap();
        let app_zip = dir.join("app.zip");
        zip_single_exe(&app_raw, "Easy2AGY.exe", &app_zip).unwrap();

        let mihomo_zip = dir.join("mihomo.zip");
        std::fs::write(&mihomo_zip, b"PK\x03\x04FAKE_MIHOMO").unwrap();

        let mut p1 = PresetConfig::default();
        p1.app_title = "给妈妈的AI助手".to_string();
        p1.subscription_url = "https://sub.example.com/clash?token=abc".to_string();

        let out1 = dir.join("installer1.exe");
        let st1 = write_packed_installer(&base, &out1, &p1, Some(&app_zip), Some(&mihomo_zip)).unwrap();
        assert!(st1.embedded_app);
        assert!(st1.embedded_mihomo);

        let meta1 = read_bundle_meta(&out1).unwrap().expect("meta1");
        assert_eq!(meta1.base_exe_len, base_bytes.len() as u64);
        assert_eq!(meta1.preset.app_title, "给妈妈的AI助手");

        let extracted_app = dir.join("out_app.exe");
        assert!(extract_embedded_app_exe(&out1, &extracted_app).unwrap());
        assert_eq!(std::fs::read(&extracted_app).unwrap(), b"MZ_APP_BINARY_CONTENT");

        // Re-pack from already packed installer strips old trailer cleanly
        let out2 = dir.join("installer2.exe");
        write_packed_installer(&out1, &out2, &p1, Some(&app_zip), None).unwrap();
        let meta2 = read_bundle_meta(&out2).unwrap().expect("meta2");
        assert_eq!(meta2.base_exe_len, base_bytes.len() as u64);
        assert_eq!(meta2.mihomo_len, 0);
        assert!(meta2.app_len > 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
