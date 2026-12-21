use super::{
    actor::AdapterClient,
    config::{DatabaseSettings, ModelConfig, ReplyConfig, SourceConfig},
    error, io_error, runtime, sender,
    store::Store,
};
use crate::source::discovery::{DiscoveryReport, DiscoveryRequest};
use crate::{
    adapter::{AdapterFactory, SendBackendFactory, WeChatAdapter},
    domain::*,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::json;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Parser)]
#[command(
    name = "wechat-cli",
    version,
    about = "微信本地记录与自动回复；真实接入受适配能力约束"
)]
pub struct Cli {
    #[arg(long,global=true,default_value=concat!(env!("CARGO_MANIFEST_DIR"),"/data"))]
    pub data_dir: PathBuf,
    #[command(subcommand)]
    pub command: Command,
}
#[derive(Args, Clone)]
pub struct Target {
    #[arg(long)]
    pub account: String,
    #[arg(long)]
    pub chat: String,
}
#[derive(Subcommand)]
pub enum Command {
    /// 查看来源配置、只读发现或切回 Windows 适配器
    Source {
        #[command(subcommand)]
        command: SourceCommand,
    },
    /// 读取真实好友/群列表；--cached仅查看上次真实读取结果
    List {
        #[arg(long)]
        cached: bool,
        #[arg(long)]
        search: Option<String>,
    },
    /// 搜索缓存列表并交互选择，或通过列表序号选择；默认仅保存选择，不开启回复
    Select {
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        index: Option<usize>,
    },
    /// 分别配置历史、定时、实时、回复开关；0秒关闭定时
    Config {
        #[command(flatten)]
        target: Target,
        #[arg(long,action=clap::ArgAction::Set)]
        history: Option<bool>,
        #[arg(long)]
        every: Option<u64>,
        #[arg(long,action=clap::ArgAction::Set)]
        realtime: Option<bool>,
        #[arg(long,action=clap::ArgAction::Set)]
        auto_reply: Option<bool>,
    },
    #[command(hide = true)]
    ReplyTemplate {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        text: String,
    },
    /// 为一个已核实的会话启用或停用随用随开的本机图文模型。不会开启代发
    #[cfg(windows)]
    LocalModel {
        #[command(flatten)]
        target: Target,
        /// 省略时只查看当前会话。true 开启，false 停用
        #[arg(long, action=clap::ArgAction::Set)]
        enabled: Option<bool>,
    },
    /// 配置OpenAI兼容chat completions端点；只保存密钥环境变量名
    ReplyModel {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        endpoint: String,
        #[arg(long)]
        model: String,
        #[arg(long, default_value = "WECHAT_MODEL_API_KEY")]
        key_env: String,
        #[arg(long)]
        vision: bool,
        #[arg(long, default_value = "请根据该会话消息简洁回复，不执行任何外部操作。")]
        prompt: String,
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        #[arg(long, default_value_t = 0, hide = true)]
        context: usize,
    },
    /// 立即获取完整可访问历史（断点继续），不会触发回复
    History {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        restart: bool,
    },
    /// 固定好友的增量收件与按来信回执的 JSON 行通道，默认只读
    #[cfg(windows)]
    Dialog {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        expected_name: String,
        #[arg(long)]
        allow_reply: bool,
    },
    /// 只观察一个已选会话的新消息，输出 JSON 行，不订阅、不发信
    Watch {
        #[arg(long)]
        chat: String,
        /// 一次性观察未订阅好友或群时，同时核对账号、稳定 ID 和准确名称
        #[arg(long, requires="expected_name")]
        account: Option<String>,
        #[arg(long, requires="account")]
        expected_name: Option<String>,
        /// 初始化成功后观察的秒数。0 只核对账号、会话和增量基线
        #[arg(long, default_value_t=30, value_parser=clap::value_parser!(u64).range(0..=600))]
        seconds: u64,
        /// 明确要求输出新消息的文字及发言人。默认只输出元数据
        #[arg(long)]
        include_text: bool,
    },
    /// 只向本机归档补所选会话的指定时段。来源会刷新会话索引，不改变跟踪或代发
    ArchiveRange {
        #[command(flatten)]
        target: Target,
        /// 当次从名单确认的显示名，只用于阻止旧选择，不作为会话标识
        #[arg(long, allow_hyphen_values=true)]
        expected_name: String,
        #[arg(long, value_parser=["friend","group","filehelper"])]
        expected_kind: String,
        /// 含此时刻（Unix 毫秒）
        #[arg(long)]
        since: i64,
        /// 不含此时刻（Unix 毫秒）
        #[arg(long)]
        before: i64,
    },
    /// 查询本地文字和消息元数据，不连接微信
    Query {
        #[command(flatten)]
        target: Target,
        /// 从标准输入读取一份 JSON 选择，只返回所选消息，缺项时整次失败
        #[arg(long, conflicts_with_all = ["limit", "search", "cursor"])]
        selection_stdin: bool,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// 最早消息时间（包含该毫秒，Unix 毫秒）
        #[arg(long)]
        since: Option<i64>,
        #[arg(long)]
        before: Option<i64>,
        #[arg(long)]
        search: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// 用已配置的本机模型核对归档消息，返回结论、变更、责任和原话
    Summary {
        #[command(flatten)]
        target: Target,
        /// 一起核对的同账号会话 ID，可重复。每个会话都要授权同一本机模型
        #[arg(long, conflicts_with = "message")]
        also_chat: Vec<String>,
        /// 限定要回答的问题。可用于单个已授权的群或私聊
        #[arg(long)]
        question: Option<String>,
        /// 从标准输入读取完整的 UTF-8 问题（最多 24 KiB），避免在进程参数中显示问题
        #[arg(long, conflicts_with = "question")]
        question_stdin: bool,
        /// 只处理本会话明确选中的归档消息 ID，可重复
        #[arg(long)]
        message: Vec<String>,
        /// 仅总结这次按编号导出的消息。导出清单或归档原文变化时停止
        #[arg(long, requires = "export_sha256", conflicts_with_all = ["message","also_chat","since","before"])]
        export_directory: Option<PathBuf>,
        /// 本次导出的 messages.json 原始文件摘要
        #[arg(long, requires = "export_directory")]
        export_sha256: Option<String>,
        /// 最早消息时间（包含，Unix 毫秒）
        #[arg(long)]
        since: Option<i64>,
        /// 结束时间（不含，Unix 毫秒）
        #[arg(long)]
        before: Option<i64>,
    },
    /// 查看图片文件关联、质量和缺失原因；--retry重新获取缺失媒体
    Images {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        message: Option<String>,
        #[arg(long)]
        retry: bool,
    },
    /// 查看历史/增量覆盖范围及缺口
    Coverage {
        #[command(flatten)]
        target: Target,
    },
    /// 持续运行采集与回复，Ctrl-C停止；不安装后台服务
    Run,
    /// 微信助手本人指令、文件取件、项目与日程
    #[cfg(windows)]
    Pickup {
        #[command(subcommand)]
        command: super::pickup::PickupCommand,
    },
    /// 受控单次原生发送；普通配置不会启用此入口
    Sender {
        #[command(subcommand)]
        command: SenderCommand,
    },
    /// 查看进程状态、开关、处理结果与不含正文的诊断
    Status,
    /// 暂停新回复并等待界面静止；以manual_ready为接手依据，采集继续
    Pause,
    /// 恢复回复处理，继续暂停期间的持久队列
    Resume,
    /// 请求运行实例停止；已开始的不可撤销发送可能仍完成
    Stop,
    /// 查看回复任务结果，不输出聊天或回复正文
    Jobs {
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// 显式重试确定失败或能力阻断的自动回复；unknown及单次试发不重发
    Retry { operation: String },
    /// 检查适配能力；此命令会初始化真实适配器
    Doctor(DoctorOptions),
    /// 仅对已确认的文件传输助手小窗取一帧，在本机查找指定的八位草稿标记
    #[cfg(windows)]
    FilehelperView {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        creation_filetime: u64,
        #[arg(long)]
        hwnd: usize,
        #[arg(long)]
        marker: String,
        /// 在同一帧中比对固定试发文字与原数字，只输出匹配结果
        #[arg(long)]
        check_test_line: bool,
    },
}

#[derive(Subcommand)]
pub enum SenderCommand {
    /// 主窗内已选中的唯一好友。默认只检查，正文从标准输入读取
    #[cfg(windows)]
    Main {
        #[command(flatten)] target: Target,
        #[arg(long)] expected_name: String,
        #[arg(long)] pid: u32,
        #[arg(long)] creation_filetime: u64,
        #[arg(long)] hwnd: usize,
        /// 显式提交一次，默认只读
        #[arg(long)] submit: bool,
        /// 仅继续同一进程中本工具写入、从未提交且完整匹配的草稿
        #[arg(long,requires="submit")] existing: bool,
        /// 仅查找并打开参考截图中的好友，不填写、不发送
        #[arg(long,conflicts_with="submit")] open_from: Option<PathBuf>,
    },
    /// 仅向本人确认的助手数字草稿追加固定测试短语，核对后最多提交一次
    #[cfg(windows)]
    FilehelperTrial {
        #[arg(long)] pid: u32,
        #[arg(long)] creation_filetime: u64,
        #[arg(long)] hwnd: usize,
        #[arg(long)] confirmed_draft: String,
        /// 仅提交同一操作已经写入且此前从未提交的完整测试草稿，不再追加
        #[arg(long)] submit_existing: bool,
    },
    /// 按操作 ID 只读查询单次试发或预检的已存结果和当前接手状态
    Result { operation: String },
    /// 向明确选定会话试发一次；必须逐项确认，结果未决不重发
    Test(SenderTestOptions),
    /// 核实原微信进程已结束后解除界面未决；不关闭微信、不重发旧消息
    Recover,
}
#[derive(Args)]
pub struct SenderTestOptions {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    pub pid: u32,
    #[arg(long, value_parser=clap::value_parser!(u64).range(1..))]
    pub creation_filetime: u64,
    /// 项目内UTF-8正文文件；正文不放在helper命令行
    #[arg(long)]
    pub text_file: PathBuf,
    /// 明确允许本次启用并恢复可访问性入口
    #[arg(long, required = true)]
    pub allow_accessibility_gate: bool,
    /// 确认目标是专用小窗，试发至暂停完成前不手动输入
    #[arg(long, required = true)]
    pub dedicated_window: bool,
    /// 只做界面前置检查，不写入或提交；仍会临时启用并恢复可访问性字节
    #[arg(long)]
    pub preflight_only: bool,
    /// 本次只选择一种提交接口；切换接口不会重发已有操作
    #[arg(long, value_enum, default_value_t = SendAction::Invoke)]
    pub action: SendAction,
    /// 仅重试已确认未准许写入且入口恢复的正式试发前置失败；不重试未知结果
    #[arg(long, conflicts_with = "preflight_only")]
    pub retry_preflight: bool,
}

#[derive(Clone, Copy, Default, ValueEnum)]
pub enum SendAction {
    #[default]
    Invoke,
    LegacyDefault,
    /// 实验：向展开且未激活的专用小窗投递鼠标消息；不恢复窗口
    PostedClick,
    /// 实验：保持专用小窗最小化；坐标不成立则在写入前拒绝
    PostedClickMinimized,
    /// 实验：最小化专用小窗，等待 Windows 处理每条鼠标消息；Qt 收尾仍需验证
    AcknowledgedClickMinimized,
}
impl From<SendAction> for SubmissionMethod {
    fn from(value: SendAction) -> Self {
        match value {
            SendAction::Invoke => Self::Invoke,
            SendAction::LegacyDefault => Self::LegacyDefault,
            SendAction::PostedClick => Self::PostedClick,
            SendAction::PostedClickMinimized => Self::PostedClickMinimized,
            SendAction::AcknowledgedClickMinimized => Self::AcknowledgedClickMinimized,
        }
    }
}

#[derive(Args, Clone, Default)]
pub struct DoctorOptions {
    /// 限定本次检查的微信进程；须同时提供创建时间和预期会话ID
    #[arg(long, requires_all = ["creation_filetime", "expected_talker"], value_parser=clap::value_parser!(u32).range(1..))]
    pub pid: Option<u32>,
    /// 该进程的UTC创建FILETIME，与PID共同核验同一次运行实例
    #[arg(long, requires_all = ["pid", "expected_talker"], value_parser=clap::value_parser!(u64).range(1..))]
    pub creation_filetime: Option<u64>,
    /// 预期独立会话的原生ID（不是昵称）；只做精确比对，不开启发送
    #[arg(long, requires_all = ["pid", "creation_filetime"])]
    pub expected_talker: Option<String>,
}

fn doctor_factory(
    options: DoctorOptions,
    ordinary: AdapterFactory,
    targeted: impl FnOnce(crate::windows::DoctorTarget) -> Result<Box<dyn WeChatAdapter>> + Send + 'static,
) -> Result<AdapterFactory> {
    match (options.pid, options.creation_filetime, options.expected_talker) {
        (None, None, None) => Ok(ordinary),
        (Some(process_id), Some(creation_filetime), Some(expected_talker)) => {
            let target = crate::windows::DoctorTarget { process_id, creation_filetime, expected_talker };
            target.validate()?;
            Ok(Box::new(move || targeted(target)))
        }
        _ => Err(error("E_DOCTOR_TARGET", "doctor_options", "独立窗检查参数必须完整提供", "同时提供--pid、--creation-filetime、--expected-talker")),
    }
}

#[cfg(test)]
mod doctor_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn doctor_target_arguments_are_all_or_none_and_do_not_authorize_send() {
        assert!(Cli::try_parse_from(["wechat-cli", "doctor"]).is_ok());
        for args in [
            vec!["wechat-cli", "doctor", "--pid", "123"],
            vec!["wechat-cli", "doctor", "--expected-talker", "synthetic"],
            vec!["wechat-cli", "doctor", "--pid", "0", "--creation-filetime", "456", "--expected-talker", "synthetic"],
            vec!["wechat-cli", "doctor", "--pid", "123", "--creation-filetime", "0", "--expected-talker", "synthetic"],
        ] { assert!(Cli::try_parse_from(args).is_err()); }
        let cli = Cli::try_parse_from(["wechat-cli", "doctor", "--pid", "123", "--creation-filetime", "456", "--expected-talker", "private-test-expectation"]).unwrap();
        let Command::Doctor(options) = cli.command else { panic!("wrong command"); };
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let factory = doctor_factory(options, Box::new(|| panic!("used ordinary factory")), move |target| {
            assert_eq!((target.process_id, target.creation_filetime), (123, 456));
            assert_eq!(target.expected_talker, "private-test-expectation");
            counted.fetch_add(1, Ordering::SeqCst);
            crate::windows::create_targeted(target)
        }).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let mut inert = factory().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let error = inert.send(&SendRequest {
            operation_id: "synthetic-operation".into(),
            conversation: Conversation { account_id: "synthetic-account".into(), id: "private-test-expectation".into(), display_name: "private-name".into(), kind: ConversationKind::Friend, identity_verified: true },
            in_reply_to: "synthetic-message".into(), text: "private-body".into(),
        }).unwrap_err();
        assert_eq!(error.code, "WX_UIA_OPERATION_UNAVAILABLE");
        assert!(!error.to_string().contains("private-body"));
        let invalid = DoctorOptions {pid: Some(123), creation_filetime: Some(456), expected_talker: Some("private\ninvalid".into())};
        let error = doctor_factory(invalid, Box::new(crate::windows::create), |_| panic!("invalid target reached factory")).err().unwrap();
        assert!(!error.to_string().contains("private"));
    }

    #[test]
    fn ordinary_doctor_keeps_the_injected_factory_lazy() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let factory = doctor_factory(DoctorOptions::default(), Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            crate::windows::create()
        }), |_| panic!("ordinary doctor used targeted factory")).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let _inert = factory().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
