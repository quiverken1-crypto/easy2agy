use crate::antigravity::{compare_semver, detect_local_antigravity, AntigravityReleaseInfo};
use crate::config::{redact_url, LocalState, PresetConfig};
use crate::mihomo::MihomoManager;
use crate::win_sys::{detect_running_processes, get_free_space_gb, read_current_system_proxy};
use chrono::Local;
use serde::Serialize;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticItem {
    pub id: String,
    pub title: String,
    /// "ok" | "warn" | "error"
    pub status: String,
    pub summary: String,
    pub detail: String,
    pub fix_action: Option<String>,
    pub fix_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiagnosticReport {
    pub timestamp: String,
    pub overall_status: String,
    pub overall_headline: String,
    pub exit_country: Option<String>,
    pub items: Vec<DiagnosticItem>,
    pub shareable_text: String,
}

const BLOCKED_COUNTRIES: &[&str] = &["HK", "MO", "CN", "RU", "IR", "KP", "BY", "CU", "SY"];

/// Lightweight connectivity probe through the local Mihomo proxy for background auto-heal watchdog.
pub async fn quick_probe_google(proxy_port: u16) -> Option<u64> {
    let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", proxy_port)).ok()?;
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    let t0 = Instant::now();
    let resp = client
        .get("https://www.gstatic.com/generate_204")
        .send()
        .await
        .ok()?;
    if resp.status().is_success() || resp.status().as_u16() == 204 {
        Some(t0.elapsed().as_millis() as u64)
    } else {
        None
    }
}

pub async fn run_full_diagnostics(
    install_dir: &Path,
    preset: &PresetConfig,
    state: Option<&LocalState>,
    mihomo: &mut MihomoManager,
    latest_release: Option<&AntigravityReleaseInfo>,
) -> DiagnosticReport {
    let mut items = Vec::new();
    let mut exit_country: Option<String> = None;

    // 1. Local domestic internet check (direct, no proxy)
    let direct_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build();
    let cn_ok = if let Ok(c) = &direct_client {
        let t0 = Instant::now();
        let res = c.get("https://connect.rom.miui.com/generate_204").send().await;
        match res {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 204 => {
                Some(t0.elapsed().as_millis() as u64)
            }
            _ => {
                let t1 = Instant::now();
                match c.get("https://www.baidu.com").send().await {
                    Ok(_) => Some(t1.elapsed().as_millis() as u64),
                    Err(_) => None,
                }
            }
        }
    } else {
        None
    };

    if let Some(ms) = cn_ok {
        items.push(DiagnosticItem {
            id: "internet_cn".into(),
            title: "1. 电脑本地网络".into(),
            status: "ok".into(),
            summary: format!("联网正常（国内响应 {} ms）", ms),
            detail: "您的电脑 Wi-Fi / 网线工作正常。".into(),
            fix_action: None,
            fix_label: None,
        });
    } else {
        items.push(DiagnosticItem {
            id: "internet_cn".into(),
            title: "1. 电脑本地网络".into(),
            status: "error".into(),
            summary: "电脑当前似乎没有联网".into(),
            detail: "无法访问国内测试网站，请先检查电脑右下角的 Wi-Fi 或网线是否已连接。".into(),
            fix_action: None,
            fix_label: None,
        });
    }

    // 2. Mihomo core / external proxy health
    let mihomo_status = mihomo.query_status().await;
    let ext_proxy = if !mihomo_status.running {
        crate::win_sys::detect_active_external_proxy()
    } else {
        None
    };
    if mihomo_status.running {
        items.push(DiagnosticItem {
            id: "mihomo_core".into(),
            title: "2. 加速内核状态".into(),
            status: "ok".into(),
            summary: format!(
                "运行正常（端口 {}，内核 {}）",
                mihomo_status.mixed_port,
                mihomo_status.mihomo_version.as_deref().unwrap_or("Mihomo")
            ),
            detail: "内置 Clash (Mihomo) 加速引擎工作正常。".into(),
            fix_action: None,
            fix_label: None,
        });
    } else if let Some(ref ext) = ext_proxy {
        items.push(DiagnosticItem {
            id: "mihomo_core".into(),
            title: "2. 加速内核状态".into(),
            status: "ok".into(),
            summary: format!("已自动避让并复用 {}", ext.app_name),
            detail: format!(
                "检测到本机已运行 {}（{}），内置加速自动休眠以避免冲突。",
                ext.app_name, ext.server
            ),
            fix_action: None,
            fix_label: None,
        });
    } else {
        let exe_exists = mihomo.core_exe_path().exists();
        items.push(DiagnosticItem {
            id: "mihomo_core".into(),
            title: "2. 加速内核状态".into(),
            status: "error".into(),
            summary: if exe_exists {
                "加速引擎尚未启动".into()
            } else {
                "加速内核文件缺失（可能被杀毒软件误拦截）".into()
            },
            detail: if exe_exists {
                "点击右侧「一键修复」即可重新拉起加速引擎。".into()
            } else {
                "如果安装了 360、火绒或电脑管家，请将本程序目录添加到信任区，再点「一键修复」。".into()
            },
            fix_action: Some("restart_proxy".into()),
            fix_label: Some("重新启动加速".into()),
        });
    }

    // 3. Subscription cache & userinfo check
    let sub_url = state
        .map(|s| s.effective_subscription_url(preset))
        .unwrap_or_else(|| preset.subscription_url.clone());
    let provider_exists = mihomo.provider_path().exists();
    let userinfo = state.and_then(|s| s.sub_userinfo.as_ref());

    if !mihomo_status.running && ext_proxy.is_some() {
        let ext_name = ext_proxy
            .as_ref()
            .map(|e| e.app_name.as_str())
            .unwrap_or("外部代理");
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "ok".into(),
            summary: format!("已由本机 {} 托管订阅与节点", ext_name),
            detail: "当前处于和平共存模式，直接使用您本机代理软件的订阅与节点，不重复加载内置节点。".into(),
            fix_action: None,
            fix_label: None,
        });
    } else if sub_url.trim().is_empty() && !provider_exists {
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "error".into(),
            summary: "尚未配置订阅链接".into(),
            detail: "当前没有预设订阅链接，请在「设置」里填写订阅链接或联系家人重新发送专属包。".into(),
            fix_action: None,
            fix_label: None,
        });
    } else if let Some(info) = userinfo.filter(|i| i.is_expired()) {
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "error".into(),
            summary: "订阅套餐已过期".into(),
            detail: format!("{}。请联系家人续费或更换新的订阅链接。", info.summary_cn()),
            fix_action: Some("update_sub".into()),
            fix_label: Some("重新刷新订阅".into()),
        });
    } else if let Some(info) = userinfo.filter(|i| i.is_out_of_traffic()) {
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "error".into(),
            summary: "订阅流量已用完".into(),
            detail: format!("{}。请联系家人重置流量或更换订阅链接。", info.summary_cn()),
            fix_action: Some("update_sub".into()),
            fix_label: Some("重新刷新订阅".into()),
        });
    } else if !provider_exists || (mihomo_status.running && mihomo_status.total_node_count == 0) {
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "error".into(),
            summary: "暂无可用节点".into(),
            detail: "未能加载到有效节点，可能是订阅链接失效或上次下载中断。".into(),
            fix_action: Some("update_sub".into()),
            fix_label: Some("更新订阅".into()),
        });
    } else if mihomo_status.only_blocked_regions {
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "warn".into(),
            summary: format!(
                "共 {} 个节点，但未找到日本/新加坡/美国等地区节点",
                mihomo_status.total_node_count
            ),
            detail: "Google Antigravity 不支持香港/澳门等地区。建议联系家人更换包含美国、日本、新加坡或台湾节点的订阅。".into(),
            fix_action: Some("update_sub".into()),
            fix_label: Some("刷新订阅".into()),
        });
    } else {
        let info_str = userinfo.map(|i| i.summary_cn()).unwrap_or_else(|| "订阅正常".into());
        items.push(DiagnosticItem {
            id: "subscription".into(),
            title: "3. Clash 订阅配置".into(),
            status: "ok".into(),
            summary: format!(
                "已就绪（{} 个支持地区节点 / 共 {} 个）",
                mihomo_status.eligible_node_count, mihomo_status.total_node_count
            ),
            detail: format!(
                "当前线路：{} · {}",
                mihomo_status.active_node.as_deref().unwrap_or("自动优选"),
                info_str
            ),
            fix_action: None,
            fix_label: None,
        });
    }

    // 4 & 5. Proxy exit country & Google/Antigravity reachability via local proxy
    // (built-in Mihomo, yielded external Clash mixed-port, OR external Clash pure TUN mode)
    let using_external = !mihomo_status.running && ext_proxy.is_some();
    let effective_probe_port = if mihomo_status.running {
        Some(mihomo_status.mixed_port)
    } else {
        ext_proxy.as_ref().and_then(|e| e.port)
    };
    let can_probe_overseas = effective_probe_port.is_some() || using_external;
    if can_probe_overseas {
        let mut cb = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if let Some(probe_port) = effective_probe_port {
            if let Ok(p) = reqwest::Proxy::all(format!("http://127.0.0.1:{}", probe_port)) {
                cb = cb.proxy(p);
            }
        } else {
            // Pure TUN mode: send directly through OS network stack / TUN interface
            cb = cb.no_proxy();
        }
        let proxied_client = cb.build();

        if let Ok(pc) = proxied_client {
            // Check 4: Exit IP region via Cloudflare trace
            match pc.get("https://www.cloudflare.com/cdn-cgi/trace").send().await {
                Ok(resp) if resp.status().is_success() => {
                    let body = resp.text().await.unwrap_or_default();
                    let loc = body
                        .lines()
                        .find_map(|l| l.strip_prefix("loc="))
                        .map(|s| s.trim().to_uppercase());
                    exit_country = loc.clone();
                    match loc.as_deref() {
                        Some(code) if BLOCKED_COUNTRIES.contains(&code) => {
                            items.push(DiagnosticItem {
                                id: "proxy_region".into(),
                                title: "4. 线路地区合规检测".into(),
                                status: "error".into(),
                                summary: format!("当前出口地区为 {}（Google AI 不支持该地区）", region_label(code)),
                                detail: if using_external {
                                    "香港/澳门/俄罗斯等地区会导致 Antigravity 无法登录或提示地区不可用，请在本机 Clash 中切换至美国、日本、新加坡或台湾节点。".into()
                                } else {
                                    "香港/澳门/俄罗斯等地区会导致 Antigravity 无法登录或提示地区不可用，请一键切换至美国、日本或新加坡线路。".into()
                                },
                                fix_action: if using_external { None } else { Some("switch_node".into()) },
                                fix_label: if using_external { None } else { Some("自动切换合规线路".into()) },
                            });
                        }
                        Some(code) => {
                            items.push(DiagnosticItem {
                                id: "proxy_region".into(),
                                title: "4. 线路地区合规检测".into(),
                                status: "ok".into(),
                                summary: format!("出口地区：{}（支持 Antigravity）", region_label(code)),
                                detail: "当前代理出口位于 Google Antigravity 支持的服务区域。".into(),
                                fix_action: None,
                                fix_label: None,
                            });
                        }
                        None => {
                            items.push(DiagnosticItem {
                                id: "proxy_region".into(),
                                title: "4. 线路地区合规检测".into(),
                                status: "warn".into(),
                                summary: "未能识别出口地区".into(),
                                detail: "代理连接已通，但未返回地区代码。若无法登录可尝试切换线路。".into(),
                                fix_action: if using_external { None } else { Some("switch_node".into()) },
                                fix_label: if using_external { None } else { Some("切换线路".into()) },
                            });
                        }
                    }
                }
                _ => {
                    items.push(DiagnosticItem {
                        id: "proxy_region".into(),
                        title: "4. 线路地区合规检测".into(),
                        status: "error".into(),
                        summary: "当前代理线路无法连通海外网络".into(),
                        detail: if using_external {
                            "本机代理当前未能连通海外测试节点，请检查 Clash 节点是否可用。".into()
                        } else {
                            "所选节点可能暂时掉线或被阻断，点击「自动切换线路」换一个可用节点。".into()
                        },
                        fix_action: if using_external { None } else { Some("switch_node".into()) },
                        fix_label: if using_external { None } else { Some("自动切换线路".into()) },
                    });
                }
            }

            // Check 5: Google Sign-In & Antigravity server reachability
            let t0 = Instant::now();
            let google_res = pc.get("https://accounts.google.com/generate_204").send().await;
            let google_ms = t0.elapsed().as_millis() as u64;
            let t1 = Instant::now();
            let agy_res = pc
                .get("https://antigravity.google/api/releases.json")
                .send()
                .await;
            let agy_ms = t1.elapsed().as_millis() as u64;

            let google_ok = google_res.is_ok();
            let agy_ok = agy_res.map(|r| r.status().is_success()).unwrap_or(false);

            if google_ok && agy_ok {
                items.push(DiagnosticItem {
                    id: "google_agy".into(),
                    title: "5. Google 登录与 Antigravity 服务器".into(),
                    status: "ok".into(),
                    summary: format!("全部畅通（登录 {} ms · 服务 {} ms）", google_ms, agy_ms),
                    detail: "可以顺畅完成 Google 账号登录、下载更新及 AI 对话。".into(),
                    fix_action: None,
                    fix_label: None,
                });
            } else {
                items.push(DiagnosticItem {
                    id: "google_agy".into(),
                    title: "5. Google 登录与 Antigravity 服务器".into(),
                    status: "error".into(),
                    summary: "连接 Google / Antigravity 服务器超时或失败".into(),
                    detail: format!(
                        "Google 登录接口：{}；Antigravity 接口：{}。{}",
                        if google_ok { "正常" } else { "不通" },
                        if agy_ok { "正常" } else { "不通" },
                        if using_external {
                            "请在本机 Clash 中切换一个可用节点后重试。"
                        } else {
                            "建议一键换一条更快线路。"
                        }
                    ),
                    fix_action: if using_external { None } else { Some("switch_node".into()) },
                    fix_label: if using_external { None } else { Some("换一条线路".into()) },
                });
            }
        }
    } else {
        items.push(DiagnosticItem {
            id: "proxy_region".into(),
            title: "4. 线路地区合规检测".into(),
            status: "warn".into(),
            summary: "等待加速引擎启动后检测".into(),
            detail: "请先启动网络加速。".into(),
            fix_action: Some("restart_proxy".into()),
            fix_label: Some("启动加速".into()),
        });
        items.push(DiagnosticItem {
            id: "google_agy".into(),
            title: "5. Google 登录与 Antigravity 服务器".into(),
            status: "warn".into(),
            summary: "等待加速引擎启动后检测".into(),
            detail: "请先启动网络加速。".into(),
            fix_action: Some("restart_proxy".into()),
            fix_label: Some("启动加速".into()),
        });
    }

    // 6. Windows System Proxy & conflicting VPN tools check
    let procs = detect_running_processes();
    match read_current_system_proxy() {
        Ok(sys) => {
            let expected = format!("127.0.0.1:{}", mihomo_status.mixed_port);
            if !mihomo_status.running {
                if let Some(ref ext) = ext_proxy {
                    items.push(DiagnosticItem {
                        id: "system_proxy".into(),
                        title: "6. Windows 系统代理状态".into(),
                        status: "ok".into(),
                        summary: format!("由 {} 托管（{}）", ext.app_name, ext.server),
                        detail: "已自动避让外部代理，与您的 Clash 和平共存，不覆盖系统代理设置。".into(),
                        fix_action: None,
                        fix_label: None,
                    });
                } else {
                    items.push(DiagnosticItem {
                        id: "system_proxy".into(),
                        title: "6. Windows 系统代理状态".into(),
                        status: if sys.enabled { "warn".into() } else { "ok".into() },
                        summary: if sys.enabled {
                            format!("加速未开启，但系统代理指向 {}", sys.server)
                        } else {
                            "当前处于正常直连状态".into()
                        },
                        detail: if sys.enabled && !procs.other_proxies.is_empty() {
                            format!("检测到电脑上同时运行了 {}。", procs.other_proxies.join("、"))
                        } else {
                            "启动加速后会自动接管系统代理，退出时自动恢复。".into()
                        },
                        fix_action: if sys.enabled { Some("sync_sys_proxy".into()) } else { None },
                        fix_label: if sys.enabled { Some("同步代理设置".into()) } else { None },
                    });
                }
            } else if sys.enabled && sys.server.eq_ignore_ascii_case(&expected) {
                let conflict_note = if procs.other_proxies.is_empty() {
                    "系统代理已正确指向内置加速引擎，浏览器登录和 Antigravity 都会自动走加速。".into()
                } else {
                    format!(
                        "注意：同时检测到 {} 正在运行，若出现网络抢占，建议关闭多余代理软件。",
                        procs.other_proxies.join("、")
                    )
                };
                items.push(DiagnosticItem {
                    id: "system_proxy".into(),
                    title: "6. Windows 系统代理状态".into(),
                    status: if procs.other_proxies.is_empty() { "ok".into() } else { "warn".into() },
                    summary: format!("已同步至本机加速端口 ({})", expected),
                    detail: conflict_note,
                    fix_action: None,
                    fix_label: None,
                });
            } else {
                items.push(DiagnosticItem {
                    id: "system_proxy".into(),
                    title: "6. Windows 系统代理状态".into(),
                    status: "warn".into(),
                    summary: "系统代理未指向本助手（可能被其他软件修改）".into(),
                    detail: format!(
                        "当前系统代理：{}（应为 {}）。点击「一键修复」立即同步。",
                        if sys.enabled { sys.server } else { "已关闭".into() },
                        expected
                    ),
                    fix_action: Some("sync_sys_proxy".into()),
                    fix_label: Some("立即同步系统代理".into()),
                });
            }
        }
        Err(e) => {
            items.push(DiagnosticItem {
                id: "system_proxy".into(),
                title: "6. Windows 系统代理状态".into(),
                status: "warn".into(),
                summary: "无法读取系统代理注册表".into(),
                detail: e.to_string(),
                fix_action: None,
                fix_label: None,
            });
        }
    }

    // 7. Antigravity App installation & version check
    let local_agy = detect_local_antigravity(
        state.and_then(|s| s.agy_install_dir.as_deref()),
        Some(install_dir),
    );
    if !local_agy.installed {
        items.push(DiagnosticItem {
            id: "antigravity_app".into(),
            title: "7. Antigravity 客户端".into(),
            status: "error".into(),
            summary: "尚未安装 Antigravity 客户端".into(),
            detail: "点击右侧按钮即可通过高速线路自动下载并安装官方最新版。".into(),
            fix_action: Some("install_or_update_agy".into()),
            fix_label: Some("一键下载并安装".into()),
        });
    } else if local_agy.needs_proxy_upgrade {
        items.push(DiagnosticItem {
            id: "antigravity_app".into(),
            title: "7. Antigravity 客户端".into(),
            status: "warn".into(),
            summary: format!(
                "当前版本 {} 偏旧（低于 2.39.0 可能无法自动识别系统代理）",
                local_agy.version.as_deref().unwrap_or("未知")
            ),
            detail: "官方从 2.39.0 起完善了 Windows 系统代理支持，强烈建议立即一键升级。".into(),
            fix_action: Some("install_or_update_agy".into()),
            fix_label: Some("立即升级到最新版".into()),
        });
    } else if let (Some(cur), Some(latest)) = (local_agy.version.as_deref(), latest_release) {
        if compare_semver(cur, &latest.version) < 0 {
            items.push(DiagnosticItem {
                id: "antigravity_app".into(),
                title: "7. Antigravity 客户端".into(),
                status: "warn".into(),
                summary: format!("已安装 v{}（官方已有新版 v{}）", cur, latest.version),
                detail: format!("安装位置：{}", local_agy.exe_path.as_deref().unwrap_or("")),
                fix_action: Some("install_or_update_agy".into()),
                fix_label: Some(format!("升级到 v{}", latest.version)),
            });
        } else {
            items.push(DiagnosticItem {
                id: "antigravity_app".into(),
                title: "7. Antigravity 客户端".into(),
                status: "ok".into(),
                summary: format!("已是最新版本 v{}", cur),
                detail: format!("安装位置：{}", local_agy.exe_path.as_deref().unwrap_or("")),
                fix_action: None,
                fix_label: None,
            });
        }
    } else {
        items.push(DiagnosticItem {
            id: "antigravity_app".into(),
            title: "7. Antigravity 客户端".into(),
            status: "ok".into(),
            summary: format!(
                "已安装（版本 {}）",
                local_agy.version.as_deref().unwrap_or("未知")
            ),
            detail: format!("安装位置：{}", local_agy.exe_path.as_deref().unwrap_or("")),
            fix_action: None,
            fix_label: None,
        });
    }

    // 8. Disk space check (full disk crashes Antigravity!)
    let free_gb = get_free_space_gb(install_dir).unwrap_or(10.0);
    if free_gb < 1.0 {
        items.push(DiagnosticItem {
            id: "disk_space".into(),
            title: "8. 磁盘剩余空间".into(),
            status: "error".into(),
            summary: format!("磁盘空间严重不足（仅剩 {:.1} GB）", free_gb),
            detail: "磁盘已满会导致 Antigravity 启动闪退或黑屏，请清理磁盘空间后重试。".into(),
            fix_action: Some("open_folder".into()),
            fix_label: Some("打开安装文件夹".into()),
        });
    } else if free_gb < 3.0 {
        items.push(DiagnosticItem {
            id: "disk_space".into(),
            title: "8. 磁盘剩余空间".into(),
            status: "warn".into(),
            summary: format!("剩余空间偏紧（{:.1} GB）", free_gb),
            detail: "建议保持至少 3 GB 以上剩余空间，避免更新失败。".into(),
            fix_action: None,
            fix_label: None,
        });
    } else {
        items.push(DiagnosticItem {
            id: "disk_space".into(),
            title: "8. 磁盘剩余空间".into(),
            status: "ok".into(),
            summary: format!("空间充足（剩余 {:.1} GB）", free_gb),
            detail: format!("安装目录：{}", install_dir.display()),
            fix_action: None,
            fix_label: None,
        });
    }

    let err_count = items.iter().filter(|i| i.status == "error").count();
    let warn_count = items.iter().filter(|i| i.status == "warn").count();
    let (overall_status, overall_headline) = if err_count > 0 {
        (
            "error".to_string(),
            format!("发现 {} 项需要处理的问题，请点击对应修复按钮或一键全部修复", err_count),
        )
    } else if warn_count > 0 {
        (
            "warn".to_string(),
            format!("基本正常，有 {} 项小提醒可以优化", warn_count),
        )
    } else {
        (
            "ok".to_string(),
            "全部 8 项检查通过！网络与 Antigravity 状态极佳".to_string(),
        )
    };

    let ts = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let shareable_text = build_sanitized_report(
        &ts,
        &overall_headline,
        install_dir,
        &redact_url(&sub_url),
        exit_country.as_deref(),
        &items,
    );

    DiagnosticReport {
        timestamp: ts,
        overall_status,
        overall_headline,
        exit_country,
        items,
        shareable_text,
    }
}

