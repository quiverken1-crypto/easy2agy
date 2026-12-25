use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct EngineeringOpSpec {
    pub op: &'static str,
    pub category: &'static str,
    pub target: &'static str, // "internal" | "computer_use"
    pub description: &'static str,
    pub params: &'static str,
}

pub const ENGINEERING_OPS: &[EngineeringOpSpec] = &[
    // UI & Navigation
    EngineeringOpSpec { op: "ui.control", category: "ui", target: "internal", description: "切换主界面页面（home/monitor/network）、主题、字号或打开设置/上传弹窗", params: "{ navigate?: 'home'|'monitor'|'network', theme?: 'dark'|'light', scale?: 'normal'|'large', open_tool?: 'settings'|'close_settings'|'diagnostics'|'workspace_upload'|'study_notebook'|'close_modals', show_main? }" },
    // Window Management
    EngineeringOpSpec { op: "window.list", category: "window", target: "internal", description: "列出监视窗内所有运行中的内置窗体", params: "{}" },
    EngineeringOpSpec { op: "window.open_gemini", category: "window", target: "internal", description: "展开 Gemini 右侧贴靠侧窗并可选自动提问/建定时任务", params: "{ prompt?, create_task?, toggle?, always_on_top? }" },
    EngineeringOpSpec { op: "window.open_translate", category: "window", target: "internal", description: "展开谷歌翻译贴靠侧窗并可选填入待译文本", params: "{ text?, toggle?, always_on_top? }" },
    EngineeringOpSpec { op: "window.open_notebook", category: "window", target: "internal", description: "单开新的 NotebookLM 学习笔记本窗体", params: "{ title?, pick_files? }" },
    EngineeringOpSpec { op: "window.open_browser", category: "window", target: "internal", description: "在共用 Google 登录态的内置浏览器打开网址", params: "{ url, title? }" },
    EngineeringOpSpec { op: "window.focus", category: "window", target: "internal", description: "置前指定内置窗口", params: "{ id?, kind? }" },
    EngineeringOpSpec { op: "window.close", category: "window", target: "internal", description: "彻底关闭并从监视窗删除指定窗体或侧窗", params: "{ id?, kind? }" },
    EngineeringOpSpec { op: "window.pin", category: "window", target: "internal", description: "切换指定窗口置顶状态", params: "{ id?, kind? }" },
    EngineeringOpSpec { op: "window.toggle", category: "window", target: "internal", description: "显隐切换指定窗口", params: "{ id?, kind? }" },
    // Proxy & Routing (Core Pillar)
    EngineeringOpSpec { op: "proxy.status", category: "proxy", target: "internal", description: "查询加速引擎运行状态、当前节点与延迟", params: "{}" },
    EngineeringOpSpec { op: "proxy.toggle", category: "proxy", target: "internal", description: "开启或暂停本地网络加速", params: "{ running: bool }" },
    EngineeringOpSpec { op: "proxy.list_nodes", category: "proxy", target: "internal", description: "列出所有代理节点及延迟与 AI 支持状态", params: "{}" },
    EngineeringOpSpec { op: "proxy.select_node", category: "proxy", target: "internal", description: "按精确名称或地区关键词（如 日本/JP/新加坡/美国/台湾/韩国/欧洲）切换最快合规节点", params: "{ node?, query? }" },
    EngineeringOpSpec { op: "proxy.auto_route", category: "proxy", target: "internal", description: "恢复自动优选最快合规线路", params: "{}" },
    EngineeringOpSpec { op: "proxy.heal", category: "proxy", target: "internal", description: "立即自愈切换至下一个更快合规节点", params: "{}" },
    EngineeringOpSpec { op: "proxy.speedtest", category: "proxy", target: "internal", description: "启动全节点一键测速", params: "{}" },
    EngineeringOpSpec { op: "proxy.set_routing_mode", category: "proxy", target: "internal", description: "切换分流规则模式", params: "{ mode: 'rule_social'|'smart_ai_only'|'global_overseas' }" },
    EngineeringOpSpec { op: "proxy.refresh_subscription", category: "proxy", target: "internal", description: "刷新 Clash 订阅并热重载节点", params: "{}" },
    // Accounts
    EngineeringOpSpec { op: "account.list", category: "account", target: "internal", description: "查询当前 Google 账号及登录态", params: "{}" },
    EngineeringOpSpec { op: "account.login", category: "account", target: "internal", description: "打开共用 Google 登录窗口", params: "{}" },
    EngineeringOpSpec { op: "account.switch", category: "account", target: "internal", description: "切换已登录的 Google 账号", params: "{}" },
    // Folders & Maintenance
    EngineeringOpSpec { op: "folder.open", category: "system", target: "internal", description: "打开常用目录", params: "{ target: 'workspace'|'logs'|'install' }" },
    EngineeringOpSpec { op: "diag.run", category: "system", target: "internal", description: "打开设置并执行一键体检", params: "{}" },
    EngineeringOpSpec { op: "diag.fix", category: "system", target: "internal", description: "执行全自动网络与订阅修复", params: "{}" },
    EngineeringOpSpec { op: "update.check", category: "system", target: "internal", description: "检查 Easy2AGY GitHub 新版本", params: "{}" },
    EngineeringOpSpec { op: "update.apply", category: "system", target: "internal", description: "下载并安装 Easy2AGY 新版本后自动重启", params: "{}" },
    EngineeringOpSpec { op: "settings.get", category: "system", target: "internal", description: "读取当前全部软件开关设置", params: "{}" },
    EngineeringOpSpec { op: "settings.set", category: "system", target: "internal", description: "修改软件开关设置", params: "{ key, value: bool }" },
    EngineeringOpSpec { op: "quota.dismiss", category: "system", target: "internal", description: "清除额度提示横幅", params: "{}" },
    EngineeringOpSpec { op: "logs.query", category: "system", target: "internal", description: "检索最近诊断日志", params: "{ level?: 'ALL'|'OK'|'INFO'|'WARN'|'ERR'|'AGY', limit? }" },
    // Antigravity Desktop Integration (Core Pillar)
    EngineeringOpSpec { op: "agy.launch", category: "agy", target: "internal", description: "注册家庭工作区项目并打开 Antigravity 桌面端", params: "{}" },
    EngineeringOpSpec { op: "agy.open_project", category: "agy", target: "internal", description: "确保项目有效注册并切换到「我的AI工作区」", params: "{}" },
    EngineeringOpSpec { op: "agy.ask", category: "agy", target: "computer_use", description: "打开并置前 Antigravity 桌面端，进入家庭工作区项目，自动将后续任务指令（及可选文件）填入消息输入框并提交执行", params: "{ prompt: string, files?: string[], project_name?: string, submit?: bool }" },
    EngineeringOpSpec { op: "agy.send_files", category: "agy", target: "internal", description: "把文件暂存并连同说明与内容直接送入 Antigravity 聊天框", params: "{ paths: string[], instruction? }" },
    EngineeringOpSpec { op: "agy.update", category: "agy", target: "internal", description: "下载并安装/升级官方最新版 Antigravity 客户端", params: "{}" },
    // Computer-Use (Antigravity GUI & External Desktop Apps)
    EngineeringOpSpec { op: "cu.list_windows", category: "computer_use", target: "computer_use", description: "枚举桌面所有可见窗口（hwnd/pid/进程/坐标）", params: "{}" },
    EngineeringOpSpec { op: "cu.inspect_window", category: "computer_use", target: "computer_use", description: "通过 UIA 定位窗口内的按钮/输入框/列表等控件树", params: "{ hwnd?, process?, title_contains?, query?, max_elements? }" },
    EngineeringOpSpec { op: "cu.screenshot", category: "computer_use", target: "computer_use", description: "截取目标窗口或屏幕 PNG（支持 SoM 编号与坐标网格）", params: "{ hwnd?, process?, title_contains?, annotate?, draw_grid? }" },
    EngineeringOpSpec { op: "cu.click_element", category: "computer_use", target: "computer_use", description: "按元素名称/AutomationId/序号执行零光标 UIA 点击或背景消息点击", params: "{ hwnd?, process?, title_contains?, query?, automation_id?, control_type?, index?, fallback_snapback? }" },
    EngineeringOpSpec { op: "cu.set_element_value", category: "computer_use", target: "computer_use", description: "向目标窗口输入框写入文本（可选回车）", params: "{ hwnd?, process?, title_contains?, query?, automation_id?, text, press_enter? }" },
    EngineeringOpSpec { op: "cu.virtual_click", category: "computer_use", target: "computer_use", description: "在指定坐标执行后台 PostMessage 或原子光标还原点击", params: "{ hwnd?, x, y, button?: 'left'|'right', clicks?, mode?: 'background'|'snapback' }" },
    EngineeringOpSpec { op: "cu.type_text", category: "computer_use", target: "computer_use", description: "安全向目标窗口粘贴中文/Unicode 文本（可选回车）", params: "{ hwnd?, process?, title_contains?, text, press_enter? }" },
    EngineeringOpSpec { op: "cu.hotkey", category: "computer_use", target: "computer_use", description: "向目标窗口发送组合键（如 ['ctrl','v']、['enter']）", params: "{ hwnd?, process?, title_contains?, keys: string[] }" },
    EngineeringOpSpec { op: "cu.focus_window", category: "computer_use", target: "computer_use", description: "还原并置前指定桌面窗口", params: "{ hwnd?, process?, title_contains? }" },
];

