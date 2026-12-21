//! Chat transport metadata is independent of a document's authorship.
//! Bind a file to the actual sender before asking the model about its contents.
use serde_json::{Value, json};

fn label(raw:&Value) -> Option<&str> { raw.as_str().filter(|s| !s.trim().is_empty()) }

pub(super) fn annotate(lines:&mut [Value], chats:&Value) -> bool {
    let mut found=false;
    for i in 0..lines.len() {
        let file=&lines[i];
        if file["type"]!="file_title" || !file["nested_path"].is_null(){continue;}
        let Some(chat)=chats.as_array().and_then(|v|v.iter().find(|c|c["chat"]==file["chat"])) else {continue;};
        let Some(name)=label(&chat["name"]) else {continue;};
        let direct=chat["kind"]=="friend";
        let (from,to)=match file["outer_direction"].as_str() {
            Some("outgoing")=>(format!("本人（{}）",label(&file["outer_sender"]).unwrap_or("本账号")), name),
            Some("incoming")=>(label(&file["outer_sender"]).unwrap_or(if direct{name}else{"群内发送人待核对"}).to_owned(),if direct{"本人"}else{name}),
            _=>continue,
        };
        let mut fact=json!({"发送人":from, "发往会话":to, "会话类型":if direct{"私聊"}else{"群聊"}});
        if let Some(after) = lines[i+1..].iter().find(|item|item["chat"]==file["chat"] && item["outer_message"]!=file["outer_message"])
            && after["type"]=="text"
            && after["nested_path"].is_null()
            && after["outer_direction"]==file["outer_direction"]
            && !file["outer_participant"].is_null() && file["outer_participant"]==after["outer_participant"]
            && file["outer_time_ms"].as_i64().zip(after["outer_time_ms"].as_i64()).is_some_and(|(a,b)|(0..=120000).contains(&b.saturating_sub(a)))
        {
            fact["本次材料中发送人紧接着说的原话编号"]=after["source"].clone();
        }
        lines[i]["file_delivery"]=fact;
        found=true;
    }
    found
}

pub(super) const GUIDE:&str = "文件收发的唯一依据是 file_title.file_delivery，必须引用该条编号。请将文件发送人、发往的会话、实际做事的人、提出要求的人、是否验收分开判断。先从文件后面的说明找实际做事人的名字：说话人可能在报告另一人做的事，句中被点名的执行人不是收件人。不要用文件前的计划、要求或“回去就做”推断实际执行人。转交文件不等于完成了其中的工作。若问是否验收，找不到明确验收原话时在 pending 指明未见明确验收和对应文件编号。";

fn any(text:&str, tokens:&[&str])->bool { tokens.iter().any(|t| text.contains(t)) }

fn uncertain(text:&str)->bool {
    any(text,&["未见","没看到","未明确","无明确","未确认","尚未","待核对","待确认","未找到","未提供","未说明","不代表","不等于","没有明确","无法确认","不能确认","未能确认","未有明确","未表明"])
}

// Praise, a future review and a condition on deployment cannot establish a
// customer's affirmative report that the feature works.
fn endorses_use(text: &str) -> bool {
    any(text, &["确认","认可","肯定","认同","认为","表示","反馈","证实"])
        && any(text, &["可用","能用","正常使用","可以使用","功能正常","没有问题","符合要求"])
        && !uncertain(text)
        && !any(text, &["需确认","待确认","请确认","是否","能否","不可用","无法正常","不能用","尚需","再确认"])
}
fn direct_endorsement(text: &str) -> bool {
    text.split(['。','！','；','\n']).any(|clause|
        !uncertain(clause)
        && !any(clause,&["未通过","没法","未能","不可用","不符合","不能","尚不","是否","能否","如果","假如","之后","没问题后","的话","看能","确认一下","请确认","?","？"])
        && any(clause,&["可用","能用","正常使用","可以使用","可以用了","功能正常","运行正常","没有问题","符合要求","验收通过"]))
}