#[derive(Subcommand)]
pub enum SourceCommand {
    /// 只读发现账号目录和实时进程映射；不配置、不取钥、不读取聊天内容
    Discover {
        #[arg(long = "data-root")]
        data_root: Vec<PathBuf>,
        #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
        pid: Option<u32>,
    },
    /// 查看已保存来源；不初始化适配器
    Show,
    /// 切回原生Windows适配；不执行doctor或窗口读取
    Windows,
}
pub type DatabaseBuilder =
    Box<dyn FnOnce(DatabaseSettings) -> Result<Box<dyn WeChatAdapter>> + Send>;
pub type DiscoveryService = Box<dyn FnOnce(DiscoveryRequest) -> Result<DiscoveryReport>>;
fn output<T: serde::Serialize>(v: &T) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(v).map_err(super::json_error)?
    );
    Ok(())
}
fn adapter(
    windows_factory: AdapterFactory,
    database_builder: DatabaseBuilder,
    db: &Store,
) -> Result<AdapterClient> {
    // Resolve settings only at the live operation, after its instance lock is held.
    match db.source_config()? {
        SourceConfig::Windows => AdapterClient::spawn(windows_factory, db.root.clone()),
        SourceConfig::Database(settings) => AdapterClient::spawn(
            Box::new(move || database_builder(settings)),
            db.root.clone(),
        ),
    }
}
fn checked_root(path: &Path) -> Result<PathBuf> {
    let project = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR")).map_err(io_error)?;
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir().map_err(io_error)?.join(path)
    };
    if absolute
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(error(
            "E_DATA_BOUNDARY",
            "data_dir",
            "数据路径不能包含上级跳转",
            "使用项目内实际目录",
        ));
    }
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or_else(|| {
                    error(
                        "E_DATA_BOUNDARY",
                        "data_dir",
                        "数据路径没有有效目录名",
                        "使用项目内实际目录",
                    )
                })?
                .to_owned(),
        );
        ancestor = ancestor.parent().ok_or_else(|| {
            error(
                "E_DATA_BOUNDARY",
                "data_dir",
                "找不到数据目录父路径",
                "使用项目内目录",
            )
        })?;
    }
    // Compare like-for-like canonical paths (including Windows extended path prefixes).
    let mut resolved = std::fs::canonicalize(ancestor).map_err(io_error)?;
    if !resolved.starts_with(&project) {
        return Err(error(
            "E_DATA_BOUNDARY",
            "data_dir",
            "数据目录或链接指向项目外",
            "使用项目内实际目录",
        ));
    }
    for component in suffix.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}
