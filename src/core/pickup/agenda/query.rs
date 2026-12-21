use super::{Access, Status, change};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Operation {
    List,
    Filtered(Status),
    Detail,
    Changes,
    Prepare,
    Edit(&'static str),
    Choose,
    Ambiguous,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Days {
    Today,
    Tomorrow,
    Both,
    Todos,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    All,
    Projects,
    Classes,
}

#[derive(Clone, Copy)]
pub(super) struct View {
    pub days: Days,
    pub source: Source,
}

fn read_source<'a>(text: &'a str, source: &mut Source) -> &'a str {
    if *source == Source::All {
        for (name, kind) in [
            ("项目", Source::Projects),
            ("班群", Source::Classes),
            ("班级", Source::Classes),
        ] {
            if let Some(t) = text.strip_prefix(name) {
                *source = kind;
                return t.trim_start_matches('的');
            }
        }
    }
    text
}

// Consume the entire query. A file name or a longer request that happens
// to mention "我的待办" must still reach its own handler.
pub(super) fn view(raw: &str) -> Option<View> {
    let cleaned = raw
        .trim()
        .trim_end_matches(['？', '?', '。', '！', '!'])
        .replace([' ', '\t'], "");
    let text = cleaned.strip_prefix("请").unwrap_or(&cleaned);
    let text = text.strip_prefix("帮我").unwrap_or(text);
    let text = [
        "看一下",
        "查一下",
        "看下",
        "查下",
        "看看",
        "查查",
        "查看",
        "查询",
        "看",
        "查",
    ]
    .into_iter()
    .find_map(|v| text.strip_prefix(v))
    .unwrap_or(text);
    let text = text.strip_prefix("我的").unwrap_or(text);
    let mut rest = text.strip_prefix("只看").unwrap_or(text);
    let mut source = Source::All;
    if let Some((before, after)) = rest.rsplit_once("只看")
        && !before.is_empty()
    {
        if !read_source(after, &mut source).is_empty() || source == Source::All {
            return None;
        }
        rest = before.trim_end_matches(['，', ',']);
    }
    rest = read_source(rest, &mut source).trim_start_matches(['，', ',']);
    if text.starts_with("只看") && rest.is_empty() && source != Source::All {
        return Some(View {
            days: Days::Todos,
            source,
        });
    }
    let span = [
        ("今天和明天", Days::Both),
        ("今天、明天", Days::Both),
        ("今天明天", Days::Both),
        ("今明两天", Days::Both),
        ("今明", Days::Both),
        ("这两天", Days::Both),
        ("今天", Days::Today),
        ("今日", Days::Today),
        ("明天", Days::Tomorrow),
        ("明日", Days::Tomorrow),
    ]
    .into_iter()
    .find_map(|(p, days)| rest.strip_prefix(p).map(|t| (days, t)));
    if let Some((_, t)) = span {
        rest = read_source(t.trim_start_matches('的'), &mut source);
    }
    if text.starts_with("只看") && source == Source::All {
        return None;
    }
    let rest = rest.strip_prefix("我的").unwrap_or(rest);
    let bare = rest.strip_prefix('我').unwrap_or(rest);
    let bare = bare.strip_prefix("最近").unwrap_or(bare);
    let bare = bare.strip_prefix('还').unwrap_or(bare);
    let days = match rest {
        "" if source != Source::All => span?.0,
        "日程" | "安排" | "有什么安排" | "有哪些安排" | "有什么日程" | "有哪些日程" => {
            span.map_or(Days::Today, |(days, _)| days)
        }
        _ if matches!(
            bare,
            "待办"
                | "待办事项"
                | "有哪些待办"
                | "有什么待办"
                | "有什么事没做"
                | "有哪些事没做"
                | "有什么事情没做"
                | "有哪些事情没做"
        ) =>
        {
            span.map_or(Days::Todos, |(days, _)| days)
        }
        _ => return None,
    };
    Some(View { days, source })
}
pub(super) struct Intent {
    pub project: String,
    pub operation: Operation,
    pub index: Option<usize>,
    pub subject: String,
    pub use_cursor: bool,
    pub fields: change::Parameters,
    pub want_list: bool,
}
fn contains(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}
pub(super) fn ordinal(input: &str) -> Option<usize> {
    match input
        .trim_end_matches(['项', '个', '条', '件'])
        .trim_start_matches('第')
    {
        "一" => Some(1),
        "二" | "两" => Some(2),
        "三" => Some(3),
        "四" => Some(4),
        "五" => Some(5),
        "六" => Some(6),
        "七" => Some(7),
        "八" => Some(8),
        "九" => Some(9),
        "十" => Some(10),
        other if other.bytes().all(|b| b.is_ascii_digit()) => other.parse().ok().filter(|&i| i > 0),
        _ => None,
    }
}
pub(super) fn project_match(text: &str, name: &str) -> bool {
    if text.contains(name) {
        return true;
    }
    // Match a suffix of at least three characters, e.g. 星辰桥 in 示例大学星辰桥.
    // Ambiguous aliases are never resolved by project order.
    name.char_indices()
        .skip(1)
        .map(|(i, _)| &name[i..])
        .any(|suffix| suffix.chars().count() >= 3 && text.contains(suffix))
}

