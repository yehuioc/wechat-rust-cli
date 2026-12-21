//! Per-conversation consent. Keep the preview and its exported IDs in place.
use super::*;

impl Pane {
    pub(super) fn model_width(&self, width: i32) -> i32 {
        let compact = width < self.px(176);
        set_text(self.ui.model, if compact { "模型" } else { "本机模型" });
        self.px(if compact { 42 } else { 68 })
    }

    pub(super) fn layout_title(&self, pad: i32, width: i32, offset: i32) {
        let mut title_width = width;
        if self.page == Page::Summary || self.page == Page::Setup && self.can_open_model() {
            let button = self.model_width(width);
            title_width -= button + self.px(6);
            place(
                self.ui.model,
                pad + width - button,
                self.px(3) - offset,
                button,
                self.px(26),
            );
        }
        place(
            self.ui.title,
            pad,
            self.px(7) - offset,
            title_width,
            self.px(24),
        );
    }

    pub(super) fn can_open_model(&self) -> bool {
        if self.page != Page::Setup {
            return matches!(self.page, Page::Preview | Page::Summary) && self.can_analyze();
        }
        self.selected_session
            .and_then(|i| self.sessions.get(i))
            .is_some_and(|session| {
                session.id != "filehelper" && matches!(session.kind.as_str(), "群聊" | "私聊")
            })
    }

    // A confirmed range and hand-picked rows both have an exact export receipt.
    // Only hand-picked rows may be added to a project.
    pub(super) fn can_analyze(&self) -> bool {
        let Some(export) = &self.output else {
            return false;
        };
        self.projects.is_empty()
            && export.count != 0
            && self.selected_unique_session().is_some_and(|s| {
                s.account_id == export.account
                    && s.id == export.chat
                    && s.id != "filehelper"
                    && matches!(s.kind.as_str(), "群聊" | "私聊")
            })
            && self.request.as_ref().is_some_and(|req| {
                req.account_id == export.account
                    && req.conversation_id == export.chat
                    && req.range == export.range
            })
    }

    pub(super) fn selected_unique_session(&self) -> Option<&export_io::ExportSession> {
        let row = send(self.ui.sessions, LB_GETCURSEL, 0, 0).0 as usize;
        let index = self.selected_session?;
        let session = self.sessions.get(index)?;
        if self.filtered.get(row) != Some(&index)
            || [session.account_id.as_str(), session.id.as_str()]
                .iter()
                .any(|s| s.trim().is_empty() || s.trim() != *s || s.chars().any(unsafe_label))
            || self
                .sessions
                .iter()
                .filter(|s| s.account_id == session.account_id && s.id == session.id)
                .count()
                != 1
        {
            return None;
        }
        Some(session)
    }

    fn model_target(&self) -> Option<ModelTarget> {
        let session = self.selected_unique_session()?;
        if self.preview.is_some()
            || self.output.is_some()
            || matches!(self.page, Page::Preview | Page::Summary)
        {
            if self.preview.is_none() || !self.can_analyze() {
                return None;
            }
        }
        Some(ModelTarget {
            data: self.data.clone(),
            session: session.clone(),
            export: self.output.clone(),
        })
    }

    fn discard_model(&mut self) {
        self.selected_session = None;
        send(self.ui.sessions, LB_SETCURSEL, usize::MAX, 0);
        self.invalidate_preview();
        self.update_session_info();
        set_text(self.ui.back, BACK_LABEL);
        self.set_status("无法核对唯一选中的会话，请刷新并重新选择。", true);
        self.ensure_visible(self.ui.status);
    }

    pub(super) fn open_model(&mut self) {
        let Some(target) = self.model_target() else {
            self.discard_model();
            return;
        };
        self.model = None;
        self.page = Page::Model;
        set_text(self.ui.title, "本机图文模型");
        set_text(
            self.ui.back,
            if target.export.is_some() {
                "‹ 返回导出结果"
            } else {
                "‹ 返回会话"
            },
        );
        self.start(
            move || {
                let result = target.model(None);
                Ok(Job::Model(target, result, false))
            },
            "正在核对当前会话和模型设置…",
        );
    }

    pub(super) fn change_model(&mut self) {
        let Some((target, shown)) = self.model.take() else {
            return;
        };
        if !shown.editable() || self.model_target().as_ref() != Some(&target) {
            self.discard_model();
            return;
        }
        self.start(
            move || {
                let result = target.model(Some(shown));
                Ok(Job::Model(target, result, true))
            },
            "正在核对并保存此会话的模型设置…",
        );
    }

    pub(super) fn finish_model(
        &mut self,
        target: ModelTarget,
        result: Result<ModelState, String>,
        changed: bool,
    ) {
        if self.page != Page::Model {
            return;
        }
        if self.model_target().as_ref() != Some(&target) {
            self.discard_model();
            return;
        }
        let state = match result {
            Ok(state) => state,
            Err(error) => return self.set_status(&error, true),
        };
        let chat = &target.session;
        let name = chat.display_name.replace(unsafe_label, " ");
        let identity = format!(
            "{} · {}\r\n账号  {}\r\n会话  {}",
            chat.kind, name, chat.account_id, chat.id
        );
        let status = if state.custom {
            "已使用自定义配置"
        } else if state.local_model {
            "本机模型已开启"
        } else {
            "本机模型已停用"
        };
        let info = if !state.editable() {
            if state.auto_reply {
                "此会话已开启自动回复，保留原配置。如需修改，请用 CLI 核对。"
            } else {
                "保留原模型设置。如需修改，请用 CLI 核对。"
            }
        } else if changed {
            if state.local_model && target.export.is_some() {
                "已保存。返回导出结果后点「提问」或「AI 总结」即可使用。"
            } else {
                "已保存。自动回复和代发仍关闭。"
            }
        } else {
            set_text(
                self.ui.change_model,
                if state.local_model {
                    "停用本机模型"
                } else {
                    "仅此会话开启"
                },
            );
            self.model = Some((target, state));
            "仅授权此会话在本机分析文字、图片和可读附件，不会开启自动回复或代发。\r\n\r\n使用时才启动模型，首次启动最多需 120 秒。"
        };
        self.set_status(&format!("{status}\r\n{identity}\r\n\r\n{info}"), false);
    }
}

pub(super) fn unsafe_label(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
