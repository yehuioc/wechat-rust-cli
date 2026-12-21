//! A question about a quiz must not surface an unrelated final or the date
//! of an exam-registration notice. Selection belongs to the model. Dates and
//! speaker names below are always derived from its actual source records.
use super::*;

pub(super) fn topic(q: &str) -> &'static [&'static str] {
    let quiz = q.contains("测验") || q.contains("小测");
    if quiz && !q.contains("考试") && ["哪天","几号","什么时候","延期","提前","改","取消"]
        .iter().any(|what|q.contains(what)) {
        &["测验","小测","随堂考","随堂测试","课堂测试"]
    } else { &[] }
}

fn actual_notice<'a>(row: &Value, terms: &'a [&str]) -> Option<&'a str> {
    let text = s(row,"quote");
    if !matches!(s(row, "source_type"),"text"|"quote"|"forward")
        || promotion(text) || text.contains(['?', '？'])
        || ["请问","是否","会不会","可能","听说","建议","要不要","改期吗","改不改","好像","据说","假如","如果","应该","估计","不确定","吗","报名表","以往","上次测验"]
            .iter().any(|v|text.contains(v)) {
        return None
    }
    terms.iter().copied().find(|term|text.contains(term))
}

pub(super) fn render(db: &Store, label:&str, q:&str, report:&Value) -> Result<String> {
    let terms = topic(q);
    let mut seen = BTreeSet::new();
    let mut updates = Vec::new();
    let mut origins = Vec::new();
    let claims = ["conclusions","changes","pending","responsibilities"].into_iter()
        .flat_map(|key| array(report,key)).flat_map(|item|array(item,"sources")).map(|row|(row,true));
    let literals = array(report,"topic_sources").iter().map(|row|(row,false));
    for (row, selected) in claims.chain(literals) {
            let Some(term) = actual_notice(row,terms) else {continue};
            if !seen.insert((s(row,"conversation_id"),s(row,"message_id"),s(row,"nested_path"))) {continue}
            let quote = s(row, "quote");
            if let Some(marker) = change_marker(row) {
                if !selected {continue}
                let clause = quote.split(['。','！','；','\n']).find(|p|p.contains(term) && p.contains(marker));
                if let Some(text) = clause {
                    // A previous date is not the revised date. Refuse ambiguous
                    // date arithmetic on a long or multi-part announcement.
                    let after = text.split_once(marker).map(|v|v.1).unwrap_or(text);
                    updates.push((row,marker,after));
                }
            } else if ["周","星期","月","今日","今天","明天","明日","后天","今晚","明晚","日","号","点","时","课上"]
                .iter().any(|v|quote.contains(v)) {
                origins.push((row,term,quote));
            }
    }
    for list in [&mut updates,&mut origins] {
        list.sort_by_key(|(r,_,_)|std::cmp::Reverse(r["source_timestamp_ms"].as_i64()));
    }
    let mut out = format!("{label} · 本机通知（北京时间）");
    if updates.is_empty() {
        out.push_str(if q.contains('改') || q.contains("延期") {
            "\n未找到能确认改期的原话，暂不能确定新日期。"
        } else if origins.is_empty() { "\n暂不能确定测验日期。" } else { "\n已找到测验通知，未核实后续变动。" });
    } else {
        out.push_str("\n找到相关调整，按原通知时间倒序。");
    }
    for (role,items,limit) in [("调整原话", &updates, 3),("通知原话", &origins, if updates.is_empty(){3}else{1})] {
        for (row,marker,clause) in items.iter().take(limit) {
            let mut intro = role.to_string();
            if let Some(original) = row["source_timestamp_ms"].as_i64()
                && let Some(day) = date::relative_day(db, original, clause) {
                intro.push_str(&format!(" · {day}"));
            }
            out.push_str(&format!("\n{intro}\n{}",source(db,row,marker)?));
        }
    }
    if report["topic_excluded_entries"].as_u64().unwrap_or_default() > 0 {
        out.push_str("\n已查测验、可能的更正和相关上下文。");
    }
    if report["unreadable_entries"].as_u64().unwrap_or_default() > 0 {
        out.push_str("\n部分图片、文件或消息未读到，请核对原件。");
    }
    Ok(out)
}
