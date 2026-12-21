//! Short direct messages to the owner channel. Pausing from the phone does not
//! disable the control channel: the owner must still be able to resume it.
use super::{agenda, Attempt, ItemKind, Response, Session, weixin::Outcome};

#[derive(PartialEq,Eq,Debug)]
pub(super) enum Control { Help, State, Clear, Pause, Resume }

impl Control {
    pub(super) fn parse(input:&str)->Option<Self> {
        Some(match input.trim().trim_end_matches(['。','！','!']) {
            "帮助"|"菜单"|"怎么用"|"你能做什么"|"你能做什么？"|"使用说明"|"/help"=> Self::Help,
            "状态"|"助手状态"|"查进度"|"看进度"|"上次发了吗"|"上次发了吗？"=>Self::State,
            "取消选择"|"取消"|"算了"|"清除选择"=> Self::Clear,
            "暂停"|"暂停助手"|"暂停处理"=>Self::Pause,
            "继续助手"|"恢复助手"|"恢复处理"=>Self::Resume,
            _=>return None,
        })
    }
}

fn capabilities(scope:Option<&agenda::Access>)->String {
    let mut lines=vec!["微信助手 · 只接受你本人发来的新指令",
        "取文件　把小李讲图形原理的文稿发给我",
        "有多个结果时回复序号。明确指定的格式找不到时，不会擅自换格式。"];
    if let Some(scope)=scope {
        let info=scope.description();
        if scope.sidebar {
            lines.push("电脑侧栏　微信侧栏状态 / 启动微信侧栏（保留当前焦点）");
        }
        let has_classes = info["class_chats"].as_u64().unwrap_or(0)>0;
        let has_projects = info["projects"].as_array().is_some_and(|v|!v.is_empty());
        if has_classes || has_projects {
            lines.push("查日程　今天的日程 / 明天有什么安排 / 今明两天的日程");
        }
        if has_classes && has_projects {
            lines.push("分开看　只看班群 / 只看项目");
        }
        if has_classes {
            if info["class_query"]==true {
                lines.push("查通知　分组表在哪个群？ / 查班群聊天 关键词 / 总结班群的聊天 问题");
            }
        }
        if has_projects {
            lines.push("查项目　我的待办 / 项目名 + 变化 / 项目名 + 已提交 / 项目名 + 周报原话");
            if info["prepare"]==true {lines.push("写底稿　打开项目待办后回复「准备第1项」");}
            if info["edit"]==true {
                lines.push("改安排　认领1 / 明天处理1 / 截止1 2027-01-16 16:00 / 标为已提交1");
                lines.push("等材料　等材料1 小林 清单 / 已收到1 1");
            }
            if info["chat_query"]==true {
                lines.push("查原文　查项目名聊天 关键词");
                lines.push("本机模型获准后可用　总结项目名聊天 问题 / 帮我给项目名 会话全名 起草回复 | 要点");
                if info["edit"]==true {
                    lines.push("建待办　给项目名建待办 会话全名 2026-11-26 | 原话片段 | 任务标题");
                }
            }
            if info["export"]==true {
                lines.push("导出　导出项目名 会话全名 昨天的聊天记录");
                lines.push("取附件　取附件 项目名 会话全名 2026-12-11 | 文件名关键词");
                if info["chat_query"]==true {
                    lines.push("取交付包　取交付包 项目名 | 任务标题");
                }
            }
        }
    }
    lines.push("查进度 / 取消选择 / 暂停助手 / 继续助手");
    lines.push("任务变更只写在电脑上。不会代你向项目成员交付或发消息。");
    lines.join("\n")
}

fn delivery(attempt:&Attempt)->String {
    let what=match &attempt.kind {
        ItemKind::Text=>"文字".into(),
        ItemKind::File{bytes,sha256}=>format!("附件，{} 字节，SHA-256 前 12 位 {}", bytes,sha256.get(..12).unwrap_or("待核对")),
        ItemKind::UploadFailed=>"上传失败的文字提示，附件未提交".into(),
        ItemKind::FileUnavailable=>"文件不可用的提示，附件未提交".into(),
    };
    let result=match attempt.outcome {
        Outcome::Submitted=>"已提交，请以手机实际收到为准",
        Outcome::Rejected=>"提交失败，未自动重发",
        Outcome::Unknown=>"结果未知，先看实际收件，未自动重发",
    };
    format!("上一次业务回传 · {what}\n{result}")
}