fn region_label(code: &str) -> String {
    match code {
        "US" => "美国 (US)".into(),
        "JP" => "日本 (JP)".into(),
        "SG" => "新加坡 (SG)".into(),
        "TW" => "台湾 (TW)".into(),
        "KR" => "韩国 (KR)".into(),
        "GB" | "UK" => "英国 (GB)".into(),
        "DE" => "德国 (DE)".into(),
        "CA" => "加拿大 (CA)".into(),
        "AU" => "澳大利亚 (AU)".into(),
        "NL" => "荷兰 (NL)".into(),
        "FR" => "法国 (FR)".into(),
        "HK" => "香港 (HK)".into(),
        "MO" => "澳门 (MO)".into(),
        "CN" => "中国大陆 (CN)".into(),
        "RU" => "俄罗斯 (RU)".into(),
        other => other.to_string(),
    }
}

fn build_sanitized_report(
    ts: &str,
    headline: &str,
    install_dir: &Path,
    redacted_sub: &str,
    exit_country: Option<&str>,
    items: &[DiagnosticItem],
) -> String {
    let mut out = String::new();
    out.push_str("=== Easy2AGY 诊断报告（已自动隐藏隐私订阅密钥）===\n");
    out.push_str(&format!("时间: {}\n", ts));
    out.push_str(&format!("结论: {}\n", headline));
    out.push_str(&format!("安装目录: {}\n", install_dir.display()));
    out.push_str(&format!("订阅源: {}\n", redacted_sub));
    if let Some(c) = exit_country {
        out.push_str(&format!("当前出口地区: {}\n", region_label(c)));
    }
    out.push_str("\n详细检查项:\n");
    for item in items {
        let icon = match item.status.as_str() {
            "ok" => "[正常]",
            "warn" => "[提醒]",
            _ => "[异常]",
        };
        out.push_str(&format!("{} {} -> {}\n", icon, item.title, item.summary));
        if item.status != "ok" {
            out.push_str(&format!("   说明: {}\n", item.detail));
        }
    }
    out
}
