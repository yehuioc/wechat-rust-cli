use crate::domain::{Message, MessageKind};
use roxmltree::{Document, Node, ParsingOptions};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct ReadableRecord {
    pub nested_path: Option<String>,
    pub sender_name: Option<String>,
    pub time_ms: Option<i64>,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<&'static str>,
}

#[derive(Serialize)]
pub(crate) struct StructuredText {
    pub kind: &'static str,
    pub title: Option<String>,
    pub records: Vec<ReadableRecord>,
}

pub(crate) fn structured_text(message: &Message) -> Option<StructuredText> {
    if message.kind != MessageKind::Other {
        return None;
    }
    let doc = parse(message.text.as_deref()?)?;
    let root = doc.root_element();
    let app = if root.has_tag_name("appmsg") { root } else { child(root, "appmsg")? };
    let title = text(app, "title");
    let mut records = Vec::new();
    let kind = match child(app, "type")?.text()?.trim() {
        "19" => {
            for wrapper in ["recorditem", "recordinfo", "recordxml"] {
                if let Some(node) = child(app, wrapper) {
                    read_forward(node, "", 0, &mut records);
                    break;
                }
            }
            "合并转发"
        }
        "57" => {
            if let Some(quote) = child(app, "refermsg") {
                let content = (text(quote, "type").as_deref() == Some("1"))
                    .then(|| text(quote, "content")).flatten();
                records.push(ReadableRecord {
                    nested_path: Some("quote".into()), sender_name: text(quote, "displayname"),
                    time_ms: time_ms(quote, "createtime"),
                    unavailable_reason: content.is_none().then_some("引用正文不可读"),
                    text: content,
                });
            }
            "引用"
        }
        _ => return None,
    };
    if records.is_empty() {
        records.push(missing(None, "本地只有卡片或摘要，明细不可读"));
    }
    Some(StructuredText { kind, title, records })
}

fn parse(value: &str) -> Option<Document<'_>> {
    let value = value.trim_end_matches('\0');
    if value.len() > 16 * 1024 * 1024 || value.contains('\0') {
        return None;
    }
    Document::parse_with_options(value, ParsingOptions {
        allow_dtd: false, nodes_limit: 100_000, ..ParsingOptions::default()
    }).ok()
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|child| child.has_tag_name(name))
}

fn text(node: Node<'_, '_>, name: &str) -> Option<String> {
    child(node, name)?.text().filter(|value| !value.trim().is_empty()).map(str::to_owned)
}

fn time_ms(node: Node<'_, '_>, field: &str) -> Option<i64> {
    let seconds = child(node, field)?.text()?.trim().parse::<i64>().ok()?;
    (1..4_102_444_800).contains(&seconds).then(|| seconds * 1_000)
}

fn missing(path: Option<String>, reason: &'static str) -> ReadableRecord {
    ReadableRecord { nested_path: path, sender_name: None, time_ms: None, text: None,
        unavailable_reason: Some(reason) }
}

fn read_forward(node: Node<'_, '_>, path: &str, level: usize, result: &mut Vec<ReadableRecord>) {
    if level >= 8 {
        result.push(missing(Some(path.into()), "转发层级超出解析范围"));
        return;
    }
    let record = if node.has_tag_name("recordinfo") { Some(node) }
        else { child(node, "recordinfo").or_else(|| child(node, "recordxml").and_then(|wrapper| child(wrapper, "recordinfo"))) };
    if record.is_none() && let Some(doc) = node.text().and_then(parse) {
        let root = doc.root_element();
        if root.has_tag_name("recordinfo") || child(root, "recordinfo").is_some() {
            read_forward(root, path, level, result);
            return;
        }
    }
    let Some(list) = record.and_then(|record| child(record, "datalist")) else {
        result.push(missing((!path.is_empty()).then(|| path.into()), "本地只取得转发卡片或摘要"));
        return;
    };
    for (index, item) in list.children().filter(|item| item.has_tag_name("dataitem")).enumerate() {
        let nested_path = format!("{path}/{index}");
        if let Some(nested) = ["recordinfo", "recorditem", "recordxml"].into_iter().find_map(|name| child(item, name)) {
            read_forward(nested, &nested_path, level + 1, result);
            continue;
        }
        let content = (item.attribute("datatype") == Some("1"))
            .then(|| text(item, "datadesc")).flatten();
        result.push(ReadableRecord {
            nested_path: Some(nested_path), sender_name: text(item, "sourcename"),
            time_ms: time_ms(item, "srcMsgCreateTime"),
            unavailable_reason: content.is_none().then_some("该转发条目的正文或附件不可读"),
            text: content,
        });
    }
}
