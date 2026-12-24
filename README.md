# Easy2AGY v3.0 Beta — 家庭全自动 Google Antigravity 工作台

专为家庭非技术成员设计的 **Google Antigravity + Gemini 外展侧窗 + NotebookLM 独立多开 + Mihomo 智能加速** 一体化桌面工具套件，支持 **Windows 10/11 (x64 / ARM64)** 与 **macOS 13+ (Apple Silicon / Intel)**，并内置 **GitHub Releases 自动同步更新**。

## 核心能力（v3.0-beta.1）

1. **三件套零复用架构**：
   - `Easy2AGY-Packer.exe`：组织者专属打包器（内置 Clash 订阅加密封装、离线 Mihomo 内核、GitHub 同步仓库绑定）。
   - `Easy2AGY-Setup.exe`：独立极简安装器（强制隔离目录 `Easy2AGY_App`，自动装好开机静默托管、快捷方式与安全卸载项）。
   - `Easy2AGY.exe`：家人日常主程序 + 原生多窗体管理器 + 桌面随身悬浮助手 + 安全卸载向导。
2. **原生多窗体协同**：
   - **Gemini 外展侧窗**：从主窗体右侧向外展开独立窗口（绝不挤压或遮挡主界面），支持置顶与共享 Google 登录态。
   - **NotebookLM 独立多开**：可同时打开多个独立学习笔记本窗体，共享代理与登录态。
   - **监视窗（极简小方块）**：小方块直观查看所有运行中的窗口，点击置前、一键关闭或新开笔记本。
3. **随身悬浮助手 & AGY 本地控制桥**：
   - 桌面右下角独立悬浮球（支持语音输入 + 文字指令），连接本地控制桥 (`data/bridge.json` + Token 鉴权)。
   - 开放给内部 Antigravity 直接调用：展开 Gemini 建任务、单开 NotebookLM 导入资料、调整字号/主题、自动切线自愈、读取脱敏结构化日志。
4. **全自动托管与软提示保护**：
   - 开机静默启动、后台断流自动切线自愈、Antigravity 额度上限静默提示、线路切换采用优雅内联软提示。
5. **GitHub 同步推送更新（OTA）**：
   - 绑定 GitHub 仓库（如 `quiverken1-crypto/easy2agy`）后，以后优化任何功能只需双击 `同步并发布到GitHub.bat`，家人电脑自动检测新版本并一键原子替换升级，无需重发安装包。

## 两台电脑 Beta 测试流程

1. **本机打包**：
   - 运行 `构建全部程序.bat` 编译最新 `dist\Easy2AGY.exe`、`dist\Easy2AGY-Setup.exe`、`dist\Easy2AGY-Packer.exe`。
   - 运行 `制作家人专属包.bat`，填入你的 Clash 订阅与 GitHub 仓库名（如 `quiverken1-crypto/easy2agy`），勾选「内嵌离线 Mihomo 内核」，生成单个 `安装_Antigravity助手.exe`。
2. **第二台电脑安装测试**：
   - 把 `安装_Antigravity助手.exe` 发到第二台电脑，双击选择安装目录即可全自动完成安装。
   - 体验：开机托管、主界面打开 Antigravity、点击外展 Gemini 侧窗、多开 NotebookLM、在「监视窗」小方块切换、点击右下角「帮我操作」语音/文字控制、文件拖入工作区。
3. **测试 GitHub 远程推送更新**：
   - 双击 `同步并发布到GitHub.bat` 创建仓库并推送 Release（支持立即上传本机 Win64 二进制或由 GitHub Actions 全平台自动编译）。
   - 修改 `Cargo.toml` 版本号（如 `3.0.0-beta.2`）再构建并发布，第二台电脑点击左下角 `⚙ -> GitHub 同步更新 -> 立即检查更新` 即可看到新版本并一键自动升级重启！

## 安全与隐私说明

- 严格只走官方登录路径（正常浏览器登录 & 官方 `agy login --no-browser`），不碰未公开 OAuth 凭据。
- `.gitignore` 严格排除所有 Clash 订阅、本地状态、日志与安装包，防止私人信息误传 GitHub。
- 安全卸载仅清理白名单隔离目录，默认保留 `我的AI工作区` 与用户个人文件，退出时自动恢复系统正常网络。
