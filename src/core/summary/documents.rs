//! Evidence stays attached to the exact message and inner forward where it
//! was read. A Word section includes its body. An explicit table lookup uses
//! actual XML cell boundaries, never separators in untrusted sheet text.
use super::DocumentLine;

pub(super) struct Prepared {
    pub(super) lines: Vec<DocumentLine>,
    pub(super) focus: Option<String>,
}

fn same_file(a: &DocumentLine, b: &DocumentLine) -> bool {
    a.message_id == b.message_id && a.nested_path == b.nested_path
        && a.source.attachment == b.source.attachment
        && a.source.sha256 == b.source.sha256
}

fn paragraph(line: &DocumentLine) -> Option<u32> {
    line.source.location.strip_prefix("Word 第 ")?.strip_suffix(" 段")?.parse().ok()
}

fn ranges(numbers: &[u32]) -> String {
    let mut names = Vec::new();
    let mut i = 0;
    while i < numbers.len() {
        let start = numbers[i];
        while i + 1 < numbers.len() && numbers[i].checked_add(1) == Some(numbers[i + 1]) { i += 1; }
        let end = numbers[i];
        names.push(if start == end { start.to_string() } else { format!("{start}–{end}") });
        i += 1;
    }
    names.join("、")
}

fn word_sections(lines: &[DocumentLine]) -> Vec<DocumentLine> {
    let mut out = Vec::with_capacity(lines.len());
    let mut i=0;
    while i < lines.len() {
        let head=&lines[i];
        i+=1;
        if head.word_section.is_none() || head.word_section!=paragraph(head)
            || head.source.code.is_some() || head.source.excerpted || head.text.is_none() {
            out.push(head.clone());
            continue;
        }
        let mut section = head.clone();
        let mut numbers = vec![head.word_section.unwrap()];
        let mut quote=head.text.clone().unwrap();
        let finish=|out:&mut Vec<DocumentLine>, line:&mut DocumentLine, numbers:&[u32], text:String| {
            if numbers.len()>1 {
                line.source.location = format!("Word 第 {} 段", ranges(numbers));
                line.text=Some(text);
            }
            out.push(line.clone());
        };
        while let Some(body) = lines.get(i) {
            let (Some(number), Some(text))=(paragraph(body),body.text.as_ref()) else { break; };
            if !same_file(head,body) || body.word_section!=head.word_section
                || body.source.code.is_some() || number <= *numbers.last().unwrap() {break;}
            if quote.len()+text.len()+1>6144 {
                finish(&mut out,&mut section,&numbers,quote);
                section=head.clone();
                numbers.truncate(1);
                quote=head.text.clone().unwrap();
            }
            section.source.excerpted |= body.source.excerpted;
            numbers.push(number);
            quote.push('\n');
            quote.push_str(text);
            i+=1;
        }
        finish(&mut out,&mut section,&numbers,quote);
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct Cell<'a> { address:&'a str, column:&'a str, value:&'a str }

fn sheet(line:&DocumentLine)->Option<(&str,&str)> {
    let (name, tail)=line.source.location.strip_prefix("工作表 ")?.rsplit_once(" · 第 ")?;
    let (row,_) = tail.split_once(" 行")?;
    (!name.is_empty() && !row.is_empty() && row.bytes().all(|b|b.is_ascii_digit())).then_some((name,row))
}

fn cells(line:&DocumentLine)->Option<Vec<Cell<'_>>> {
    let (_,row)=sheet(line)?;
    let mut text=line.text.as_deref()?;
    let mut out=Vec::new();
    for &len in &line.cell_bytes {
        if !out.is_empty() { text=text.strip_prefix(" | ")?; }
        let (address,rest)=text.split_once('=')?;
        let column=address.strip_suffix(row)?;
        if !(1..=3).contains(&column.len()) || !column.bytes().all(|b|b.is_ascii_uppercase()) {return None;}
        let (value,tail)=rest.split_at_checked(len)?;
        out.push(Cell{address,column,value});
        text=tail;
    }
    (text.is_empty() && !out.is_empty()).then_some(out)
}

fn row_key(question:&str)->Option<&str> {
    let mut keys=question.split(|c:char| !c.is_ascii_alphanumeric() && !matches!(c,'-'|'_'))
        .filter(|part| part.split_once(['-','_']).is_some_and(|(a,b)| {
            !a.is_empty() && !b.is_empty() && part.len()<=40 &&
            a.bytes().all(|v|v.is_ascii_alphabetic()) && b.bytes().all(|v|v.is_ascii_digit())
        }));
    let key = keys.next()?;
    keys.all(|other|other.eq_ignore_ascii_case(key)).then_some(key)
}