impl Intent {
    pub(super) fn parse(raw: &str, access: Option<&Access>, previous: &str) -> Option<Self> {
        let text = raw
            .trim()
            .trim_end_matches(['？', '?', '。', '！', '!'])
            .replace([' ', '\t'], "");
        let text = text.strip_prefix("请").unwrap_or(&text);
        let matches: Vec<_> = access
            .into_iter()
            .flat_map(|s| s.projects.keys())
            .filter(|n| project_match(text, n))
            .collect();
        let mut request = Self {
            project: String::new(),
            operation: Operation::List,
            index: None,
            subject: String::new(),
            use_cursor: false,
            fields: change::Parameters::default(),
            want_list: false,
        };
        if matches.len() > 1 {
            request.operation = Operation::Ambiguous;
            return Some(request);
        }
        let project = matches.first().map(|n| n.as_str());
        if matches!(text, "项目" | "我的项目" | "项目列表") {
            request.operation = Operation::Choose;
            return Some(request);
        }
        if let Some((op, index, fields)) = change::parse(raw) {
            request.project = previous.to_owned();
            request.use_cursor = true;
            request.index = Some(index);
            request.operation = Operation::Edit(op);
            request.fields = fields;
            return Some(request);
        }
        let question = raw.contains(['？', '?', '\r', '\n']);
        // Editing is an exact command on a numbered result. Never derive
        // permission to modify from a fragment inside an ordinary question.
        for (verb, op) in [
            ("认领", "claim"),
            ("今天处理", "today"),
            ("明天处理", "tomorrow"),
            ("标为已提交", "submit"),
            ("标为已完成", "complete"),
            ("取消任务", "cancel"),
            ("重开", "reopen"),
        ] {
            if let Some(suffix) = text.strip_prefix(verb)
                && let Some(n) = ordinal(suffix)
            {
                request.project = previous.to_owned();
                request.index = Some(n);
                request.use_cursor = true;
                request.operation = if question {
                    Operation::Detail
                } else {
                    Operation::Edit(op)
                };
                return Some(request);
            }
        }
        for (verb, operation) in [
            ("准备", Operation::Prepare),
            ("先准备", Operation::Prepare),
            ("继续处理", Operation::Prepare),
            ("查看", Operation::Detail),
            ("原话", Operation::Detail),
            ("要求", Operation::Detail),
        ] {
            if let Some(suffix) = text.strip_prefix(verb)
                && let Some(n) = ordinal(suffix)
            {
                request.project = previous.to_owned();
                request.index = Some(n);
                request.use_cursor = true;
                request.operation = if question {
                    Operation::Detail
                } else {
                    operation
                };
                return Some(request);
            }
        }
        if !previous.is_empty()
            && let Ok(index) = text.parse::<usize>()
        {
            request.project = previous.to_owned();
            request.index = Some(index);
            request.use_cursor = true;
            request.operation = Operation::Detail;
            return Some(request);
        }
        if project.is_none() {
            if contains(
                text,
                &[
                    "项目进度",
                    "项目待办",
                    "项目日程",
                    "还有哪些事没做",
                    "我的交付",
                    "项目有哪些",
                    "项目周报",
                ],
            ) {
                request.operation = Operation::Choose;
                return Some(request);
            }
            return None;
        }
        if contains(
            text,
            &[
                ".md",
                ".pdf",
                ".ppt",
                ".doc",
                ".xls",
                "PPT",
                "课件",
                "文稿",
                "这个文件",
            ],
        ) && !contains(text, &["项目待办", "底稿"])
        {
            return None;
        }
        let project = project?;
        request.project = project.to_owned();
        for subject in [
            "周报",
            "会议纪要",
            "问题清单",
            "需求清单",
            "任务清单",
            "清单",
            "代码",
            "演示截图和说明",
            "演示截图",
            "演示稿",
        ] {
            if text.contains(subject) {
                request.subject = subject.to_owned();
                break;
            }
        }
        // A question about someone's draft is read-only. Accept only a direct
        // action, an explicit noun shortcut or the displayed list-and-act form.
        let mut rest = text.strip_prefix("帮我").unwrap_or(text).to_owned();
        if let Some(alias) = project
            .char_indices()
            .map(|(i, _)| &project[i..])
            .find(|a| (*a == project || a.chars().count() >= 3) && rest.contains(a))
        {
            rest = rest.replacen(alias, "", 1);
        }
        // An explicit verb and the word 底稿 delimit a task title. Don't
        // depend on a fixed vocabulary for projects created by the owner.
        let named = rest.trim_start_matches("项目").trim_start_matches('的');
        if let Some(object) = ["准备","先准备","继续处理","取回","打开","生成"]
            .iter().find_map(|verb|named.strip_prefix(verb))
            .and_then(|s|s.strip_suffix("工作底稿").or_else(||s.strip_suffix("底稿"))) {
            let name = object.trim_start_matches("项目").trim_matches('的');
            if (2..=48).contains(&name.chars().count())
                && name.chars().all(|c|c.is_alphanumeric() || "·-_（）()".contains(c))
                && ordinal(name).is_none()
                && !contains(name,&["谁","是否","能否","吗","要不要","怎么","不要","别再","如果","什么","不必","不用","何时"])
            {
                request.subject = name.to_owned();
                request.operation = if question {Operation::Detail} else {Operation::Prepare};
                return Some(request);
            }
        }
        let rest = rest.replace("项目", "").replace('的', "");
        let rest = if request.subject.is_empty() {
            rest
        } else {
            rest.replacen(&request.subject, "", 1)
        };
        let last = rest.rsplit(['，', ',', '。']).next().unwrap_or(&rest);
        request.want_list = contains(
            &rest,
            &["还有哪些事没做", "有哪些待办", "我的待办", "还有什么事没做"],
        );
        let list_prefix = ["还有哪些事没做", "有哪些待办", "我的待办", "还有什么事没做"]
            .into_iter()
            .any(|prefix| {
                rest.strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.trim_start_matches(['，', ',', '。']) == last)
            });
        let verb = [
            "帮我准备",
            "先准备",
            "准备",
            "继续处理",
            "生成",
            "整理",
            "打开",
            "给我",
            "取回",
        ];
        let object = verb.into_iter().find_map(|v| last.strip_prefix(v));
        let prepare = match object {
            Some(word) => {
                matches!(word, "" | "底稿" | "工作底稿" | "初稿" | "报告" | "文档")
                    || ordinal(word).is_some()
            }
            None => matches!(last, "底稿" | "工作底稿") && !request.subject.is_empty(),
        };
        let filter = [
            (
                Status::Submitted,
                &[
                    "已提交",
                    "已交",
                    "待验收",
                    "交了哪些",
                    "交过哪些",
                    "哪些交了",
                ][..],
            ),
            (Status::Accepted, &["已验收", "验收通过"][..]),
            (Status::Completed, &["已完成", "已处理完"][..]),
            (Status::Cancelled, &["已取消", "已撤销"][..]),
            (Status::Review, &["待确认", "待核对", "归属待核对"][..]),
        ]
        .into_iter()
        .find_map(|(status, words)| contains(&rest, words).then_some(status));
        if !question && prepare && (rest == last || list_prefix) {
            request.index = object.and_then(ordinal);
            if request.index.is_none() && request.subject.is_empty() {
                request.operation = Operation::List;
            } else {
                request.operation = Operation::Prepare;
            }
        } else if contains(
            text,
            &["变化", "改了什么", "有何更新", "新进展", "最近更新"],
        ) {
            request.operation = Operation::Changes;
        } else if let Some(status) = filter {
            request.operation = Operation::Filtered(status);
        } else if !request.subject.is_empty()
            || contains(text, &["原话", "详情", "要求", "谁负责", "截止日期"])
        {
            request.operation = Operation::Detail;
        }
        Some(request)
    }
}
