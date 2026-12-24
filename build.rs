fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/tray.rgba");
    println!("cargo:rerun-if-changed=ui/app.html");
    println!("cargo:rerun-if-changed=ui/setup.html");
    println!("cargo:rerun-if-changed=ui/uninstall.html");
    println!("cargo:rerun-if-changed=ui/packer.html");
    #[cfg(target_os = "windows")]
    {
        let mut res = winres::WindowsResource::new();
        if std::path::Path::new("assets/icon.ico").exists() {
            res.set_icon("assets/icon.ico");
        }
        res.set("ProductName", "Easy2AGY - Antigravity AI 助手");
        res.set("FileDescription", "Antigravity + Clash 一键整合启动器");
        res.set("LegalCopyright", "Easy2AGY");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winres compile warning: {e}");
        }
    }
}
