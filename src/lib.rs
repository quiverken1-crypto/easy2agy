pub mod antigravity;
pub mod auth;
pub mod bundle;
pub mod computer_use;
pub mod config;
pub mod converter;
pub mod desktop_org;
pub mod diagnostics;
pub mod engineering;
pub mod logger;
pub mod mihomo;
pub mod outputs;
pub mod tools;
pub mod uninstall;
pub mod updater;
pub mod win_sys;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/tray.rgba");

#[cfg(target_os = "windows")]
extern "system" {
    fn AttachConsole(dwProcessId: u32) -> i32;
}

pub fn attach_parent_console_if_cli() {
    #[cfg(target_os = "windows")]
    unsafe {
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
