# 微信本地归档工具

在 Windows 上把**自己有权处理的聊天快照或已有归档**整理成 Markdown、JSON 和可核对的附件包。仓库也保留了项目日程、侧栏和模型处理的实验代码。独立社区项目，与腾讯无隶属关系。

**先看示例。** 仓库自带两条虚构消息，其中一条含合并转发。跑完下面的命令，就能在 `对话.md` 里读到“演示改到周五下午三点”，并在 `messages.json` 检查来源和附件缺口。无需登录微信、扫码或配置模型。

## 从源码运行

在 Windows x64 安装支持 Rust 2024 的稳定 Rust MSVC 工具链、Visual Studio C++ 构建工具、Windows SDK 和 PowerShell 7。使用已加载 MSVC 环境的 PowerShell 7，在仓库根目录执行。构建需要联网下载 Cargo 依赖，已缓存时可加 `--offline`。验证环境使用 Rust 1.99.1 和 PowerShell 7.7。

```powershell
cargo build --locked --release --target x86_64-pc-windows-msvc --bins
New-Item -ItemType Directory -Force -Path .\data | Out-Null
$result = .\scripts\export-chat.ps1 -Account demo -ConversationId class -SelectionSnapshotFile .\examples\selection.json | ConvertFrom-Json
Get-Content -LiteralPath (Join-Path $result.output '对话.md') -Encoding utf8
.\scripts\package-chat.ps1 -Directory $result.output -ValidateOnly
```

使用默认的项目内 `target` 目录。脚本从 `target\x86_64-pc-windows-msvc\release\wechat-cli.exe` 调用程序。每次导出生成独立的 `data\exports\` 子目录。删掉示例输出不会改动输入。

## 处理自己的数据

- **已选消息**　按 [selection.json](examples/selection.json) 提供一份 UTF-8 快照。账号、会话、消息 ID、毫秒时间戳、方向和发送者由调用方提供，消息数须与 `expected_count` 一致。该格式是本项目的输入协议。微信界面的勾选不会自动传进来。需要附带文件时，见 [附件绑定示例](tests/export-snapshot.ps1)。
- **已有兼容归档**　把本项目生成的归档放在本地私有目录，通过 `-DataDirectory` 指向它。普通微信客户端数据目录无法直接用作这种归档。用下列命令预览，确认后去掉 `-PreviewOnly` 导出。起点包含、终点排除，建议显式写时区。
- **只要其中几条**　通过 `-MessageIdsFile` 传入含 `account_id`、`conversation_id` 和 `message_ids` 数组的 JSON 文件。文件和媒体另列，缺件见 `missing_attachments` 和 `incomplete_entries`。原件缺失时无法凭文字恢复。要打 ZIP，执行 `.\scripts\package-chat.ps1 -Directory $result.output`。

```powershell
.\scripts\export-chat.ps1 -DataDirectory .\data -Account demo -ConversationId class -Since '2026-11-30T00:00:00+08:00' -Before '2026-12-01T00:00:00+08:00' -PreviewOnly
```

第二段示范需要已有归档。第一段快照导出不会把示例写入归档数据库。分享前检查正文、合并转发、附件与元数据，导出目录内含明文。

## 能力边界与验证

| 模块 | 可以验证的行为 | 限制 |
| --- | --- | --- |
| 快照、归档导出 | 时间范围、指定消息、转发层级、引用和附件核对 | 只能覆盖输入中存在的记录 |
| 项目与日程 | 按会话归属、变更、交付和待确认状态整理任务 | 需要兼容数据源。不会自动注册系统定时任务 |
| 桌面侧栏 | 独立 Windows 附属窗口，可编译 | 依赖微信窗口状态，原消息定位受公开控件可见性影响 |
| 对话与模型 | 留有授权范围、上下文选择、模型调用和投递状态代码 | 模型资产、账号配置和登录态不随仓库提供。未验证持续代管 |

公开版省略微信私有数据库读取、进程取密和进程内修改。依赖这些组件的原生发送、同步等操作会受限。不要用它承诺自动收发、读取全部历史或直接扩展微信原生菜单。双击定位的版本判断曾以 Windows 微信 4.1.9.57 为参考，其他版本需独立验证。具体实现与复用建议见 [研究笔记](docs/reuse.md)。

### 离线回归

先完成正式版构建。部分测试还使用 Python 3。以下用例使用合成数据和本机测试服务，不需要你的聊天。建议串行跑核心测试，避免本机测试服务并发超时。

```powershell
cargo test --locked --target x86_64-pc-windows-msvc --lib -- core:: --test-threads=1
.\tests\export-snapshot.ps1
.\tests\export-chat.ps1
.\tests\project-bundles.ps1
```

模型、在线助手和桌面操作均非快速示例所需。启用前请核实数据使用范围、接收方和网络目标。避免将真实资料添加到版本管理。

## 许可

项目自研代码按 [MIT](LICENSE) 发布。依赖版本见 [Cargo.lock](Cargo.lock)，各依赖沿用自己的许可证。仓库不包含微信安装包、第三方模型权重、真实聊天归档或历史仓库的提交记录。
