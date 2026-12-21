//! Check metadata discarded by the shared readable-text projection. Only follow
//! the selected branch, preserving every slot (including files and images).
use roxmltree::{Document, Node, ParsingOptions};

type Check<T> = Result<T, &'static str>;
const AMBIGUOUS: &str = "转发明细或来源字段不唯一，无法确认这条记录。";
const MISSING: &str = "归档卡片中找不到这条转发明细。";
const INVALID: &str = "转发明细路径无效，未使用其他位置代替。";

pub(super) fn positions(path: &str) -> Check<Vec<usize>> {
    let mut slots = Vec::new();
    for field in path.strip_prefix('/').ok_or(INVALID)?.split('/') {
        let n = field.parse::<usize>().map_err(|_| INVALID)?;
        if slots.len() == 8 || n == usize::MAX || n.to_string() != field {
            return Err(INVALID);
        }
        slots.push(n);
    }
    Ok(slots)
}

fn parse(xml: &str) -> Check<Document<'_>> {
    let xml = xml.trim_end_matches('\0');
    if xml.len() > 16 * 1024 * 1024 || xml.contains('\0') {
        return Err(MISSING);
    }
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 100_000,
            ..ParsingOptions::default()
        },
    )
    .map_err(|_| MISSING)
}

fn one<'a, 'input>(parent: Node<'a, 'input>, tags: &[&str]) -> Check<Option<Node<'a, 'input>>> {
    let mut matches = parent
        .children()
        .filter(|child| tags.iter().any(|tag| child.has_tag_name(*tag)));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(AMBIGUOUS);
    }
    Ok(first)
}

fn field<'a, 'input>(parent: Node<'a, 'input>, name: &str) -> Check<Option<&'a str>> {
    let Some(element) = one(parent, &[name])? else {
        return Ok(None);
    };
    if element
        .children()
        .filter(|n| n.is_element() || n.is_text())
        .count()
        > 1
        || element.children().any(|n| n.is_element())
    {
        return Err(AMBIGUOUS);
    }
    Ok(element.text().filter(|s| !s.trim().is_empty()))
}

fn app<'a, 'input>(doc: &'a Document<'input>) -> Check<Node<'a, 'input>> {
    let root = doc.root_element();
    if root.has_tag_name("appmsg") {
        return Ok(root);
    }
    if !root.has_tag_name("msg") {
        return Err(MISSING);
    }
    one(root, &["appmsg"])?.ok_or(MISSING)
}

pub(super) fn file_title(xml: &str) -> Option<String> {
    let doc = parse(xml).ok()?;
    let app = app(&doc).ok()?;
    if field(app, "type").ok()??.trim() != "6" {
        return None;
    }
    Some(field(app, "title").ok()??.to_owned())
}

// Declared by the original message, not computed from an attachment copy.
// Only accept the outer file's own fields, never a thumbnail or quoted card.
#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) struct FileIdentity {
    pub name: String,
    pub size_bytes: u64,
    pub md5: String,
}

pub(super) fn file_identity(xml: &str) -> Option<FileIdentity> {
    let doc = parse(xml).ok()?;
    let app = app(&doc).ok()?;
    let name = field(app, "title").ok()??;
    if field(app, "type").ok()??.trim() != "6"
        || name.trim() != name
        || name.ends_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    let attach = one(app, &["appattach"]).ok()??;
    if let Some(ext) = field(attach, "fileext").ok()?
        && !name.rsplit_once('.').is_some_and(|(stem, suffix)| {
            !stem.is_empty() && suffix.eq_ignore_ascii_case(ext.trim())
        })
    {
        return None;
    }
    let size = field(attach, "totallen").ok()??.trim();
    if !size.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let size_bytes = size.parse::<u64>().ok().filter(|&n| n > 0)?;
    let mut digest = None;
    for node in [app, attach] {
        for tag in ["filemd5", "md5"] {
            let Some(raw) = field(node, tag).ok()? else {
                continue;
            };
            let value = raw.trim().to_ascii_lowercase();
            if value.len() != 32
                || !value.bytes().all(|c| c.is_ascii_hexdigit())
                || value.bytes().all(|c| c == b'0')
                || digest.as_ref().is_some_and(|saved| *saved != value)
            {
                return None;
            }
            digest = Some(value);
        }
    }
    let md5 = digest?;
    for node in [app, attach] {
        for tag in ["thumbmd5", "cdnthumbmd5"] {
            if field(node, tag)
                .ok()?
                .is_some_and(|thumb| thumb.trim().eq_ignore_ascii_case(&md5))
            {
                return None;
            }
        }
    }
    Some(FileIdentity {
        name: name.to_owned(),
        size_bytes,
        md5,
    })
}