pub fn execute(cli: Cli, factory: AdapterFactory) -> Result<()> {
    execute_with_sources(
        cli,
        factory,
        Box::new(|_| Err(error("E_SOURCE_UNAVAILABLE", "archive", "公开版不直接读取微信私有数据库", "使用已授权的本地归档或提供适配器"))),
    )
}
pub fn execute_with_sources(
    cli: Cli,
    windows_factory: AdapterFactory,
    database_builder: DatabaseBuilder,
) -> Result<()> {
    let method = match &cli.command {
        Command::Sender {
            command: SenderCommand::Test(options),
        } => options.action.into(),
        _ => SubmissionMethod::Invoke,
    };
    execute_with_sender_services(
        cli,
        windows_factory,
        database_builder,
        Box::new(crate::source::discovery::discover),
        Box::new(move || crate::windows::sender::create_for_test(method)),
    )
}
/// Injection boundary for synthetic sender tests; default execution still uses
/// the same actor, Store and persistent gate as the production CLI.
pub fn execute_with_sender(
    cli: Cli,
    windows_factory: AdapterFactory,
    database_builder: DatabaseBuilder,
    sender_factory: SendBackendFactory,
) -> Result<()> {
    execute_with_sender_services(
        cli,
        windows_factory,
        database_builder,
        Box::new(crate::source::discovery::discover),
        sender_factory,
    )
}
fn execute_with_sender_services(
    cli: Cli,
    windows_factory: AdapterFactory,
    database_builder: DatabaseBuilder,
    discovery: DiscoveryService,
    sender_factory: SendBackendFactory,
) -> Result<()> {
    // Discovery is explicitly read-only and needs no archive/configuration database.
    if let Command::Source {
        command: SourceCommand::Discover { data_root, pid },
    } = &cli.command
    {
        return output(&discovery(DiscoveryRequest {
            roots: data_root.clone(),
            pid: *pid,
        })?);
    }
    #[cfg(windows)]
    if let Command::FilehelperView { pid, creation_filetime, hwnd, marker, check_test_line } = &cli.command {
        let inspect = if *check_test_line { crate::windows::filehelper_view::inspect_test_line } else { crate::windows::filehelper_view::inspect };
        return output(&inspect(*pid, *creation_filetime, *hwnd, marker)?);
    }
    let root = checked_root(&cli.data_dir)?;
    // A complete caller snapshot must not depend on an archive. Scoped ID
    // lookups still open the real database read-only inside selected_messages_at.
    if let Command::Query {target, selection_stdin:true, since, before, ..} = &cli.command {
        return output(&Store::selected_messages_at(&root, &target.account, &target.chat,
            (*since, *before), io::stdin().lock())?);
    }
    let mut db = match &cli.command {
        #[cfg(windows)]
        Command::Pickup { command: super::pickup::PickupCommand::Find { .. } }
        | Command::Pickup { command: super::pickup::PickupCommand::Ask { .. } }
        | Command::Pickup { command: super::pickup::PickupCommand::Status } => Store::open_for_query(&root)?,
        Command::Sender { command: SenderCommand::Result { .. } } =>
            Store::open_read_only(&root, std::time::Duration::from_secs(3))?,
        Command::Summary { .. } =>
            Store::open_read_only(&root, std::time::Duration::from_secs(3))?,
        Command::List { cached: true, .. } | Command::Query { .. }
        | Command::Images { retry: false, .. } | Command::Coverage { .. }
        | Command::Jobs { .. } => Store::open_for_query(&root)?,
        _ => Store::open(&root)?,
    };
    match cli.command {
        #[cfg(windows)]
        Command::Pickup { command } => super::pickup::execute(&db, command),
        #[cfg(windows)]
        Command::FilehelperView { .. } => unreachable!("handled without opening the archive"),
        Command::Source{command}=>{
            match command {
                SourceCommand::Discover{..}=>unreachable!("handled before opening the store"),
                SourceCommand::Show=>{},
                SourceCommand::Windows=>db.save_source_config(&SourceConfig::Windows)?,
            }
            output(&json!({"source":db.source_config()?,"validation":"仅展示配置，未验证来源可用性。"}))
        },
        Command::List{cached,search}=>{
            if !cached{let _lock=runtime::InstanceLock::acquire(&db.root)?;let a=adapter(windows_factory,database_builder,&db)?;runtime::refresh_list(&mut db,&a)?;}
            let cs=db.conversations(search.as_deref())?;output(&cs.iter().enumerate().map(|(i,c)|json!({"index":i+1,"conversation":c})).collect::<Vec<_>>())
        },
        Command::Select{search,index}=>{
            let cs=db.conversations(search.as_deref())?;
            if cs.is_empty(){return Err(error("E_LIST_EMPTY","select","真实列表缓存为空或没有匹配项","先执行list读取，再按search筛选"));}
            let n=match index {Some(n)=>n,None=>{
                output(&cs.iter().enumerate().map(|(i,c)|json!({"index":i+1,"conversation":c})).collect::<Vec<_>>())?;
                print!("输入会话序号：");io::stdout().flush().map_err(io_error)?;let mut s=String::new();io::stdin().read_line(&mut s).map_err(io_error)?;
                s.trim().parse::<usize>().map_err(|_|error("E_SELECTION","select","序号无效","选择列表中的序号"))?
            }};
            let c=cs.get(n.wrapping_sub(1)).ok_or_else(||error("E_SELECTION","select","序号超出当前筛选列表","重新查看列表"))?;
            let mut cfg=db.config(&c.account_id,&c.id)?;cfg.conversation=c.clone();db.save_config(&cfg)?;output(&db.config(&c.account_id,&c.id)?)
        },
        Command::Config{target,history,every,realtime,auto_reply}=>{
            let mut c=db.config(&target.account,&target.chat)?;
            if let Some(v)=history{c.history_enabled=v;}if let Some(v)=every{c.schedule_seconds=if v==0{None}else{Some(v)};}
            if let Some(v)=realtime{c.realtime=v;}if let Some(v)=auto_reply{c.auto_reply=v;}
            if !c.reply.configured_for_use() && c.auto_reply {
                if auto_reply == Some(true) {
                    return Err(error("E_REPLY_MODEL_REQUIRED","config","自动回复需要配置模型","先使用 reply-model"));
                }
                c.auto_reply = false;
            }
            db.save_config(&c)?;output(&c)
        },
        Command::ReplyTemplate{..}=>Err(error("E_REPLY_MODEL_REQUIRED","config","自动回复已改用完整对话模型","使用 reply-model 配置模型")),
        #[cfg(windows)]
        Command::LocalModel {target, enabled}=>{
            let before=db.config(&target.account,&target.chat)?;
            let chat=&before.conversation;
            if !chat.identity_verified || chat.id!=target.chat || chat.account_id!=target.account
                || !matches!(chat.kind,crate::domain::ConversationKind::Friend|crate::domain::ConversationKind::Group)
                || *chat!=db.conversation(&target.account,&target.chat)? {
                return Err(error("E_MODEL_SCOPE","local_model","无法确认这个群或好友的身份","先核对当前账号和会话列表"));
            }
            let mut next=before.clone();
            let default=super::config::ConversationConfig::new(chat.clone()).reply;
            let local=ReplyConfig::FullModel(ModelConfig::for_device());
            let Some(enabled) = enabled else {
                return output(&json!({"local_model":before.reply==local,"auto_reply":before.auto_reply,
                    "custom":before.reply!=local && before.reply!=default,"reply_generation":before.reply_generation}));
            };
            if before.reply!=local && before.reply!=default {
                return Err(error("E_MODEL_EXISTS","local_model","此会话已有自定义模型或回复配置，已保留","请先核对原配置，不能自动替换"));
            }
            if before.auto_reply {
                return Err(error("E_MODEL_ACTIVE","local_model","此会话正在自动回复，未切换模型","先暂停并关闭该会话的自动回复"));
            }
            next.reply=if enabled {local} else {default};
            next.auto_reply=false;
            if next!=before {db.save_config_checked(&next,Some(&before))?;}
            let stored=db.config(&target.account,&target.chat)?;
            if stored.reply!=next.reply || stored.auto_reply || stored.conversation!=*chat {
                return Err(error("E_CONFIG_CHANGED","local_model","未确认模型授权变更","刷新后重试"));
            }
            output(&json!({"local_model":enabled,"auto_reply":false,"custom":false,"reply_generation":stored.reply_generation}))
        },
        Command::ReplyModel{target,endpoint,model,key_env,vision,prompt,timeout,context:_}=>{
            let mut c=db.config(&target.account,&target.chat)?;c.reply=ReplyConfig::FullModel(ModelConfig{endpoint,model,api_key_env:key_env,vision,system_prompt:prompt,timeout_seconds:timeout,context_messages:0,max_reply_chars:4000});db.save_config(&c)?;output(&c)
        },
        Command::History{target,restart}=>{let _lock=runtime::InstanceLock::acquire(&db.root)?;let c=db.config(&target.account,&target.chat)?;if restart{db.restart_history(&c.conversation)?;}let a=adapter(windows_factory,database_builder,&db)?;runtime::history(&mut db,&a,&c)?;output(&db.checkpoint(&c.conversation,&ReadMode::History)?)},
        #[cfg(windows)]
        Command::Dialog{target,expected_name,allow_reply}=>{
            let init_lock=runtime::InstanceLock::acquire(&db.root)?;
            let selected=super::watch::target(&db,&target.chat,Some((&target.account,&expected_name)))?;
            let client=adapter(windows_factory,database_builder,&db)?;
            super::watch::dialog(&mut db,client,selected,allow_reply,init_lock)
        }
        Command::Watch{chat,account,expected_name,seconds,include_text}=>{
            let _lock = runtime::InstanceLock::acquire(&db.root)?;
            let selected = super::watch::target(&db, &chat, account.as_deref().zip(expected_name.as_deref()))?;
            let client = adapter(windows_factory,database_builder,&db)?;
            super::watch::observe(&db, &client, selected, seconds, include_text)
        }
        Command::ArchiveRange{target,expected_name,expected_kind,since,before}=>{
            if since >= before || since < 0 {
                return Err(error("E_QUERY_RANGE","archive_range","请选择有效的起止时间","起点必须早于结束时刻"));
            }
            let _lock=runtime::InstanceLock::acquire(&db.root)?;
            let selected=db.conversation(&target.account,&target.chat)?;
            let matches_kind=matches!((&selected.kind,expected_kind.as_str()),
                (ConversationKind::Group,"group")|(ConversationKind::Friend,"friend"))
                || (expected_kind=="filehelper" && selected.id=="filehelper" && selected.kind==ConversationKind::Other);
            if !matches_kind || !crate::adapter::archive_range_target(&selected)
                || selected.account_id!=target.account || selected.id!=target.chat
                || selected.display_name!=expected_name || expected_name.trim().is_empty()
                || !matches!(db.source_config()?, SourceConfig::Database(ref settings) if settings.expected_account_id==target.account) {
                return Err(error("E_RANGE_TARGET","archive_range","账号、会话或当前来源未能核实","请刷新名单，重新确认会话和时段"));
            }
            let client=adapter(windows_factory,database_builder,&db)?;
            let result=runtime::archive_range(&mut db,&client,&selected,since,before)?;
            output(&result)
        },
        Command::Query{target,limit,since,before,search,cursor,..}=>{
            output(&db.message_page_in_range(&target.account,&target.chat,limit,(since,before),search.as_deref(),cursor.as_deref())?)
        }
        Command::Images{target,message,retry}=>{
            if retry {let _lock=runtime::InstanceLock::acquire(&db.root)?;let c=db.conversation(&target.account,&target.chat)?;let a=adapter(windows_factory,database_builder,&db)?;let report=a.report()?;a.require_read(&report,&c,&report.images,"media")?;
                db.retry_media(&target.account,&target.chat,message.as_deref())?;
                for m in db.media(&target.account,&target.chat,message.as_deref())?{if m.path.is_none() || m.media.quality!=MediaQuality::Original {match a.media(c.clone(),m.source.clone()).and_then(|data|db.save_media(&c,&m.message_id,&m.source,&data)){Ok(_)=>{},Err(d)=>db.media_error(&c,&m.message_id,&m.media.id,&d)?,}}}
            }output(&db.media(&target.account,&target.chat,message.as_deref())?)
        },
        Command::Summary{target,since,before,also_chat,question,question_stdin,message,export_directory,export_sha256}=>{
            let question = if question_stdin {
                Some(super::summary::read_question(io::stdin().lock())?)
            } else {
                question
            };
            if let Some(dir)=export_directory {
                return output(&super::export_summary::answer(&db,&target,&dir,export_sha256.as_deref().unwrap_or_default(),question.as_deref().unwrap_or_default())?);
            }
            if also_chat.is_empty() && question.is_none() && message.is_empty() {
                return output(&super::summary::run(&db,&target,since,before)?);
            }
            let account = target.account.clone();
            let mut targets = vec![target];
            targets.extend(also_chat.into_iter().map(|chat| Target {account: account.clone(), chat}));
            output(&super::summary::answer(&db, &targets, since, before,
                question.as_deref().unwrap_or_default(), (!message.is_empty()).then_some(message.as_slice()))?)
        },
        Command::Coverage{target}=>{let c=db.conversation(&target.account,&target.chat)?;output(&json!({"history":db.checkpoint(&c,&ReadMode::History)?,"incremental":db.checkpoint(&c,&ReadMode::Incremental)?}))},
        Command::Run=>{
            let revision = db.control_revision()?;
            let lock = runtime::InstanceLock::acquire(&db.root)?;
            db.upgrade_reply_modes()?;
            if !db.configs()?.iter().any(|c|c.history_enabled||c.realtime||c.auto_reply||c.schedule_seconds.is_some()){return Err(error("E_NO_TASKS","run","没有已选择并启用的任务","先执行list、select，再用config启用任务"));}
            let a=adapter(windows_factory,database_builder,&db)?;let stop=Arc::new(AtomicBool::new(false));runtime::register_shutdown(&stop)?;runtime::run_locked_at_revision(&mut db,a,stop,lock,revision)
        },
        Command::Sender { command: SenderCommand::Result { operation } } => {
            let missing = || error("E_SEND_REPORT_MISSING", "sender_result",
                "没有此操作的已保存试发结果", "通过 jobs 核对单次试发操作 ID；进行中的操作可能尚未保存结果");
            if let Some(hash) = operation.strip_prefix("main-chat:") {
                if hash.len()!=64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()){return Err(missing());}
                let saved=db.state(&operation)?.ok_or_else(missing)?;
                let record:serde_json::Value=serde_json::from_str(&saved).map_err(super::json_error)?;
                let phase=record.as_str().or_else(||record.get("phase").and_then(|v|v.as_str()));
                return output(&json!({"operation":operation,"phase":phase,
                    "submission_started":matches!(phase,Some("invoke_started"|"invoke_returned")),
                    "verification":record.get("verification")}));
            }
            if let Some(marker) = operation.strip_prefix("filehelper-trial:") {
                if marker.len() != 8 || !marker.bytes().all(|b| b.is_ascii_digit()) { return Err(missing()); }
                let raw = db.state(&operation)?.ok_or_else(missing)?;
                let stored: serde_json::Value = serde_json::from_str(&raw).map_err(super::json_error)?;
                let phase = stored.as_str().or_else(|| stored.get("phase").and_then(|v| v.as_str()));
                return output(&json!({
                    "operation_id": operation,
                    "phase": phase,
                    "submission_started": matches!(phase, Some("invoke_started" | "invoke_returned")),
                    "verification": stored.get("verification"),
                    "error_code": stored.get("error_code")
                }));
            }
            if !operation.starts_with("sender-test:") { return Err(missing()); }
            let report = db.sender_report(&operation)?.ok_or_else(missing)?;
            if report.operation_id != operation || report.outcome.result.operation_id != operation {
                return Err(error("E_SEND_REPORT_MISMATCH", "sender_result", "已存结果与操作 ID 不符", "保留原记录并核对"));
            }
            let control = db.sender_control_status()?;
            output(&json!({
                "operation_id": operation,
                "preflight_only": report.preflight_only,
                "attempted": report.attempted,
                "send_state": report.outcome.result.state,
                "source_observation": report.observation.state,
                "ui_quiescence_at_attempt": report.outcome.ui_quiescence,
                "diagnostic_code": report.outcome.result.diagnostic.as_ref().map(|d| &d.code),
                "manual_ready_now": control.manual_ready,
                "needs_attention_now": control.sender.needs_attention,
            }))
        },
        #[cfg(windows)]
        Command::Sender { command: SenderCommand::Main { target,expected_name,pid,creation_filetime,hwnd,submit,existing,open_from } } => {
            let _lock=runtime::InstanceLock::acquire(&db.root)?;
            let c=super::watch::target(&db,&target.chat,Some((&target.account,&expected_name)))?;
            let process=ProcessInstance{pid,creation_filetime};
            if let Some(path)=open_from{
                return output(&sender::main_chat::open(&db,&c,&process,hwnd,&path)?);
            }
            let text=sender::main_chat::body(io::stdin().lock())?;
            let client=submit.then(||adapter(windows_factory,database_builder,&db)).transpose()?;
            output(&sender::main_chat::run(&mut db,client,c,process,hwnd,&text,existing,None)?)
        },
        #[cfg(windows)]
        Command::Sender { command: SenderCommand::FilehelperTrial { pid, creation_filetime, hwnd, confirmed_draft, submit_existing } } => {
            let _lock = runtime::InstanceLock::acquire(&db.root)?;
            let process = ProcessInstance { pid, creation_filetime };
            let revision = db.control_revision()?;
            let operation = format!("filehelper-trial:{confirmed_draft}");
            let mut owned = false;
            let mut step = |phase| {
                if submit_existing && matches!(phase, SendPhase::Preflight | SendPhase::DraftWritten) {
                    sender::claim_existing_filehelper_draft(&db, &operation, &process, revision, phase)?;
                    owned |= phase == SendPhase::DraftWritten;
                } else {
                    sender::filehelper_trial_step(&db, &operation, &process, revision, phase)?;
                    owned |= phase == SendPhase::DraftWriteStarted;
                }
                Ok(())
            };
            let result = crate::windows::filehelper_view::trial(&process, hwnd, &confirmed_draft, submit_existing, &mut step);
            if owned {
                let verification = result.as_ref().ok().map(serde_json::to_value).transpose().map_err(super::json_error)?;
                sender::finish_filehelper_trial(&db, &operation, verification, result.as_ref().err().map(|d| d.code.as_str()))?;
            }
            output(&result?)
        }
        Command::Sender{command:SenderCommand::Test(options)}=>sender_test(&db,options,windows_factory,database_builder,sender_factory),
        Command::Sender{command:SenderCommand::Recover}=>output(&json!({"state":sender::recover_after_exit(&db,crate::windows::process_lifetime::inspect)?,"note":"只解除已结束进程的界面未决状态；原发送结果保持未知，不确认投递、不重发、不自动恢复回复。新发送仍须重新绑定当前账号、进程和专用小窗。"})),
        Command::Status=>{
            let configs=db.configs()?;let boundaries=configs.iter().map(|c|{let k=super::store::key(&[&c.conversation.account_id,&c.conversation.id]);Ok(json!({"account":c.conversation.account_id,"conversation":c.conversation.id,"boundary":db.state(&format!("boundary:{k}"))?}))}).collect::<Result<Vec<_>>>()?;
            output(&json!({"instance_running":runtime::is_running(&db.root)?,"control":db.control()?,"sender":db.sender_control_status()?,"heartbeat_ms":db.state("heartbeat_ms")?,"source":db.source_config()?,"last_adapter_report":db.adapter_report()?,"configs":configs,"boundaries":boundaries,"metrics":{"adapter_last_ms":db.state("adapter_last_ms")?,"collect_last_ms":db.state("collect_last_ms")?,"save_last_ms":db.state("save_last_ms")?,"model_last_ms":db.state("model_last_ms")?,"observed_message_age_ms":db.state("observed_message_age_ms")?},"diagnostics":db.diagnostics()?}))
        },
        Command::Pause|Command::Resume|Command::Stop=>{
            if !runtime::is_running(&db.root)?{return Err(error("E_NOT_RUNNING","control","当前没有运行实例","执行run启动"));}
            let value=match cli.command{Command::Pause=>"paused",Command::Resume=>"running",_=>"stopping"};let revision=db.request_control(value)?;
            let state=if value=="paused" {sender::wait_for_control(&db,revision,std::time::Duration::from_secs(10))?}else{db.sender_control_status()?};
            output(&json!({"requested":value,"requested_revision":revision,"state":state,"note":"只有manual_ready=true才可手动接手；请求已保存、线程退出或超时均不证明在途界面调用已取消。暂停期间采集继续。"}))
        },
        Command::Jobs{limit}=>output(&db.jobs(limit)?.iter().map(|j|json!({"operation_id":j.operation_id,"account_id":j.account_id,"conversation_id":j.conversation_id,"message_id":j.message_id,"state":j.state,"detail":j.detail})).collect::<Vec<_>>()),
        Command::Retry{operation}=>{
            if !db.retry_job(&operation)?{return Err(error("E_RETRY_STATE","retry","任务不存在、不处于failed/blocked状态或属于单次试发；unknown不会重发","通过jobs核对阻断原因及发送证据，无法确认的任务须人工核实"));}output(&json!({"operation":operation,"state":"pending"}))
        },
        Command::Doctor(options)=>{
            let factory=doctor_factory(options,windows_factory,crate::windows::create_targeted)?;
            output(&AdapterClient::spawn(factory,db.root.clone())?.report()?)
        },
    }
}

