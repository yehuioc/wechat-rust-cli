#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    wechat_cli::sidebar::launch();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("微信资料侧栏支持 Windows。");
}