pub(super) fn recalled(text: &str) -> bool {
    let text = text.trim_end_matches('\0').trim();
    if text.starts_with('<') {
        if !text.contains("revokemsg") {
            return false;
        }
        return parse(text).is_ok_and(|doc| {
            let root = doc.root_element();
            root.has_tag_name("revokemsg")
                || root.has_tag_name("sysmsg")
                    && (root.attribute("type") == Some("revokemsg")
                        || root.children().any(|n| n.has_tag_name("revokemsg")))
        });
    }
    text.ends_with("撤回了一条消息")
        || text.ends_with("撤回了一条消息，重新编辑")
        || text.ends_with(" recalled a message")
}

// Get-AgendaForwardEntries accepts an absolute local sourcetime when
// srcMsgCreateTime is absent. Do not infer a year or substitute today's date.
pub(super) fn local_time(raw: &str) -> Option<i64> {
    use windows::Win32::{Foundation::SYSTEMTIME, System::Time::SystemTimeToFileTime};
    let (date, time) = raw.trim().split_once(' ')?;
    if !date.starts_with("20") {
        return None;
    }
    let mut parts = date
        .trim_end_matches('日')
        .split(['年', '月', '/', '-', '.']);
    let mut clock = time.trim().split(':');
    let t = SYSTEMTIME {
        wYear: parts.next()?.parse().ok()?,
        wMonth: parts.next()?.parse().ok()?,
        wDay: parts.next()?.parse().ok()?,
        wHour: clock.next()?.parse().ok()?,
        wMinute: clock.next()?.parse().ok()?,
        wSecond: clock.next().unwrap_or("0").parse().ok()?,
        ..Default::default()
    };
    if parts.next().is_some() || clock.next().is_some() || !(2000..2100).contains(&t.wYear) {
        return None;
    }
    let mut file = Default::default();
    unsafe { SystemTimeToFileTime(&t, &mut file).ok()? };
    let ticks = (i64::from(file.dwHighDateTime) << 32) | i64::from(file.dwLowDateTime);
    Some(ticks / 10_000 - 11_644_473_600_000 - 8 * 60 * 60 * 1000)
}

// A quoted source is a stored copy inside one outer message, never an
// instruction to open the original speaker's chat or to resolve a new ID.
pub(super) fn verify_quote(xml: &str) -> Check<()> {
    const NO_QUOTE: &str = "归档中的这条消息没有可核实的文字引用。";
    let doc = parse(xml)?;
    let outer = app(&doc)?;
    if field(outer, "type")?.map(str::trim) != Some("57") {
        return Err(NO_QUOTE);
    }
    field(outer, "title")?;
    let quote = one(outer, &["refermsg"])?.ok_or(NO_QUOTE)?;
    if field(quote, "type")? != Some("1") {
        return Err(NO_QUOTE);
    }
    field(quote, "displayname")?;
    field(quote, "createtime")?;
    field(quote, "content")?.ok_or(NO_QUOTE)?;
    Ok(())
}

pub(super) struct Leaf {
    pub id: Option<String>,
    pub quote: Option<String>,
    pub displayed_time: Option<String>,
    pub inline: Option<crate::core::archive_text::ReadableRecord>,
}