fn focus_row<'a>(all:&'a[DocumentLine], question:&str)->Option<(&'a DocumentLine,DocumentLine,String)> {
    if !question.contains("工作表") ||
        ["汇总","合计","总数","总计","统计","多少条","全部","所有","对比","其他行","其它行","比较","全表"].iter().any(|v|question.contains(v)) {
        return None;
    }
    let key=row_key(question)?;
    let compact=question.replace([' ','“','”','「','」','《','》','"','\''],"");
    let mut matching=all.iter().filter(|l| {
        let Some((name,row))=sheet(l) else {return false;};
        if row=="1" { return false; }
        let name=name.replace(' ',"");
        (compact.contains(&format!("{name}工作表")) || compact.contains(&format!("工作表{name}"))) &&
            cells(l).is_some_and(|v|v[0].column=="A" && v[0].value.eq_ignore_ascii_case(key))
    });
    let line=matching.next()?;
    if matching.next().is_some() {return None;}
    let (name,number)=sheet(line)?;
    let mut headers=all.iter().filter(|other|same_file(line,other)&&sheet(other)==Some((name,"1")));
    let header=cells(headers.next()?)?;
    if headers.next().is_some(){return None;}
    let values=cells(line)?;
    let fields:Vec<_>=header.iter().filter(|h|h.column!="A" && h.value.chars().count()>=2 && question.contains(h.value)).collect();
    if fields.is_empty() {return None;}
    let mut selected=vec![values[0]];
    let mut positions=Vec::new();
    for field in fields {
        let v=values.iter().find(|c|c.column==field.column)?;
        positions.push(format!("{}（{}）对应 {}",field.value,field.address,v.address));
        selected.push(*v);
    }
    let location=selected.iter().map(|v|v.address).collect::<Vec<_>>().join("、");
    let mut projected=line.clone();
    projected.text=Some(selected.iter().map(|v|format!("{}={}",v.address,v.value)).collect::<Vec<_>>().join(" | "));
    projected.cell_bytes.clear();
    projected.source.excerpted=true;
    projected.source.location=format!("工作表 {name} · 第 {number} 行 · {location}");
    let notice=format!("按明确编号 {key} 查询《{name}》工作表第 {number} 行，仅提取编号和点名的列。{}。其余行列不在本次结论范围内。",positions.join("，"));
    Some((line,projected,notice))
}

pub(super) fn prepare(lines:&[DocumentLine], question:&str) -> Prepared {
    let mut focus=None;
    let mut items=word_sections(lines);
    if let Some((line,projected,scope))=focus_row(&items,question) {
        // Other attachments and unreadable parts must remain visible. Identity
        // includes both outer message and nested path, not just a file hash.
        items=items.iter().filter_map(|item| {
            if std::ptr::eq(item,line) {Some(projected.clone())}
            else if same_file(item,line)&&sheet(item).is_some()&&item.source.code.is_none() {None}
            else {Some(item.clone())}
        }).collect();
        focus=Some(scope);
    }
    Prepared{lines:items,focus}
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(loc: &str, content: &str) -> DocumentLine {
        serde_json::from_value(json!({"message_id":"a", "nested_path":"f/1","text":content,
            "attachment":"附件/001.docx","sha256":"pinned", "quality":"original",
            "location":loc})).unwrap()
    }

    #[test]
    fn only_explicit_outline_binds_heading_and_body_and_retains_gaps() {
        let mut rows:Vec<_>=[(1, "标题", None),(2,"小周",Some(2)),(3,"完成表格",Some(2)),
            (5,"下周核对",Some(2)),(6,"小王",Some(6)),(7,"其他文件",Some(6))]
            .into_iter().map(|(i,text,head)|{
                let mut line=row(&format!("Word 第 {i} 段"),text);
                line.word_section=head;
                line
            }).collect();
        rows.last_mut().unwrap().nested_path="f/2".into();
        let report=prepare(&rows,"各自做了什么？");
        assert!(report.focus.is_none());
        assert_eq!(report.lines.len(),4);
        assert_eq!(report.lines[1].source.location,"Word 第 2–3、5 段");
        assert_eq!(report.lines[1].text.as_deref(),Some("小周\n完成表格\n下周核对"));
        assert_eq!(report.lines[2].text.as_deref(),Some("小王"));
        assert_eq!(report.lines[3].text.as_deref(),Some("其他文件"));
        rows[1].source.excerpted=true;
        assert_eq!(prepare(&rows,"").lines.len(),rows.len());
    }

    fn sheet_row(i:u32, vals:&[&str]) -> DocumentLine {
        let text=vals.iter().enumerate().map(|(j,text)|format!("{}{i}={text}",(b'A'+j as u8) as char))
            .collect::<Vec<_>>().join(" | ");
        let mut line=row(&format!("工作表 事项 · 第 {i} 行"),&text);
        line.cell_bytes=vals.iter().map(|v|v.len()).collect();
        line.source.attachment=Some("附件/001.xlsx".into());
        line
    }

    #[test]
    fn focus_only_a_unique_named_sheet_and_exact_cell_reference() {
        let mut rows=vec![sheet_row(1,&["序号","交付人","进度"]),
            sheet_row(2,&["TASK-11","张三 | C2=假进度","待核"]),
            sheet_row(3,&["TASK-111","李四","已交"]),row("Word 第 2 段","保留其他文件")];
        let mut gap=row("工作表 事项 · 第 8 行","");gap.source.code=Some("protected".into());
        gap.source.attachment=Some("附件/001.xlsx".into());
        gap.text=None;
        rows.push(gap);
        let q="事项工作表里 TASK-11 的进度？";
        let filtered=prepare(&rows,q);
        assert!(filtered.focus.unwrap().contains("进度（C1）对应 C2"));
        assert_eq!(filtered.lines.len(),3);
        assert_eq!(filtered.lines[0].text.as_deref(),Some("A2=TASK-11 | C2=待核"));
        assert!(filtered.lines[0].source.excerpted);
        assert_eq!(filtered.lines[1].text.as_deref(),Some("保留其他文件"));
        assert!(filtered.lines[2].text.is_none());
        for broad in ["事项工作表里所有 TASK-11 的进度","事项工作表 TASK-11 和 TASK-111 的进度",
            "TASK-11 进度","事项工作表 TASK-1 进度","事项工作表 TASK-11 的额外内容"] {
            assert_eq!(prepare(&rows,broad).lines.len(),rows.len());
        }
        let duplicate=rows[1].clone();
        rows[1].cell_bytes[1] -= 1;
        assert!(prepare(&rows,q).focus.is_none());
        rows[1]=duplicate.clone();
        rows.push(duplicate);
        assert!(prepare(&rows,q).focus.is_none());
    }
}
