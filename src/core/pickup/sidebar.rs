//! Only two exact owner commands. Neither paths nor arguments come from chat.
use super::{Store, agenda};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Status,
    Start,
}

impl Action {
    pub(super) fn parse(text: &str) -> Option<Self> {
        match text.trim().trim_end_matches(['。', '！', '!']) {
            "微信侧栏状态" | "查看微信侧栏状态" | "查看侧栏状态" => {
                Some(Self::Status)
            }
            "启动微信侧栏" | "启动日程侧栏" => Some(Self::Start),
            _ => None,
        }
    }

    pub(super) fn execute(self, db: &Store, scope: Option<&agenda::Access>, apply: bool) -> String {
        if !scope.is_some_and(|s| s.permits_sidebar(db)) {
            return "当前本人助手没有电脑侧栏权限，未操作。".into();
        }
        if self == Self::Start && !apply {
            return "仅预览。执行时只在电脑后台启动微信侧栏，不切换窗口。".into();
        }
        #[cfg(windows)]
        if let Some(status) = installed::run(db, self) {
            return status.description().into();
        }
        "未能核实本机正式侧栏状态。请检查电脑上的侧栏程序，稍后再查「微信侧栏状态」。".into()
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Stopped,
    Standby,
    Open,
    Collapsed,
}

#[cfg(any(windows, test))]
impl State {
    fn parse(code: i32, bytes: &[u8]) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        match (code, v.get("running")?.as_bool()?) {
            (3, false) => Some(Self::Stopped),
            (0, true) if v.get("pid")?.as_u64().is_some_and(|p| p > 0) => {
                match v.get("state")?.as_str()? {
                    "open" => Some(Self::Open),
                    "collapsed" => Some(Self::Collapsed),
                    "standby" => Some(Self::Standby),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Stopped => "电脑侧栏已退出。发「启动微信侧栏」可重新启动。",
            Self::Standby => "电脑侧栏正在待机。打开微信主窗，点右上角「启动」即可。",
            Self::Open => "电脑侧栏已展开，跟随电脑微信主窗显示。",
            Self::Collapsed => "电脑侧栏正在运行。打开微信主窗，点右上角「展开」即可。",
        }
    }
}

#[cfg(windows)]
mod installed {
    use super::{Action, State, Store};
    use crate::core::file_pickup::validate_path;
    use std::{
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    fn program(db: &Store) -> Option<(PathBuf, PathBuf)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize().ok()?;
        validate_path(&root.join("data"), true).ok()?;
        if db.root.canonicalize().ok()? != root.join("data") {
            return None;
        }
        let mut dir = root.clone();
        for name in ["target", "x86_64-pc-windows-msvc", "release"] {
            dir.push(name);
            validate_path(&dir, true).ok()?;
        }
        let exe = dir.join("wechat-sidebar.exe");
        let cli = dir.join("wechat-cli.exe");
        validate_path(&exe, false).ok()?;
        validate_path(&cli, false).ok()?;
        if std::env::current_exe().ok()?.canonicalize().ok()? != cli
            || exe.canonicalize().ok()? != exe
        {
            return None;
        }
        Some((exe, root))
    }

    pub(super) fn run(db: &Store, action: Action) -> Option<State> {
        let (exe, root) = program(db)?;
        let invoke = || {
            let mut command = Command::new(&exe);
            command
                .current_dir(&root)
                .creation_flags(0x0800_0000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            command
        };
        let read = || {
            let mut child = invoke()
                .arg("--status")
                .stdout(Stdio::piped())
                .spawn()
                .ok()?;
            let started = Instant::now();
            loop {
                if child.try_wait().ok()?.is_some() {
                    let out = child.wait_with_output().ok()?;
                    return State::parse(out.status.code()?, &out.stdout);
                }
                if started.elapsed() > Duration::from_secs(4) {
                    // Only the short-lived status probe, never a running panel.
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(15));
            }
        };
        let now = read()?;
        if action == Action::Status || now != State::Stopped {
            return Some(now);
        }
        // Single-instance handoff. Never ask the desktop to focus the chat or panel.
        let mut started = invoke().arg("--background").spawn().ok()?;
        for _ in 0..8 {
            thread::sleep(Duration::from_millis(100));
            match read()? {
                State::Stopped if started.try_wait().ok()?.is_none() => continue,
                State::Stopped => return None,
                state => return Some(state),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_commands_have_no_message_derived_arguments() {
        assert_eq!(Action::parse(" 启动微信侧栏！"), Some(Action::Start));
        assert_eq!(Action::parse("微信侧栏状态"), Some(Action::Status));
        for msg in [
            "快启动微信侧栏",
            "启动微信侧栏 --exit",
            "启动微信",
            "启动微信侧栏\n另一个程序",
            "她说：启动微信侧栏",
            "关闭侧栏",
            "启动侧栏.txt",
        ] {
            assert_eq!(Action::parse(msg), None);
        }
    }

    #[test]
    fn status_requires_consistent_state_and_exit_code() {
        let idle = br#"{"running":false}"#;
        let ready = br#"{"running":true,"state":"collapsed","pid":101,"busy":false}"#;
        assert_eq!(State::parse(3, idle), Some(State::Stopped));
        assert_eq!(State::parse(0, ready), Some(State::Collapsed));
        assert_eq!(State::parse(1, idle), None);
        assert_eq!(State::parse(0, idle), None);
        assert_eq!(State::parse(3, ready), None);
        assert_eq!(
            State::parse(0, br#"{"running":true,"state":"collapsed"}"#),
            None
        );
        assert_eq!(
            State::parse(0, br#"{"running":true,"state":"ok","pid":10}"#),
            None
        );
    }
}