pub(super) fn verify(xml: &str, path: &str) -> Check<Leaf> {
    let slots = positions(path)?;
    let doc = parse(xml)?;
    let outer = app(&doc)?;
    if field(outer, "type")?.map(str::trim) != Some("19") {
        return Err(MISSING);
    }
    field(outer, "title")?;
    descend(
        one(outer, &["recorditem", "recordinfo", "recordxml"])?.ok_or(MISSING)?,
        &slots,
        false,
    )
}

fn descend(wrapper: Node<'_, '_>, slots: &[usize], inline: bool) -> Check<Leaf> {
    let doc;
    let record = if wrapper.has_tag_name("recordinfo") {
        wrapper
    } else if let Some(child) = one(wrapper, &["recordinfo", "recordxml"])? {
        if child.has_tag_name("recordinfo") {
            child
        } else {
            one(child, &["recordinfo"])?.ok_or(MISSING)?
        }
    } else {
        // Only one encoded recordinfo / recordxml per level.
        doc = parse(wrapper.text().ok_or(MISSING)?)?;
        let root = doc.root_element();
        if root.has_tag_name("recordinfo") {
            root
        } else if root.has_tag_name("recordxml") {
            one(root, &["recordinfo"])?.ok_or(MISSING)?
        } else {
            return Err(MISSING);
        }
    };
    let list = one(record, &["datalist"])?.ok_or(MISSING)?;
    let mut items = list.children().filter(|node| node.has_tag_name("dataitem"));
    if let Some(declared) = list.attribute("count")
        && declared.trim().parse::<usize>().ok() != Some(items.clone().count())
    {
        return Err("转发声明条数与实际明细不符，无法核实所选位置。");
    }
    let (&index, rest) = slots.split_first().ok_or(INVALID)?;
    let item = items.nth(index).ok_or(MISSING)?;
    let nested = one(item, &["recordinfo", "recorditem", "recordxml"])?;
    if !rest.is_empty() {
        if item.attribute("datatype").is_some_and(|kind| kind != "17") {
            return Err(MISSING);
        }
        // export-chat also accepts a recordinfo CDATA node directly
        // inside a type-17 item, never inside datadesc or quoted text.
        let mut encoded = item.children().filter(|n| {
            n.is_text()
                && n.text()
                    .is_some_and(|text| text.trim_start().starts_with("<recordinfo"))
        });
        if let Some(raw) = encoded.next() {
            if encoded.next().is_some()
                || nested.is_some()
                || item.attribute("datatype") != Some("17")
            {
                return Err(AMBIGUOUS);
            }
            return descend(raw, rest, true);
        }
        return descend(nested.ok_or(MISSING)?, rest, inline);
    }
    if nested.is_some() || item.attribute("datatype") != Some("1") {
        return Err(MISSING);
    }
    let sender = field(item, "sourcename")?;
    let seconds = field(item, "srcMsgCreateTime")?;
    let content = field(item, "datadesc")?;
    let uuid = field(item, "messageuuid")?;
    let msg = field(item, "fromnewmsgid")?
        .filter(|s| s.len() >= 6 && !s.starts_with('0') && s.bytes().all(|c| c.is_ascii_digit()));
    let quote = if let Some(q) = one(item, &["refermsgitem", "refermsg"])?
        && field(q, "type")? == Some("1")
    {
        field(q, "content")?.map(str::to_owned)
    } else {
        None
    };
    Ok(Leaf {
        id: uuid
            .map(|u| format!("uuid:{u}"))
            .or_else(|| msg.map(|m| format!("msg:{m}"))),
        quote,
        displayed_time: field(item, "sourcetime")?.map(str::to_owned),
        inline: inline.then(|| crate::core::archive_text::ReadableRecord {
            nested_path: None,
            sender_name: sender.map(str::to_owned),
            time_ms: seconds
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|s| (1..4_102_444_800).contains(s))
                .map(|s| s * 1000),
            text: content.map(str::to_owned),
            unavailable_reason: None,
        }),
    })
}