pub fn engineering_schema_json() -> serde_json::Value {
    serde_json::json!({
        "schema": "easy2agy.engineering.v1",
        "version": crate::APP_VERSION,
        "count": ENGINEERING_OPS.len(),
        "endpoints": {
            "schema": "GET /api/engineering/schema",
            "invoke": "POST /api/engineering/invoke  ({ op, params } or { calls: [{ op, params }] })",
            "cu_windows": "GET /api/cu/windows",
            "cu_inspect": "POST /api/cu/inspect",
            "cu_screenshot": "POST /api/cu/screenshot",
            "cu_act": "POST /api/cu/act"
        },
        "ops": ENGINEERING_OPS
    })
}

pub fn compact_prompt_catalog() -> String {
    let mut lines = Vec::with_capacity(ENGINEERING_OPS.len());
    for spec in ENGINEERING_OPS {
        lines.push(format!("- {{\"op\":\"{}\",\"params\":{}}} // {}", spec.op, spec.params, spec.description));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_exposes_all_core_and_cu_ops() {
        let j = engineering_schema_json();
        let count = j["count"].as_u64().unwrap_or(0);
        assert!(count >= 42, "Expected >=42 focused core ops, got {}", count);
        let ops = j["ops"].as_array().unwrap();
        assert!(ops.iter().any(|o| o["op"] == "window.close"));
        assert!(ops.iter().any(|o| o["op"] == "proxy.select_node"));
        assert!(ops.iter().any(|o| o["op"] == "agy.open_project"));
        assert!(ops.iter().any(|o| o["op"] == "agy.ask"));
        assert!(ops.iter().any(|o| o["op"] == "agy.send_files"));
        assert!(ops.iter().any(|o| o["op"] == "agy.update"));
        assert!(ops.iter().any(|o| o["op"] == "cu.click_element"));
        assert!(ops.iter().any(|o| o["op"] == "cu.screenshot"));
        // Verify removed mini-tool / explorer / outputs ops are completely gone
        assert!(!ops.iter().any(|o| o["op"].as_str().unwrap_or("").starts_with("tool.")));
        assert!(!ops.iter().any(|o| o["op"].as_str().unwrap_or("").starts_with("explorer.")));
        assert!(!ops.iter().any(|o| o["op"].as_str().unwrap_or("").starts_with("outputs.")));
    }
}
