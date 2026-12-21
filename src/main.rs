fn main() {
    if let Some(code) = wechat_cli::windows::sender::worker_entry() {
        std::process::exit(code);
    }
    std::process::exit(wechat_cli::core::cli::main());
}
