//! A question and its citations belong to one verified export, never to a time range.
use super::*;

impl Pane {
    pub(super) fn layout_question(&self, x: i32, width: i32, mut y: i32, height: i32) -> i32 {
        let gap = self.px(5);
        let stacked = width < self.px(166);
        let button = self.px(48);
        let lines = self.px(if height >= self.px(400) { 68 } else { 42 });
        let input = if stacked { width } else { width - button - gap };
        place(self.ui.question, x, y, input, lines);
        if stacked {
            y += lines + gap;
            place(self.ui.ask, x, y, width, self.px(26));
            y += self.px(26) + gap;
        } else {
            place(self.ui.ask, x + input + gap, y, button, lines);
            y += lines + gap;
        }
        if !self.citations.is_empty() {
            place(self.ui.citations, x, y, width, self.px(220));
            y += self.px(31);
        }
        y
    }

    pub(super) fn question_text(&self) -> Result<String, String> {
        let input = self.ui.question;
        let n = unsafe { GetWindowTextLengthW(input) } as usize;
        // Even one-byte UTF-8 characters cannot fit if there are this many
        // UTF-16 code units. Avoid copying an arbitrarily large paste on each key.
        if n > export_actions::QUESTION_BYTES {
            return Err(export_actions::QUESTION_TOO_LONG.into());
        }
        let mut units = vec![0; n + 1];
        let read = unsafe { GetWindowTextW(input, &mut units) } as usize;
        let incomplete = "无法完整读取问题，请检查输入后重试。";
        if read != n {
            return Err(incomplete.into());
        }
        let question = String::from_utf16(&units[..n]).map_err(|_| incomplete)?;
        export_actions::validate_question(&question)?;
        Ok(question)
    }

    pub(super) fn edit_question(&mut self) {
        let Some(export) = self.output.as_ref().filter(|_| self.can_analyze()) else {
            return;
        };
        let count = export.count;
        let scope = if export.checked {
            "本次勾选"
        } else {
            "本次导出"
        };
        let question = self.question_text();
        set_enabled(self.ui.ask, question.is_ok());
        set_text(self.ui.title, "AI 提问");
        let (note, error) = match question {
            Err(reason) if unsafe { GetWindowTextLengthW(self.ui.question) } > 0 => (reason, true),
            _ => (
                format!(
                    "只根据{scope}的 {count} 条消息和可读取的附件回答。\r\n\r\n在上方输入完整问题，再点「提问」。例如，最后改到哪一天？分组表里小林在哪组？"
                ),
                false,
            ),
        };
        if self.answer_error != error
            || !self.citations.is_empty()
            || unsafe { GetWindowTextLengthW(self.ui.answer) } as usize
                != note.encode_utf16().count()
            || text(self.ui.answer) != note
        {
            self.set_status(&note, error);
        }
    }

    pub(super) fn submit_question(&mut self) {
        let Some(export) = self.output.clone().filter(|_| self.can_analyze()) else {
            return;
        };
        match self.question_text() {
            Ok(question) => {
                set_text(self.ui.title, "AI 提问");
                self.start_summary(export, Some(question));
            }
            Err(reason) => self.set_status(&reason, true),
        }
    }

    pub(super) fn start_summary(
        &mut self,
        export: export_io::ExportResult,
        question: Option<String>,
    ) {
        let data = self.data.clone();
        let status = if question.is_some() {
            "正在核对本次导出并回答问题…\r\n本机模型首次启动最多需 120 秒。"
        } else {
            "正在核对本次导出并生成总结…\r\n本机模型首次启动最多需 120 秒。"
        };
        self.start(
            move || {
                let answer = export_actions::summarize(&export, &data, question.as_deref())?;
                Ok(Job::Summary(export, question, answer))
            },
            status,
        );
    }

    pub(super) fn clear_citations(&mut self) {
        self.citations.clear();
        send(self.ui.citations, CB_RESETCONTENT, 0, 0);
    }

    pub(super) fn finish_summary(
        &mut self,
        export: export_io::ExportResult,
        question: Option<String>,
        answer: export_actions::Answer,
    ) {
        if self.page != Page::Summary {
            return;
        }
        if self.output.as_ref() != Some(&export)
            || !self.can_analyze()
            || question.is_some() && self.question_text().ok() != question
        {
            self.set_status("问题或导出范围已变化，请重新提问。", true);
            return;
        }
        self.set_status(&answer.text, false);
        if answer.citations.is_empty() {
            return;
        }
        let list = self.ui.citations;
        let labels = std::iter::once("原话与文件 · 顶部")
            .chain(answer.citations.iter().map(|c| c.label.as_str()));
        for (i, label) in labels.enumerate() {
            let label = wide(label);
            if send(list, CB_ADDSTRING, 0, label.as_ptr() as isize).0 != i as isize {
                // The readable, fully numbered references are still in the answer.
                self.clear_citations();
                return;
            }
        }
        self.citations = answer.citations;
        send(list, CB_SETCURSEL, 0, 0);
    }

    pub(super) fn jump_to_source(&self) {
        let row = send(self.ui.citations, CB_GETCURSEL, 0, 0).0 as usize;
        let (start, end) = if row == 0 {
            (0, 0)
        } else if let Some(citation) = self.citations.get(row - 1) {
            (citation.start, citation.end)
        } else {
            return;
        };
        let answer = self.ui.answer;
        send(answer, EM_SETSEL, start, end as isize);
        // A long quote may span more than a page. Show the beginning, including
        // the author, time and file position, instead of the final caret line.
        let line = send(answer, EM_LINEFROMCHAR, start, 0).0;
        let top = send(answer, EM_GETFIRSTVISIBLELINE, 0, 0).0;
        send(answer, EM_LINESCROLL, 0, line - top);
    }
}