// A hand-off or an emoji can never prove acceptance. Do not let a model's
// own evidence numbering leak out as if it were a real document number.
pub(super) fn check_claims(notes:&mut super::Findings, rows:&[super::Evidence]) {
    use super::Finding;
    let mut held=Vec::new();
    let clean=|item:&mut Finding| {
        let text=item.text.trim();
        for marker in ["，对应文件编号","；对应文件编号","（对应文件编号","，对应来源编号"] {
            if let Some((body,number))=text.rsplit_once(marker) {
                let id=number.trim_matches([' ','：',':','。','）','.','#']);
                if !body.is_empty()&&!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
                    && !item.sources.iter().any(|&n|rows[n-1].quote.as_deref().is_some_and(|s|s.contains(number))) {
                    item.text=body.to_owned();
                    return;
                }
            }
        }
    };
    for item in &mut notes.pending {clean(item);}
    for section in [&mut notes.conclusions,&mut notes.responsibilities,&mut notes.changes] {
        let keep=std::mem::take(section);
        for mut item in keep {
            clean(&mut item);
            let evidence=||item.sources.iter().map(|&n|&rows[n-1]);
            let quotes=||evidence().filter(|e|matches!(e.source_type,"text"|"quote"|"forward"|"document"))
                .filter_map(|r|r.quote.as_deref());
            let says_accepted=any(&item.text,&["验收通过","已验收","验收完成","完成验收","通过验收","确认验收"]);
            let claims_transfer=any(&item.text,&["转交给","转交了","转交至","发给了","本人发出","由本人发送"]);
            let direct=evidence().find(|r|r.source_type=="file_title");
            // An intention to do the work must not be converted to evidence of
            // completion. Do not interfere with actual plans and requests.
            let completion=any(&item.text,&["执行测试","完成测试","进行了测试","实际测试","已经完成","已完成","由本人完成","实际执行","完成了"])
                && !any(&item.text,&["需要","要求","将要","计划","准备","申请","应当","待完成","未完成","尚未"]);
            let role_error=completion && quotes().next().is_some() && quotes().all(|s|any(s,&[
                "等会","等下","准备","计划","再去","将会","打算","就去","就回去","请你","请大家","麻烦","需要你","花点时间","整理出","请在","要求大家"]));
            let reversed=claims_transfer && direct.is_some_and(|r| match r.outer_direction {
                crate::domain::Direction::Outgoing=>{
                    let start=item.text.split_once("转交给").or_else(||item.text.split_once("发给了"));
                    start.is_some_and(|(from,to)|{
                        let who=r.outer_sender_name.as_deref().unwrap_or_default();
                        let self_sent=from.contains("本人")||from.contains("我")||(!who.is_empty()&&from.contains(who));
                        !self_sent && (to.starts_with("本人")||to.starts_with('我')||(!who.is_empty()&&to.trim_start().starts_with(who)))
                    })
                }
                crate::domain::Direction::Incoming=>any(&item.text,&["本人发出","由本人发送","本人转交给","我转交给"]),
                crate::domain::Direction::Unknown=>true,
            });
            let unsupported_acceptance=says_accepted && !quotes().any(|s| !uncertain(s)
                && !any(s,&["未验收","未通过","待验收","没有验收","能否","是否","如果","之后","?","？","不通过"])
                && any(s,&["验收通过","已验收","通过验收","验收完成","验收合格","验收确认通过","确认验收","完成验收"]));
            let inferred_endorsement = endorses_use(&item.text)
                && !quotes().any(direct_endorsement);
            if uncertain(&item.text) && item.text.contains("验收") {
                held.push(item);
            } else if unsupported_acceptance || inferred_endorsement || role_error || reversed {
                item.text=if unsupported_acceptance {
                    "这些材料无法确认已经验收，请核对明确的验收意见。"
                } else if inferred_endorsement {
                    "没有找到明确确认功能可用的原话，请回看反馈与后续安排。"
                } else if role_error {
                    "原话仅说明要求或计划，实际执行人和完成情况待核对。"
                } else {
                    "人员归属与文件收发方向不符，请核对文件消息。"
                }.into();
                held.push(item);
            } else {
                section.push(item);
            }
        }
    }
    for item in held {
        let duplicate=notes.pending.iter().any(|pending|
            item.text==pending.text && item.sources==pending.sources ||
            item.text.contains("验收") && pending.text.contains("验收") &&
            uncertain(&pending.text) && item.sources.iter().any(|n|pending.sources.contains(n)));
        if !duplicate {notes.pending.push(item);}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caption_is_neither_the_sender_nor_the_recipient() {
        let chats=json!([{"chat":1,"name":"客户甲","kind":"friend"}]);
        let mut messages=vec![
            json!({"source":5,"chat":1,"outer_message":3,"outer_direction":"outgoing","outer_time_ms":1000,"outer_participant":1,"outer_sender":"小张","type":"file_title","body":"工作表.xlsx"}),
            json!({"source":6,"chat":1,"outer_message":3,"type":"document","body":"表内的文字"}),
            json!({"source":7,"chat":1,"outer_message":4,"outer_direction":"outgoing","outer_time_ms":2000,"outer_participant":1,"type":"text","body":"小李整理的。"}),
        ];
        assert!(annotate(&mut messages,&chats));
        let event=&messages[0]["file_delivery"];
        assert_eq!(event["发送人"], "本人（小张）");
        assert_eq!(event["发往会话"], "客户甲");
        assert_eq!(event["本次材料中发送人紧接着说的原话编号"],7);
        assert!(messages[1]["file_delivery"].is_null());
        messages[2]["outer_participant"]=json!(3);
        annotate(&mut messages,&chats);
        assert!(messages[0]["file_delivery"]["本次材料中发送人紧接着说的原话编号"].is_null());
        messages[0]["outer_direction"]=json!("incoming");
        messages[0]["outer_sender"]=Value::Null;
        annotate(&mut messages,&chats);
        assert_eq!(messages[0]["file_delivery"]["发往会话"],"本人");
        assert_eq!(messages[0]["file_delivery"]["发送人"],"客户甲");
    }
}
