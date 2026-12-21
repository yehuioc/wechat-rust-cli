//! The only transition that may read a source is the confirmation click.
//! Keep the exact, displayed range across asynchronous loading and preview.
use super::*;

pub(super) struct Target {
    data: PathBuf,
    session: export_io::ExportSession,
    request: export_io::ExportRequest,
    preset: Preset,
    search: String,
    since: String,
    before: String,
}

impl Target {
    fn current(&self, pane: &Pane) -> bool {
        pane.page == Page::Load
            && pane.data == self.data
            && pane.selected_unique_session() == Some(&self.session)
            && pane.preset() == Some(self.preset)
            && text(pane.ui.search) == self.search
            && text(pane.ui.since) == self.since
            && text(pane.ui.before) == self.before
    }

    fn description(&self) -> String {
        let session = &self.session;
        format!(
            "微信本机来源会刷新该会话索引，只向归档补选定时段，不订阅、不代发。\r\n\r\n\
             {} · {}\r\n账号  {}\r\n会话  {}\r\n\r\n{TIME_ZONE}\r\n{}\r\n\r\n\
             载入后预览该段本机归档，含以前保留的记录。微信本机可读内容可能不完整。",
            session.kind,
            session.display_name,
            session.account_id,
            session.id,
            self.request.range.caption()
        )
    }
}

impl Pane {
    fn load_target(&self) -> Result<Box<Target>, String> {
        let session = self.selected_unique_session().ok_or("请先选定唯一会话。")?;
        if session.load_kind.is_none() {
            return Err("仅可载入已核实名单中的群聊、私聊或文件传输助手。".into());
        }
        if session.display_name.trim().is_empty()
            || session.display_name.chars().any(model::unsafe_label)
        {
            return Err("无法清楚显示该会话名称，请先核对名单。".into());
        }
        let preset = self.preset().ok_or("请选择时间范围。")?;
        let request = self.prepare_request()?;
        request.range.load_bounds()?;
        Ok(Box::new(Target {
            data: self.data.clone(),
            session: session.clone(),
            request,
            preset,
            search: text(self.ui.search),
            since: text(self.ui.since),
            before: text(self.ui.before),
        }))
    }

    pub(super) fn open_load(&mut self) {
        self.invalidate_preview();
        let target = match self.load_target() {
            Ok(target) => target,
            Err(error) => {
                self.set_status(&error, true);
                self.ensure_visible(self.ui.status);
                return;
            }
        };
        set_text(self.ui.status, "");
        set_text(self.ui.range_info, &target.request.range.caption());
        set_text(self.ui.title, "一次载入");
        set_text(self.ui.back, "‹ 返回会话");
        self.page = Page::Load;
        let description = target.description();
        self.pending_load = Some(target);
        self.set_status(&description, false);
        self.update_enabled();
    }

    fn stale_load(&mut self) {
        self.selected_session = None;
        send(self.ui.sessions, LB_SETCURSEL, usize::MAX, 0);
        self.invalidate_preview();
        self.filter_sessions();
        self.set_status("会话或时段已变，请刷新并重新选择。", true);
        self.ensure_visible(self.ui.status);
    }

    pub(super) fn confirm_load(&mut self) {
        let Some(target) = self.pending_load.take() else {
            return;
        };
        if !target.current(self) {
            return self.stale_load();
        }
        self.start(
            move || {
                let result = target.session.load_range(&target.data, &target.request);
                Ok(Job::Loaded(target, result))
            },
            "正在读取微信本机来源并核对所选时段…",
        );
    }

    pub(super) fn finish_load(
        &mut self,
        target: Target,
        result: Result<export_io::LoadedRange, String>,
    ) {
        if self.page != Page::Load {
            return;
        }
        if !target.current(self) {
            return self.stale_load();
        }
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(error) => return self.set_status(&error, true),
        };
        if let Some(index) = self.selected_session {
            self.sessions[index].archived = loaded.archived;
            self.update_session_info();
        }
        match loaded.preview {
            Ok(preview) => {
                self.request = Some(target.request);
                self.loaded = Some((loaded.count, loaded.gaps));
                set_text(self.ui.back, BACK_LABEL);
                self.show_preview(preview);
            }
            Err(error) => self.set_status(
                &format!("本次微信读取 {} 条，归档预览未完成。\r\n{error}\r\n请返回并刷新后预览本机归档。", loaded.count),
                true,
            ),
        }
    }
}