impl Session {
    pub(super) fn clear_options(&mut self){
        self.previous_query.clear();
        self.options.clear();
        self.agenda=agenda::Cursor::default();
    }

    fn progress(&self)->String {
        let mut lines=vec![if self.mobile_paused {"手机指令已暂停。回复「继续助手」恢复。"} else {"本人指令可用。"} .to_owned()];
        if let Some(last)=&self.last_delivery {lines.push(delivery(last))}
        else {lines.push("还没有可核对的本轮业务回传。".into())}
        if self.review_id.is_some(){lines.push("有中断的本地处理待核对，未重复执行。".into());}
        if self.unknown_count>0 {lines.push(format!("累计 {} 次提交结果未知。",self.unknown_count));}
        if !self.options.is_empty(){lines.push(format!("有 {} 个文件候选，仍可回复序号。",self.options.len()));}
        let remaining=self.pending.len().saturating_sub(1);
        if remaining>0 {lines.push(format!("后面还有 {remaining} 条请求。"));}
        lines.join("\n")
    }

    pub(super) fn control(&mut self,input:&str,scope:Option<&agenda::Access>)->Option<Response>{
        let reply=match Control::parse(input) {
            Some(Control::Help)=>capabilities(scope),
            Some(Control::State)=>self.progress(),
            Some(Control::Pause)=>{
                self.mobile_paused=true;
                self.clear_options();
                "已暂停手机指令，后续请求不会积压或执行。回复「继续助手」恢复。早晚日程照常更新。".into()
            }
            Some(Control::Resume)=>{
                if !self.mobile_paused {"手机指令已可用。".into()}
                else {
                    self.mobile_paused=false;
                    "已恢复。暂停期间的内容不会补做，请重新发出需要执行的指令。".into()
                }
            }
            Some(Control::Clear)=>{
                self.clear_options();
                "已清除待选文件和任务序号。已保存的内容和已提交的回传保持不变。".into()
            }
            None if self.mobile_paused=>"手机指令已暂停，这条请求未执行。需要恢复时请回复「继续助手」。".into(),
            None=>return None,
        };
        Some(Response::Text(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ask(s:&mut Session,text:&str)->String {
        match s.control(text,None).unwrap(){
            Response::Text(t)=>t,
            _=>panic!()
        }
    }
    #[test]
    fn owner_pause_survives_restart_and_never_runs_skipped_commands() {
        let mut s=Session{previous_query:"old".into(), ..Session::default()};
        assert!(s.control("他说暂停助手",None).is_none());
        assert!(s.control("暂停助手？",None).is_none());
        assert!(ask(&mut s,"暂停助手").contains("已暂停"));
        assert!(s.previous_query.is_empty());
        let mut s:Session=serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        for raw in ["我的待办","发给我DAY11","取消任务1","帮我恢复助手"]{
            assert!(ask(&mut s,raw).contains("未执行"));
        }
        assert!(ask(&mut s,"状态").contains("暂停"));
        assert!(ask(&mut s,"继续助手").contains("已恢复"));
        assert!(s.control("发给我DAY11",None).is_none());
        assert!(s.pending.is_empty());
    }

    #[test]
    fn status_discloses_no_private_payload_and_keeps_last_business_delivery(){
        let mut s=Session::default();
        let id="private-material".to_owned();
        let attempt=Attempt{started_ms:1,client_id:id.clone(),kind:ItemKind::File{bytes:3,sha256:"6".repeat(64)},outcome:Outcome::Unknown};
        s.last_attempt=Some(attempt);
        s.finish(Outcome::Submitted);
        let summary=ask(&mut s,"查进度");
        assert!(summary.contains("附件")&&summary.contains("已提交")&&!summary.contains(&id));
        s.current_is_control=true;
        s.last_attempt.as_mut().unwrap().kind=ItemKind::Text;
        s.finish(Outcome::Submitted);
        assert_eq!(summary,ask(&mut s,"查进度"));
        assert!(!ask(&mut s,"帮助").contains("导出"));
        assert!(ask(&mut s,"取消选择").contains("保持不变"));
    }
}