fn sender_test(
    db: &Store,
    options: SenderTestOptions,
    windows_factory: AdapterFactory,
    database_builder: DatabaseBuilder,
    sender_factory: SendBackendFactory,
) -> Result<()> {
    if !options.allow_accessibility_gate || !options.dedicated_window {
        return Err(error(
            "E_SEND_TEST_CONSENT",
            "sender_test",
            "必须明确确认本次可访问性入口与专用小窗",
            "同时提供--allow-accessibility-gate和--dedicated-window；普通配置不触发发送",
        ));
    }
    let SourceConfig::Database(settings) = db.source_config()? else {
        return Err(error(
            "E_SEND_SOURCE_REQUIRED",
            "sender_test",
            "单次试发要求已认证数据库来源",
            "先配置并认证数据库来源",
        ));
    };
    if settings.expected_account_id != options.target.account {
        return Err(error(
            "E_SEND_BINDING",
            "sender_test",
            "请求账号与配置来源不一致",
            "使用所选来源账号，不按窗口昵称推断",
        ));
    }
    let selected = db
        .configs()?
        .into_iter()
        .find(|c| {
            c.conversation.account_id == options.target.account
                && c.conversation.id == options.target.chat
        })
        .ok_or_else(|| {
            error(
                "E_SEND_NOT_SELECTED",
                "sender_test",
                "目标尚未明确选择",
                "先从真实名单select；试发不会自动启用历史或回复",
            )
        })?;
    if !selected.conversation.identity_verified {
        return Err(error(
            "E_TARGET_UNKNOWN",
            "sender_test",
            "所选会话缺少可靠原生身份",
            "从认证来源刷新并重新选择",
        ));
    }
    let body_path = checked_root(&options.text_file)?;
    let file = std::fs::File::open(body_path).map_err(io_error)?;
    if !file.metadata().map_err(io_error)?.is_file() {
        return Err(error(
            "E_SEND_TEST_INPUT",
            "sender_test",
            "正文必须是普通UTF-8文件",
            "选择项目内明确正文文件",
        ));
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(32769).read_to_end(&mut bytes).map_err(io_error)?;
    let text = String::from_utf8(bytes).map_err(|_| {
        error(
            "E_SEND_TEST_INPUT",
            "sender_test",
            "正文不是UTF-8",
            "将文件保存为UTF-8",
        )
    })?;
    if text.trim().is_empty() || text.contains('\0') || text.len() > 32768 {
        return Err(error(
            "E_SEND_TEST_INPUT",
            "sender_test",
            "正文为空、含NUL或超过32KiB",
            "核对精确正文文件，不截断发送",
        ));
    }
    let process = ProcessInstance {
        pid: options.pid,
        creation_filetime: options.creation_filetime,
    };
    let preflight_only = options.preflight_only;
    let operation_id = if preflight_only {
        sender::preflight_operation(&selected.conversation, &process, &text)
    } else {
        sender::test_operation(&selected.conversation, &process, &text)
    };
    let revision = db.control_revision()?;
    let _lock = runtime::InstanceLock::acquire(&db.root)?;
    db.recover_sender()?;
    db.recover_jobs()?;
    if let Some(report) = db.sender_report(&operation_id)? {
        if report.preflight_only != preflight_only {
            return Err(error(
                "E_SEND_TEST_INPUT", "sender_test",
                "持久结果与请求检查模式不一致，未重放结果", "核对操作身份与原始结果",
            ));
        }
        if options.retry_preflight {
            sender::check_preflight_retry(&report, &operation_id)?;
        } else {
            return output(
                &json!({"replayed_result":true,"preflight_only":preflight_only,"result":report,"control":db.sender_control_status()?}),
            );
        }
    } else if options.retry_preflight {
        return Err(sender::preflight_retry_error());
    }
    if db.sender_control_status()?.sender.needs_attention {
        return Err(error(
            "E_SEND_NEEDS_ATTENTION",
            "sender_test",
            "旧发送的界面恢复未确认，未开始新试发",
            "保留unknown；核实旧进程及恢复状态，普通resume不能清除",
        ));
    }
    let session = db.begin_sender_session("sender_test", revision)?;
    let result = (|| {
        let source = adapter(windows_factory, database_builder, db)?;
        let binding = SendBinding {
            source: source.authenticated_source()?,
            process,
            native_talker: selected.conversation.id.clone(),
        };
        let request = SendRequest {
            operation_id,
            conversation: selected.conversation,
            in_reply_to: String::new(),
            text,
        };
        let stop = Arc::new(AtomicBool::new(false));
        runtime::register_shutdown(&stop)?;
        let mut worker = sender::SendWorker::spawn_test_with_options(
            db.root.clone(),
            source,
            sender_factory,
            session.clone(),
            request,
            binding,
            preflight_only,
            options.retry_preflight,
        )?;
        let mut stopping = false;
        loop {
            db.acknowledge_control()?;
            if stop.load(Ordering::SeqCst) && !stopping {
                db.request_control("stopping")?;
                stopping = true;
            }
            if db.control()? != "running" {
                worker.cancel();
            }
            if let Some(report) = worker.try_result()? {
                return Ok(report);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    })();
    // The worker has been joined before recovery/end. A prior admitted phase is
    // retained as unresolved rather than certified safe by resource cleanup.
    if result.is_err() {
        db.recover_sender()?;
        db.recover_jobs()?;
    }
    db.end_sender_session(&session)?;
    output(&json!({"replayed_result":false,"preflight_only":preflight_only,"result":result?,"control":db.sender_control_status()?}))
}

pub fn main() -> i32 {
    let cli = Cli::parse();
    match execute(cli, Box::new(crate::windows::create)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!(
                "{}",
                serde_json::to_string(&e).unwrap_or_else(|_| "E_DIAGNOSTIC".into())
            );
            1
        }
    }
}
