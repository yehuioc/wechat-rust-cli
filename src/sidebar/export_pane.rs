//! The archive export workflow lives in the sidebar; I/O never runs on its UI thread.
mod load_range;
mod model;
mod question;

use super::export_actions;
use super::export_io::{ModelState, ModelTarget, Preset, TIME_ZONE, TimeRange};
use super::{
    DISABLED, GREEN, INK, MUTED, PAPER, SOFT, STROKE, TRACK, create_font, draw_text, drop_font,
    export_io, export_material, fill, fill_round, place, send, set_enabled, set_text, set_visible,
    wide,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{Controls::*, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

pub(super) const CLASS: PCWSTR = w!("WeChatArchiveExportPane");
const PRESET: u16 = 401;
const SINCE: u16 = 402;
const BEFORE: u16 = 403;
const SEARCH: u16 = 404;
const SESSIONS: u16 = 405;
const REFRESH: u16 = 406;
const PREVIEW: u16 = 407;
const BACK: u16 = 408;
const MESSAGES: u16 = 409;
const ALL: u16 = 410;
const NONE: u16 = 411;
const EXPORT_RANGE: u16 = 412;
const EXPORT_SELECTED: u16 = 413;
const OPEN: u16 = 414;
const DETAIL: u16 = 415;
const KIND: u16 = 416;
const PACKAGE: u16 = 417;
const ADD: u16 = 418;
const PROJECT: u16 = 419;
const CONFIRM: u16 = 420;
const CANCEL: u16 = 421;
const SEARCH_EXPORT: u16 = 422;
const SUMMARIZE: u16 = 423;
const KEYWORD: u16 = 424;
const FIND: u16 = 425;
const ANSWER: u16 = 426;
const MODEL: u16 = 427;
const CHANGE_MODEL: u16 = 428;
const ASK_EXPORT: u16 = 429;
const QUESTION: u16 = 430;
const ASK: u16 = 431;
const CITATIONS: u16 = 432;
const LOAD_OPEN: u16 = 433;
const LOAD_CONFIRM: u16 = 434;
const BACK_LABEL: &str = "‹ 修改时间 / 会话";
const TIMER: usize = 1;
// SS_NOPREFIX (STATIC_STYLES): preserve literal '&' in names and diagnostics.
const STATIC_NO_PREFIX: WINDOW_STYLE = WINDOW_STYLE(0x80);

thread_local! {
    static PANE: RefCell<Option<Pane>> = const { RefCell::new(None) };
}

pub(super) fn busy() -> bool {
    PANE.with(|state| {
        state
            .try_borrow()
            .ok()
            .is_none_or(|state| state.as_ref().is_some_and(|pane| pane.job.is_some()))
    })
}

pub(super) fn close() {
    let window = PANE.with(|state| {
        state.try_borrow().ok().and_then(|state| {
            state
                .as_ref()
                .filter(|pane| pane.job.is_none())
                .map(|pane| pane.window)
        })
    });
    if let Some(window) = window {
        let _ = unsafe { DestroyWindow(window) };
    }
}

pub(super) fn hide() {
    PANE.with(|state| {
        if let Ok(state) = state.try_borrow() {
            if let Some(pane) = state.as_ref() {
                set_visible(pane.window, false);
            }
        }
    });
}

pub(super) fn resize(bounds: RECT) {
    PANE.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut() {
            if let Some(pane) = state.as_mut() {
                let dimensions = (bounds.left, bounds.top, bounds.right, bounds.bottom);
                let dpi = unsafe { GetDpiForWindow(pane.window) }.max(96) as i32;
                if pane.bounds != Some(dimensions) || pane.dpi != dpi {
                    pane.bounds = Some(dimensions);
                    place(
                        pane.window,
                        bounds.left,
                        bounds.top,
                        bounds.right - bounds.left,
                        bounds.bottom - bounds.top,
                    );
                    pane.layout();
                }
            }
        }
    });
}

pub(super) fn show(parent: HWND, bounds: RECT) -> windows::core::Result<HWND> {
    show_at(parent, bounds, super::project().join("data"))
}

fn show_at(parent: HWND, bounds: RECT, data: PathBuf) -> windows::core::Result<HWND> {
    if let Some(window) = PANE.with(|state| state.borrow().as_ref().map(|pane| pane.window)) {
        resize(bounds);
        set_visible(window, true);
        return Ok(window);
    }
    unsafe {
        let instance = HINSTANCE(GetWindowLongPtrW(parent, GWLP_HINSTANCE) as *mut _);
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("导出聊天"),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VSCROLL,
            bounds.left,
            bounds.top,
            (bounds.right - bounds.left).max(1),
            (bounds.bottom - bounds.top).max(1),
            Some(parent),
            None,
            Some(instance),
            None,
        )?;
        let mut pane = match Pane::new(window, instance) {
            Ok(pane) => pane,
            Err(error) => {
                let _ = DestroyWindow(window);
                return Err(error);
            }
        };
        pane.data = data;
        pane.load_sessions();
        PANE.with(|state| *state.borrow_mut() = Some(pane));
        let _ = ShowWindow(window, SW_SHOWNA);
        Ok(window)
    }
}

struct Controls {
    title: HWND,
    hint: HWND,
    time_label: HWND,
    range_info: HWND,
    preset: HWND,
    since_label: HWND,
    since: HWND,
    before_label: HWND,
    before: HWND,
    search_label: HWND,
    search: HWND,
    sessions: HWND,
    session_info: HWND,
    refresh: HWND,
    preview: HWND,
    load_open: HWND,
    load_confirm: HWND,
    back: HWND,
    context: HWND,
    kind: HWND,
    selection: HWND,
    all: HWND,
    none: HWND,
    messages: HWND,
    detail: HWND,
    export_range: HWND,
    export_selected: HWND,
    status: HWND,
    output: HWND,
    open: HWND,
    package: HWND,
    add: HWND,
    project: HWND,
    confirm: HWND,
    cancel: HWND,
    search_export: HWND,
    summarize: HWND,
    ask_export: HWND,
    question: HWND,
    ask: HWND,
    citations: HWND,
    model: HWND,
    change_model: HWND,
    keyword: HWND,
    find: HWND,
    answer: HWND,
}

impl Controls {
    fn new(window: HWND, instance: HINSTANCE) -> windows::core::Result<Self> {
        let child = |class, caption: &str, id, style| {
            let caption = wide(caption);
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(caption.as_ptr()),
                    WS_CHILD | style,
                    0,
                    0,
                    0,
                    0,
                    Some(window),
                    Some(HMENU(id as usize as *mut _)),
                    Some(instance),
                    None,
                )
            }
        };
        let label = |caption| child(w!("STATIC"), caption, 0, STATIC_NO_PREFIX);
        let button = |caption, id| {
            child(
                w!("BUTTON"),
                caption,
                id,
                WS_TABSTOP | WINDOW_STYLE((BS_OWNERDRAW | BS_NOTIFY) as u32),
            )
        };
        let edit = |id| {
            child(
                w!("EDIT"),
                "",
                id,
                WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
        };
        let readonly = |caption, id| {
            child(
                w!("EDIT"),
                caption,
                id,
                (if matches!(id, DETAIL | ANSWER) {
                    WS_TABSTOP
                } else {
                    WINDOW_STYLE(0)
                }) | WS_VSCROLL
                    | WINDOW_STYLE(
                        (ES_MULTILINE
                            | ES_READONLY
                            | ES_AUTOVSCROLL
                            | if id == ANSWER { ES_NOHIDESEL } else { 0 })
                            as u32,
                    ),
            )
        };
        let combo = |id| {
            child(
                w!("COMBOBOX"),
                "",
                id,
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32),
            )
        };
        Ok(Self {
            title: label("选择会话")?,
            hint: label("预览只读本机归档，不复制附件。")?,
            time_label: label(TIME_ZONE)?,
            range_info: label("")?,
            search_label: label("搜索群聊 / 私聊 / 助手")?,
            search: edit(SEARCH)?,
            sessions: child(
                w!("LISTBOX"),
                "",
                SESSIONS,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE(
                        (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_NODATA)
                            as u32,
                    ),
            )?,
            session_info: label("未选择 · 点击上方会话")?,
            refresh: button("刷新", REFRESH)?,
            preset: combo(PRESET)?,
            since_label: label("开始（含）")?,
            since: edit(SINCE)?,
            before_label: label("结束（不含）")?,
            before: edit(BEFORE)?,
            preview: button("先选择会话", PREVIEW)?,
            load_open: button("从微信载入…", LOAD_OPEN)?,
            load_confirm: button("载入这段", LOAD_CONFIRM)?,
            back: button(BACK_LABEL, BACK)?,
            context: label("")?,
            kind: combo(KIND)?,
            selection: label("点击消息勾选，可多选")?,
            all: button("全选", ALL)?,
            none: button("清空", NONE)?,
            messages: child(
                w!("LISTBOX"),
                "",
                MESSAGES,
                WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE(
                        (LBS_MULTIPLESEL
                            | LBS_NOTIFY
                            | LBS_NOINTEGRALHEIGHT
                            | LBS_OWNERDRAWFIXED
                            | LBS_NODATA) as u32,
                    ),
            )?,
            detail: readonly("点击一条消息查看摘要与类型", DETAIL)?,
            export_range: button("导出整段", EXPORT_RANGE)?,
            export_selected: button("仅导出勾选", EXPORT_SELECTED)?,
            status: label("")?,
            output: readonly("", 0)?,
            open: button("打开目录", OPEN)?,
            package: button("打包", PACKAGE)?,
            add: button("仅加本次材料…", ADD)?,
            project: combo(PROJECT)?,
            confirm: button("确认添加", CONFIRM)?,
            cancel: button("取消", CANCEL)?,
            search_export: button("检索本次", SEARCH_EXPORT)?,
            summarize: button("AI 总结", SUMMARIZE)?,
            ask_export: button("提问", ASK_EXPORT)?,
            model: button("本机模型", MODEL)?,
            change_model: button("", CHANGE_MODEL)?,
            keyword: edit(KEYWORD)?,
            find: button("查找", FIND)?,
            question: child(
                w!("EDIT"),
                "",
                QUESTION,
                WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32),
            )?,
            ask: button("提问", ASK)?,
            citations: combo(CITATIONS)?,
            answer: readonly("", ANSWER)?,
        })
    }

    fn setup(&self) -> [HWND; 15] {
        [
            self.hint,
            self.time_label,
            self.range_info,
            self.preset,
            self.since_label,
            self.since,
            self.before_label,
            self.before,
            self.search_label,
            self.search,
            self.sessions,
            self.session_info,
            self.refresh,
            self.preview,
            self.title,
        ]
    }

    fn preview(&self) -> [HWND; 11] {
        [
            self.back,
            self.context,
            self.kind,
            self.selection,
            self.all,
            self.none,
            self.messages,
            self.detail,
            self.export_range,
            self.export_selected,
            self.title,
        ]
    }

    fn all(&self) -> impl Iterator<Item = HWND> {
        // title appears in both pages, so enumerate it once.
        self.setup()
            .into_iter()
            .chain(self.preview().into_iter().filter(|&c| c != self.title))
            .chain([
                self.load_open,
                self.load_confirm,
                self.status,
                self.output,
                self.open,
                self.package,
                self.add,
                self.project,
                self.confirm,
                self.cancel,
                self.search_export,
                self.summarize,
                self.ask_export,
                self.question,
                self.ask,
                self.citations,
                self.model,
                self.change_model,
                self.keyword,
                self.find,
                self.answer,
            ])
    }
}

enum Job {
    Sessions(Vec<export_io::ExportSession>),
    Preview(export_io::ExportPreview),
    Loaded(
        Box<load_range::Target>,
        Result<export_io::LoadedRange, String>,
    ),
    Export(export_io::ExportResult),
    Package(export_material::Package),
    Projects(Vec<String>),
    Added(String),
    Answer(String),
    Summary(
        export_io::ExportResult,
        Option<String>,
        export_actions::Answer,
    ),
    Model(ModelTarget, Result<ModelState, String>, bool),
    Located,
    Opened,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Setup,
    Preview,
    Search,
    Summary,
    Model,
    Load,
}

impl Page {
    fn reading(self) -> bool {
        matches!(
            self,
            Self::Search | Self::Summary | Self::Model | Self::Load
        )
    }
}

struct Pane {
    window: HWND,
    data: PathBuf,
    ui: Controls,
    font: HFONT,
    meta_font: HFONT,
    title_font: HFONT,
    dpi: i32,
    bounds: Option<(i32, i32, i32, i32)>,
    scroll_y: i32,
    page: Page,
    sessions: Vec<export_io::ExportSession>,
    filtered: Vec<usize>,
    selected_session: Option<usize>,
    request: Option<export_io::ExportRequest>,
    preview: Option<export_io::ExportPreview>,
    pending_load: Option<Box<load_range::Target>>,
    loaded: Option<(usize, usize)>,
    // A list index always refers to this view, never directly to the full archive.
    shown: Vec<usize>,
    kinds: Vec<String>,
    known_gaps: usize,
    output: Option<export_io::ExportResult>,
    model: Option<(ModelTarget, ModelState)>,
    projects: Vec<String>,
    package: Option<export_material::Package>,
    status_error: bool,
    answer_error: bool,
    citations: Vec<export_actions::Citation>,
    job: Option<Receiver<Result<Job, String>>>,
}

impl Pane {
    fn new(window: HWND, instance: HINSTANCE) -> windows::core::Result<Self> {
        let ui = Controls::new(window, instance)?;
        let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
        let font = create_font(13 * dpi / 96, 400);
        let meta_font = create_font(11 * dpi / 96, 400);
        let title_font = create_font(17 * dpi / 96, 600);
        for control in ui.all() {
            send(control, WM_SETFONT, font.0 as usize, 0);
        }
        send(ui.title, WM_SETFONT, title_font.0 as usize, 0);
        for (_, label) in Preset::OPTIONS {
            let label = wide(label);
            send(ui.preset, CB_ADDSTRING, 0, label.as_ptr() as isize);
        }
        send(ui.preset, CB_SETCURSEL, 0, 0);
        send(ui.since, EM_SETLIMITTEXT, 19, 0);
        send(ui.before, EM_SETLIMITTEXT, 19, 0);
        send(ui.search, EM_SETLIMITTEXT, 200, 0);
        send(ui.keyword, EM_SETLIMITTEXT, 256, 0);
        // Leave the full draft intact. Validate the UTF-8 size before submitting.
        send(ui.question, EM_SETLIMITTEXT, 0x7ffffffe, 0);
        send(
            ui.keyword,
            EM_SETCUEBANNER,
            1,
            w!("输入关键词").as_ptr() as isize,
        );
        send(ui.answer, EM_SETLIMITTEXT, 0x7ffffffe, 0);
        let cue = wide("搜索会话名称 / 账号 / ID");
        send(ui.search, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        send(ui.detail, EM_SETLIMITTEXT, 0x7ffffffe, 0);
        let mut pane = Self {
            window,
            data: super::project().join("data"),
            ui,
            font,
            meta_font,
            title_font,
            dpi,
            bounds: None,
            scroll_y: 0,
            page: Page::Setup,
            sessions: vec![],
            filtered: vec![],
            selected_session: None,
            request: None,
            preview: None,
            pending_load: None,
            loaded: None,
            shown: vec![],
            kinds: vec![],
            known_gaps: 0,
            output: None,
            model: None,
            projects: vec![],
            package: None,
            status_error: false,
            answer_error: false,
            citations: vec![],
            job: None,
        };
        pane.update_range();
        pane.layout();
        pane.update_enabled();
        Ok(pane)
    }

    fn px(&self, value: i32) -> i32 {
        value * self.dpi / 96
    }

    fn layout(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96) as i32;
        self.layout_at_dpi(dpi);
    }

    fn layout_at_dpi(&mut self, dpi: i32) {
        // Showing/hiding the pane scrollbar changes the usable text width. Finish
        // that reflow now, before a keyboard target is measured for scrolling.
        let mut before = RECT::default();
        let _ = unsafe { GetClientRect(self.window, &mut before) };
        self.layout_pass_at_dpi(dpi);
        let mut after = RECT::default();
        if unsafe { GetClientRect(self.window, &mut after) }.is_ok() && before.right != after.right
        {
            self.layout_pass_at_dpi(dpi);
        }
    }

    fn layout_pass_at_dpi(&mut self, dpi: i32) {
        if self.dpi != dpi {
            self.dpi = dpi;
            let old_font = self.font;
            let old_meta = self.meta_font;
            let old_title = self.title_font;
            self.font = create_font(self.px(13), 400);
            self.meta_font = create_font(self.px(11), 400);
            self.title_font = create_font(self.px(17), 600);
            for control in self.ui.all() {
                send(control, WM_SETFONT, self.font.0 as usize, 1);
            }
            drop_font(old_font);
            drop_font(old_meta);
            send(self.ui.title, WM_SETFONT, self.title_font.0 as usize, 1);
            drop_font(old_title);
        }
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.window, &mut client) }.is_err() {
            return;
        }
        if self.page.reading() {
            self.layout_reader(client);
            return;
        }
        let has_status = unsafe { GetWindowTextLengthW(self.ui.status) } > 0;
        let custom = self.custom_range();
        let offer_load = self.page == Page::Setup
            && self
                .selected_session
                .and_then(|index| self.sessions.get(index))
                .is_some_and(|session| session.load_kind.is_some());
        let stack_load = offer_load && client.right < self.px(222);
        let load_extra = if stack_load { self.px(38) } else { 0 };
        let measure_width = (client.right - self.px(40)).max(self.px(50));
        let hint_height = self
            .label_height(self.ui.hint, measure_width)
            .max(self.px(22));
        let header_extra = hint_height - self.px(22);
        let session_height = self.label_height(self.ui.session_info, measure_width);
        let session_extra = session_height - self.px(22);
        let range_height = self
            .label_height(self.ui.range_info, measure_width)
            .max(self.px(40));
        let range_extra = if custom {
            0
        } else {
            range_height - self.px(40)
        };
        let context_height = self
            .label_height(self.ui.context, measure_width)
            .max(self.px(68));
        let selection_height = self
            .label_height(self.ui.selection, measure_width)
            .max(self.px(36));
        let kind_top = self.px(70) + context_height;
        let selection_top = kind_top + self.px(30);
        let actions_top = selection_top + selection_height + self.px(4);
        let messages_top = actions_top + self.px(34);
        // Reserve enough height for the complete error, including at narrow widths.
        let status_height = self.label_height(self.ui.status, measure_width);
        let checked_export = self.output.as_ref().is_some_and(|r| r.checked);
        let analyze = self.can_analyze();
        let choosing_project = !self.projects.is_empty();
        let output_height = self.px(if self.package.is_some() { 82 } else { 44 });
        let footer = if has_status {
            status_height + self.px(8)
        } else {
            0
        } + if self.output.is_some() {
            output_height
                + self.px(42
                    + if choosing_project {
                        70
                    } else if checked_export || analyze {
                        72
                    } else {
                        36
                    })
        } else {
            0
        };
        let minimum = if self.page == Page::Setup {
            self.px(if custom { 494 } else { 420 })
                + header_extra
                + range_extra
                + session_extra
                + load_extra
        } else {
            messages_top + self.px(132 + 156)
        };
        let height = client.bottom.max(minimum + footer);
        self.scroll_y = self.scroll_y.clamp(0, (height - client.bottom).max(0));
        let info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: height - 1,
            nPage: client.bottom.max(1) as u32,
            nPos: self.scroll_y,
            ..Default::default()
        };
        unsafe {
            SetScrollInfo(self.window, SB_VERT, &info, true);
        }
        let _ = unsafe { GetClientRect(self.window, &mut client) };
        let pad = self.px(10);
        let gap = self.px(6);
        let width = (client.right - pad * 2).max(self.px(50));
        let half = (width - gap) / 2;
        let footer_top = height - footer;
        let offset = self.scroll_y;
        let at = |control, x, y, width, height| place(control, x, y - offset, width, height);
        let mut visible = if self.page == Page::Setup {
            self.ui
                .setup()
                .into_iter()
                .filter(|control| {
                    if [
                        self.ui.since_label,
                        self.ui.since,
                        self.ui.before_label,
                        self.ui.before,
                    ]
                    .contains(control)
                    {
                        custom
                    } else {
                        *control != self.ui.range_info || !custom
                    }
                })
                .collect::<Vec<_>>()
        } else {
            self.ui.preview().to_vec()
        };
        if has_status {
            visible.push(self.ui.status);
        }
        if self.page == Page::Setup && self.can_open_model() {
            visible.push(self.ui.model);
        }
        if offer_load {
            visible.push(self.ui.load_open);
        }
        if self.output.is_some() {
            visible.extend([self.ui.output, self.ui.open, self.ui.package]);
            if choosing_project {
                visible.extend([self.ui.project, self.ui.confirm, self.ui.cancel]);
            } else {
                visible.push(self.ui.search_export);
                if analyze {
                    visible.extend([self.ui.summarize, self.ui.ask_export, self.ui.model]);
                }
                if checked_export {
                    visible.push(self.ui.add);
                }
            }
        }
        for control in self.ui.all() {
            set_visible(control, visible.contains(&control));
        }
        self.layout_title(pad, width, offset);
        if self.page == Page::Setup {
            set_text(
                self.ui.search_label,
                if width < self.px(200) {
                    "搜索会话"
                } else {
                    "搜索群聊 / 私聊 / 助手"
                },
            );
            at(self.ui.hint, pad, self.px(31), width, hint_height);
            at(
                self.ui.search_label,
                pad,
                self.px(58) + header_extra,
                width - self.px(62),
                self.px(20),
            );
            at(
                self.ui.refresh,
                pad + width - self.px(56),
                self.px(53) + header_extra,
                self.px(56),
                self.px(28),
            );
            at(
                self.ui.search,
                pad,
                self.px(85) + header_extra,
                width,
                self.px(28),
            );
            let time_top =
                footer_top - self.px(if custom { 206 } else { 140 }) - range_extra - load_extra;
            at(
                self.ui.sessions,
                pad,
                self.px(118) + header_extra,
                width,
                time_top - self.px(118 + 12) - header_extra - session_height,
            );
            at(
                self.ui.session_info,
                pad,
                time_top - self.px(6) - session_height,
                width,
                session_height,
            );
            at(self.ui.time_label, pad, time_top, width, self.px(20));
            at(
                self.ui.preset,
                pad,
                time_top + self.px(24),
                width,
                self.px(200),
            );
            if custom {
                at(
                    self.ui.since_label,
                    pad,
                    time_top + self.px(55),
                    width,
                    self.px(18),
                );
                at(
                    self.ui.since,
                    pad,
                    time_top + self.px(75),
                    width,
                    self.px(28),
                );
                at(
                    self.ui.before_label,
                    pad,
                    time_top + self.px(109),
                    width,
                    self.px(18),
                );
                at(
                    self.ui.before,
                    pad,
                    time_top + self.px(129),
                    width,
                    self.px(28),
                );
            } else {
                at(
                    self.ui.range_info,
                    pad,
                    time_top + self.px(58),
                    width,
                    range_height,
                );
            }
            let action_top = footer_top - self.px(38);
            let mut left = pad;
            if offer_load {
                at(
                    self.ui.load_open,
                    pad,
                    action_top - load_extra,
                    if stack_load { width } else { half },
                    self.px(32),
                );
                if !stack_load {
                    left += half + gap;
                }
            }
            at(
                self.ui.preview,
                left,
                action_top,
                width + pad - left,
                self.px(32),
            );
        } else {
            at(self.ui.back, pad, self.px(33), width, self.px(28));
            at(self.ui.context, pad, self.px(66), width, context_height);
            at(self.ui.kind, pad, kind_top, width, self.px(240));
            at(
                self.ui.selection,
                pad,
                selection_top,
                width,
                selection_height,
            );
            at(self.ui.all, pad, actions_top, half, self.px(28));
            at(
                self.ui.none,
                pad + half + gap,
                actions_top,
                half,
                self.px(28),
            );
            at(
                self.ui.messages,
                pad,
                messages_top,
                width,
                footer_top - self.px(156) - messages_top,
            );
            at(
                self.ui.detail,
                pad,
                footer_top - self.px(150),
                width,
                self.px(72),
            );
            at(
                self.ui.export_range,
                pad,
                footer_top - self.px(72),
                width,
                self.px(30),
            );
            at(
                self.ui.export_selected,
                pad,
                footer_top - self.px(36),
                width,
                self.px(30),
            );
        }
        let mut y = footer_top + self.px(4);
        if has_status {
            at(self.ui.status, pad, y, width, status_height);
            y += status_height + self.px(8);
        }
        if self.output.is_some() {
            at(self.ui.output, pad, y, width, output_height);
            y += output_height + self.px(4);
            at(self.ui.open, pad, y, half, self.px(30));
            at(self.ui.package, pad + half + gap, y, half, self.px(30));
            y += self.px(36);
            if choosing_project {
                at(self.ui.project, pad, y, width, self.px(220));
                y += self.px(34);
                at(self.ui.confirm, pad, y, half, self.px(30));
                at(self.ui.cancel, pad + half + gap, y, half, self.px(30));
            } else {
                let compact = analyze && width < self.px(194);
                set_text(
                    self.ui.search_export,
                    if compact { "检索" } else { "检索本次" },
                );
                set_text(self.ui.summarize, if compact { "总结" } else { "AI 总结" });
                let action = if analyze {
                    (width - 2 * gap) / 3
                } else {
                    width
                };
                at(self.ui.search_export, pad, y, action, self.px(30));
                if analyze {
                    at(
                        self.ui.summarize,
                        pad + action + gap,
                        y,
                        action,
                        self.px(30),
                    );
                    let x = 2 * (action + gap);
                    at(self.ui.ask_export, pad + x, y, width - x, self.px(30));
                }
                y += self.px(36);
                let mut add_width = width;
                if analyze {
                    let model = if checked_export {
                        self.model_width(width)
                    } else {
                        set_text(self.ui.model, "本机模型");
                        width
                    };
                    at(self.ui.model, pad + width - model, y, model, self.px(30));
                    add_width -= model + gap;
                }
                if checked_export {
                    set_text(
                        self.ui.add,
                        if width < self.px(176) {
                            "加材料…"
                        } else {
                            "仅加本次材料…"
                        },
                    );
                    at(self.ui.add, pad, y, add_width, self.px(30));
                }
            }
        }
        send(self.ui.sessions, LB_SETITEMHEIGHT, 0, self.px(48) as isize);
        send(self.ui.messages, LB_SETITEMHEIGHT, 0, self.px(64) as isize);
        for control in [self.ui.detail, self.ui.output] {
            self.update_text_scroll(control);
        }
        unsafe {
            // place() uses SWP_NOREDRAW. Invalidating only this clipped parent leaves
            // stale child pixels after a page switch, resize or scrollbar change.
            let _ = RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn layout_reader(&self, client: RECT) {
        // A single scrollable text control occupies the pane. The preview list,
        // its selections, the previous status and its scroll position stay intact.
        unsafe {
            let _ = ShowScrollBar(self.window, SB_VERT, false);
        }
        let query = self.page == Page::Search;
        let can_change = self.page == Page::Model && self.model.is_some();
        let confirm_load = self.page == Page::Load && self.pending_load.is_some();
        let pad = self.px(10);
        let width = (client.right - 2 * pad).max(1);
        let gap = self.px(6);
        let top = self.px(67);
        let h = self.px(30);
        let mut y = top;
        for control in self.ui.all() {
            set_visible(
                control,
                [self.ui.title, self.ui.back, self.ui.answer].contains(&control)
                    || query && [self.ui.keyword, self.ui.find].contains(&control)
                    || self.page == Page::Summary
                        && ([self.ui.model, self.ui.question, self.ui.ask].contains(&control)
                            || !self.citations.is_empty() && control == self.ui.citations)
                    || can_change && control == self.ui.change_model
                    || confirm_load && control == self.ui.load_confirm,
            );
        }
        self.layout_title(pad, width, 0);
        place(self.ui.back, pad, self.px(33), width, self.px(28));
        if self.page == Page::Summary {
            y = self.layout_question(pad, width, y, client.bottom);
        }
        if query {
            let find_width = self.px(49);
            let stacked = width < self.px(166);
            let input = if stacked {
                width
            } else {
                width - gap - find_width
            };
            place(self.ui.keyword, pad, y, input, h);
            if stacked {
                y += h + gap;
                place(self.ui.find, pad, y, width, h);
            } else {
                place(self.ui.find, pad + input + gap, y, find_width, h);
            }
            y += h + gap;
        }
        let mut bottom = client.bottom - pad;
        if can_change {
            bottom -= h;
            place(self.ui.change_model, pad, bottom, width, h);
            bottom -= gap;
        } else if confirm_load {
            bottom -= h;
            let button = if width < self.px(202) {
                width
            } else {
                (width - gap) / 2
            };
            place(
                self.ui.load_confirm,
                pad + width - button,
                bottom,
                button,
                h,
            );
            bottom -= gap;
        }
        place(self.ui.answer, pad, y, width, (bottom - y).max(1));
        self.update_text_scroll(self.ui.answer);
        unsafe {
            let _ = RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    fn custom_range(&self) -> bool {
        self.preset() == Some(Preset::Custom)
    }

    fn preset(&self) -> Option<Preset> {
        let row = send(self.ui.preset, CB_GETCURSEL, 0, 0).0 as usize;
        Preset::OPTIONS.get(row).map(|&(value, _)| value)
    }

    fn update_range(&self) {
        if let Some(preset) = self.preset().filter(|p| *p != Preset::Custom) {
            match preset.resolve("", "") {
                Ok(range) => {
                    set_text(self.ui.range_info, &range.caption());
                    if let TimeRange::Between { start, end } = range {
                        set_text(self.ui.since, &start);
                        set_text(self.ui.before, &end);
                    }
                }
                Err(error) => set_text(self.ui.range_info, &error),
            }
        }
    }

    fn label_height(&self, control: HWND, width: i32) -> i32 {
        let dc = unsafe { GetDC(Some(self.window)) };
        if dc.is_invalid() {
            return self.px(58);
        }
        let mut units = wide(&text(control));
        units.pop();
        let mut bounds = RECT {
            right: width,
            ..Default::default()
        };
        unsafe {
            let old = SelectObject(dc, self.font.into());
            DrawTextW(
                dc,
                &mut units,
                &mut bounds,
                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(self.window), dc);
        }
        bounds.bottom.max(self.px(22))
    }

    fn start(&mut self, work: impl FnOnce() -> Result<Job, String> + Send + 'static, status: &str) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        if unsafe { SetTimer(Some(self.window), TIMER, 120, None) } == 0 {
            self.job = None;
            self.set_status("无法启动后台任务，请重试。", true);
            self.update_enabled();
            return;
        }
        if std::thread::Builder::new()
            .name("wechat-archive-export".into())
            .spawn(move || {
                let _ = sender.send(work());
            })
            .is_err()
        {
            self.job = None;
            let _ = unsafe { KillTimer(Some(self.window), TIMER) };
            self.set_status("无法启动后台任务，请重试。", true);
            self.update_enabled();
            return;
        }
        self.set_status(status, false);
        self.update_enabled();
    }

    fn load_sessions(&mut self) {
        let data = self.data.clone();
        self.start(
            move || export_io::sessions(&data).map(Job::Sessions),
            "正在读取本机归档和已核实名单…",
        );
    }

    fn receive(&mut self) {
        let result = match self.job.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => result,
            Some(Err(TryRecvError::Disconnected)) => Err("后台任务意外中止，请重试。".into()),
            _ => return,
        };
        self.job = None;
        let _ = unsafe { KillTimer(Some(self.window), TIMER) };
        match result {
            Ok(Job::Sessions(sessions)) => {
                self.selected_session = self
                    .selected_session
                    .and_then(|index| self.sessions.get(index))
                    .and_then(|previous| {
                        sessions
                            .iter()
                            .position(|session| session.same_target(previous))
                    });
                self.sessions = sessions;
                if !self.filter_sessions() {
                    return;
                }
                if self.sessions.is_empty() {
                    self.set_status(
                        "本机暂无归档或已核实的会话。更新本机名单后点“刷新”。",
                        false,
                    );
                } else {
                    self.set_status("", false);
                }
            }
            Ok(Job::Loaded(target, result)) => self.finish_load(*target, result),
            Ok(Job::Preview(preview)) if self.request.is_some() => self.show_preview(preview),
            Ok(Job::Preview(_)) => {}
            Ok(Job::Export(result)) => {
                set_text(
                    self.ui.output,
                    &format!("本次导出\r\n{}", result.directory.display()),
                );
                let summary = result.summary.clone();
                let checked = result.checked;
                self.output = Some(result);
                self.set_status(&summary, false);
                self.ensure_visible(if checked {
                    self.ui.add
                } else if self.can_analyze() {
                    self.ui.model
                } else {
                    self.ui.search_export
                });
            }
            Ok(Job::Package(package)) => {
                set_text(self.ui.output, &package.caption());
                self.package = Some(package);
                set_text(self.ui.package, "定位 ZIP");
                self.set_status("压缩包与本次导出目录并列保存。", false);
                self.ensure_visible(self.ui.package);
            }
            Ok(Job::Projects(names)) => {
                self.reset_projects();
                for (index, name) in names.iter().enumerate() {
                    let label = wide(name);
                    if send(self.ui.project, CB_ADDSTRING, 0, label.as_ptr() as isize).0
                        != index as isize
                    {
                        self.reset_projects();
                        self.set_status("无法列出项目，请重试。", true);
                        self.update_enabled();
                        return;
                    }
                }
                self.projects = names;
                send(self.ui.project, CB_SETCURSEL, usize::MAX, 0);
                self.set_status("请选择同账号项目。仅添加本次勾选，不更改跟踪来源。", false);
                self.ensure_visible(self.ui.confirm);
            }
            Ok(Job::Added(message)) => {
                self.reset_projects();
                self.set_status(&message, false);
                self.ensure_visible(self.ui.status);
            }
            Ok(Job::Answer(answer)) => {
                if matches!(self.page, Page::Search | Page::Summary) {
                    self.set_status(&answer, false);
                }
            }
            Ok(Job::Summary(export, question, answer)) => {
                self.finish_summary(export, question, answer)
            }
            Ok(Job::Model(target, result, changed)) => self.finish_model(target, result, changed),
            Ok(Job::Located) => self.set_status("已请求在文件夹中定位压缩包。", false),
            Ok(Job::Opened) => self.set_status("已请求打开本次导出目录。", false),
            Err(error) => {
                self.set_status(&error, true);
                if !self.page.reading() {
                    self.ensure_visible(self.ui.status);
                }
            }
        }
        self.update_enabled();
        self.layout();
    }

    fn show_preview(&mut self, preview: export_io::ExportPreview) {
        let mut counts = BTreeMap::new();
        for message in &preview.messages {
            *counts.entry(message.kind.clone()).or_insert(0usize) += 1;
        }
        self.kinds = counts.keys().cloned().collect();
        send(self.ui.kind, CB_RESETCONTENT, 0, 0);
        let mut options = vec![format!("全部类型 · {} 条", preview.messages.len())];
        options.extend(
            counts
                .iter()
                .map(|(kind, count)| format!("{kind} · {count} 条")),
        );
        for (index, option) in options.iter().enumerate() {
            let label = wide(option);
            if send(self.ui.kind, CB_ADDSTRING, 0, label.as_ptr() as isize).0 != index as isize {
                self.invalidate_preview();
                self.set_status("无法列出消息类型，请重新预览。", true);
                return;
            }
        }
        send(self.ui.kind, CB_SETCURSEL, 0, 0);
        self.preview = Some(preview);
        self.page = Page::Preview;
        set_text(self.ui.title, "消息预览");
        self.scroll_y = 0;
        self.update_context();
        self.filter_messages();
    }

    fn filter_sessions(&mut self) -> bool {
        let query = text(self.ui.search).trim().to_lowercase();
        self.filtered = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(index, session)| {
                (query.is_empty()
                    || format!(
                        "{} {} {} {}",
                        session.display_name, session.account_id, session.id, session.kind
                    )
                    .to_lowercase()
                    .contains(&query))
                .then_some(index)
            })
            .collect();
        if send(self.ui.sessions, LB_SETCOUNT, self.filtered.len(), 0).0 < 0 {
            self.filtered.clear();
            self.selected_session = None;
            send(self.ui.sessions, LB_SETCOUNT, 0, 0);
            self.update_session_info();
            self.update_enabled();
            self.set_status("无法显示会话，请缩小搜索范围或刷新重试。", true);
            return false;
        }
        let selected = self
            .selected_session
            .and_then(|selected| self.filtered.iter().position(|&index| index == selected));
        if let Some(index) = selected {
            send(self.ui.sessions, LB_SETCURSEL, index, 0);
        } else {
            self.selected_session = None;
            send(self.ui.sessions, LB_SETCURSEL, usize::MAX, 0);
        }
        self.update_session_info();
        self.update_enabled();
        unsafe {
            let _ = InvalidateRect(Some(self.ui.sessions), None, true);
        }
        true
    }

    fn update_session_info(&self) {
        let info = self
            .selected_session
            .and_then(|index| {
                self.sessions.get(index).map(|session| {
                    format!(
                        "已选：{} · {}",
                        session.display_name,
                        self.session_meta(index)
                    )
                })
            })
            .unwrap_or_else(|| {
                if self.filtered.is_empty() {
                    if self.sessions.is_empty() {
                        "暂无可选会话 · 可点击刷新".into()
                    } else {
                        "没有匹配会话 · 换个关键词试试".into()
                    }
                } else {
                    "未选择 · 点击上方会话".into()
                }
            });
        set_text(self.ui.session_info, &info);
    }

    fn session_meta(&self, index: usize) -> String {
        let session = &self.sessions[index];
        let status = match (session.archived, session.load_kind) {
            (true, None) => "仅本机归档",
            (true, _) => "已归档",
            (false, _) => "未归档",
        };
        let mut label = format!("{} · {status} · {}", session.kind, session.account_id);
        if self.sessions.iter().any(|other| {
            other.account_id == session.account_id
                && other.id != session.id
                && other.display_name == session.display_name
                && other.kind == session.kind
        }) {
            label.push_str(&format!(" · {}", session.id));
        }
        label
    }

    fn reset_projects(&mut self) {
        self.projects.clear();
        send(self.ui.project, CB_RESETCONTENT, 0, 0);
    }

    fn selected_project(&self) -> Option<&String> {
        self.projects
            .get(send(self.ui.project, CB_GETCURSEL, 0, 0).0 as usize)
    }

    fn clear_output(&mut self) {
        self.output = None;
        self.model = None;
        self.answer_error = false;
        set_text(self.ui.keyword, "");
        set_text(self.ui.question, "");
        self.clear_citations();
        set_text(self.ui.answer, "");
        self.package = None;
        self.reset_projects();
        set_text(self.ui.package, "打包");
        set_text(self.ui.output, "");
        for control in [
            self.ui.open,
            self.ui.package,
            self.ui.add,
            self.ui.search_export,
            self.ui.summarize,
            self.ui.ask_export,
            self.ui.question,
            self.ui.ask,
            self.ui.citations,
            self.ui.keyword,
            self.ui.find,
            self.ui.project,
            self.ui.confirm,
            self.ui.cancel,
        ] {
            set_enabled(control, false);
        }
    }

    fn invalidate_preview(&mut self) {
        self.page = Page::Setup;
        set_text(self.ui.title, "选择会话");
        set_text(self.ui.back, BACK_LABEL);
        self.pending_load = None;
        self.loaded = None;
        self.preview = None;
        self.request = None;
        self.shown.clear();
        self.kinds.clear();
        self.known_gaps = 0;
        self.clear_output();
        send(self.ui.kind, CB_RESETCONTENT, 0, 0);
        send(self.ui.messages, LB_SETSEL, 0, -1);
        send(self.ui.messages, LB_SETCOUNT, 0, 0);
        set_text(self.ui.detail, "");
        set_text(self.ui.context, "");
        self.update_enabled();
    }

    fn filter_messages(&mut self) {
        self.clear_output();
        send(self.ui.messages, LB_SETSEL, 0, -1);
        send(self.ui.messages, LB_SETCOUNT, 0, 0);
        set_text(self.ui.detail, "");
        self.shown.clear();
        self.known_gaps = 0;
        let row = send(self.ui.kind, CB_GETCURSEL, 0, 0).0 as usize;
        let Some(preview) = self.preview.as_ref().filter(|_| row <= self.kinds.len()) else {
            self.update_enabled();
            self.set_status("无法确认消息类型，请重新预览。", true);
            return;
        };
        for (index, message) in preview.messages.iter().enumerate() {
            if row == 0 || message.kind == self.kinds[row - 1] {
                self.shown.push(index);
                self.known_gaps += usize::from(message.unavailable_reason.is_some());
            }
        }
        let incomplete = preview.truncated || preview.messages.len() != preview.total;
        let status = if send(self.ui.messages, LB_SETCOUNT, self.shown.len(), 0).0 < 0 {
            self.shown.clear();
            "无法显示这个范围的消息，请缩短时间后重试。"
        } else if incomplete {
            "预览不完整，请缩短时间后重新预览。"
        } else if self.shown.is_empty() {
            "未找到归档消息，请修改时间或会话。"
        } else {
            set_text(
                self.ui.detail,
                "点击消息勾选，再次点击取消。合并转发包含内层记录。附件以导出时的核对结果为准。",
            );
            ""
        };
        self.update_enabled();
        self.set_status(
            status,
            incomplete || self.shown.is_empty() && !preview.messages.is_empty(),
        );
    }

    fn message_at(&self, row: usize) -> Option<&export_io::ExportMessage> {
        self.preview.as_ref()?.messages.get(*self.shown.get(row)?)
    }

    fn complete_view(&self) -> bool {
        self.page == Page::Preview
            && self.request.is_some()
            && !self.shown.is_empty()
            && self
                .preview
                .as_ref()
                .is_some_and(|p| !p.truncated && p.total == p.messages.len())
            && send(self.ui.messages, LB_GETCOUNT, 0, 0).0 == self.shown.len() as isize
    }

    fn prepare_request(&self) -> Result<export_io::ExportRequest, String> {
        let Some(session) = self
            .selected_session
            .and_then(|index| self.sessions.get(index))
        else {
            return Err("请先选择会话。".into());
        };
        // Presets describe a relative range, so resolve them at preview time.
        // The resulting request is then frozen for both forms of export.
        let range = self
            .preset()
            .ok_or("请选择时间范围")?
            .resolve(&text(self.ui.since), &text(self.ui.before))?;
        Ok(export_io::ExportRequest {
            account_id: session.account_id.clone(),
            conversation_id: session.id.clone(),
            range,
            selected_ids: None,
        })
    }

    fn start_preview(&mut self) {
        self.invalidate_preview();
        if !self
            .selected_unique_session()
            .is_some_and(|session| session.archived)
        {
            self.set_status("请选择已归档的会话，或先按明确时段载入。", true);
            return;
        }
        let request = match self.prepare_request() {
            Ok(request) => request,
            Err(error) => {
                self.set_status(&error, true);
                return;
            }
        };
        set_text(self.ui.range_info, &request.range.caption());
        self.request = Some(request.clone());
        let data = self.data.clone();
        self.start(
            move || export_io::preview(&request, &data).map(Job::Preview),
            "正在读取归档消息…",
        );
    }

    fn update_context(&self) {
        if let Some(request) = self.request.as_ref() {
            let name = self
                .sessions
                .iter()
                .position(|s| s.account_id == request.account_id && s.id == request.conversation_id)
                .map(|index| {
                    format!(
                        "{} · {}",
                        self.sessions[index].display_name,
                        self.session_meta(index)
                    )
                })
                .unwrap_or_else(|| format!("{} · {}", request.account_id, request.conversation_id));
            let mut description = format!("{name}\r\n{TIME_ZONE}\r\n{}", request.range.caption());
            if let (Some((count, gaps)), Some(view)) = (self.loaded, self.preview.as_ref()) {
                description.push_str(&format!(
                    "\r\n本次微信读取 {count} 条 · 该段归档 {} 条\r\n",
                    view.total
                ));
                if gaps > 0 {
                    description.push_str(&format!("来源有 {gaps} 项缺口，"));
                }
                description.push_str("不代表完整历史。");
            }
            set_text(self.ui.context, &description);
        }
    }

    fn selected_ids(&self) -> Result<Vec<String>, String> {
        let invalid = "无法确认全部勾选项，请重新预览。";
        let count = send(self.ui.messages, LB_GETSELCOUNT, 0, 0).0;
        if count < 0 || count as usize > self.shown.len() {
            return Err(invalid.into());
        }
        if count == 0 {
            return Ok(vec![]);
        }
        let mut indices = vec![0i32; count as usize];
        if send(
            self.ui.messages,
            LB_GETSELITEMS,
            indices.len(),
            indices.as_mut_ptr() as isize,
        )
        .0 != count
            || indices.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid.into());
        }
        indices
            .into_iter()
            .map(|index| {
                self.message_at(index as usize)
                    .map(|m| m.id.clone())
                    .ok_or_else(|| invalid.into())
            })
            .collect()
    }

    fn update_selection(&self) {
        let count = send(self.ui.messages, LB_GETSELCOUNT, 0, 0).0;
        let total = self.preview.as_ref().map_or(0, |preview| preview.total);
        let visible = self.shown.len();
        let action = if visible == total {
            "导出整段"
        } else {
            "导出筛选结果"
        };
        set_text(
            self.ui.selection,
            &format!(
                "显示 {visible} / {total} 条 · 已勾选 {} 条\r\n预览提示缺失或待核对 {} 条",
                count.max(0),
                self.known_gaps
            ),
        );
        set_text(self.ui.export_range, &format!("{action}（{visible} 条）"));
        set_text(
            self.ui.export_selected,
            &format!("仅导出勾选（{} 条）", count.max(0)),
        );
        let ready = self.job.is_none() && self.complete_view();
        set_enabled(self.ui.export_selected, ready && count > 0);
        set_enabled(self.ui.export_range, ready && count == 0);
        set_enabled(self.ui.none, ready && count > 0);
        set_enabled(self.ui.all, ready && count >= 0 && count < visible as isize);
    }

    fn show_detail(&self) {
        let index = send(self.ui.messages, LB_GETCARETINDEX, 0, 0).0;
        if let Some(message) = self.message_at(index as usize) {
            let gap = message
                .unavailable_reason
                .as_deref()
                .filter(|reason| *reason != message.text)
                .map(|reason| format!("\r\n{reason}"))
                .unwrap_or_default();
            set_text(
                self.ui.detail,
                &format!(
                    "{} · {}\r\n{} · 摘要\r\n{}{gap}",
                    message.time, message.sender, message.kind, message.text
                ),
            );
            self.update_text_scroll(self.ui.detail);
        }
    }

    fn export_request(&self, selected_only: bool) -> Result<export_io::ExportRequest, String> {
        if !self.complete_view() {
            return Err("请先完整预览要导出的消息。".into());
        }
        let mut request = self.request.clone().ok_or("请重新选择会话")?;
        let session = self
            .selected_session
            .and_then(|index| self.sessions.get(index));
        if !session
            .is_some_and(|s| s.account_id == request.account_id && s.id == request.conversation_id)
        {
            return Err("会话已变化，请重新预览。".into());
        }
        // Even a whole-range export is a snapshot of the visible preview.
        // A newly archived message must never join an already confirmed set.
        let ids = if selected_only {
            self.selected_ids()?
        } else {
            if send(self.ui.messages, LB_GETSELCOUNT, 0, 0).0 != 0 {
                return Err("已有勾选，请清空后再导出整段。".into());
            }
            (0..self.shown.len())
                .map(|row| self.message_at(row).map(|m| m.id.clone()))
                .collect::<Option<Vec<_>>>()
                .ok_or("预览已变化，请重新预览。")?
        };
        if ids.is_empty() {
            return Err("请先勾选要导出的消息。".into());
        }
        request.selected_ids = Some(ids);
        Ok(request)
    }

    fn start_export(&mut self, selected_only: bool) {
        self.clear_output();
        let request = match self.export_request(selected_only) {
            Ok(request) => request,
            Err(error) => {
                self.set_status(&error, true);
                return;
            }
        };
        let data = self.data.clone();
        self.start(
            move || export_io::export(&request, &data, selected_only).map(Job::Export),
            "正在导出，请稍候…",
        );
    }

    fn set_status(&mut self, status: &str, error: bool) {
        if self.page.reading() {
            self.clear_citations();
            self.answer_error = error;
            set_text(self.ui.answer, status);
            send(self.ui.answer, EM_SETSEL, 0, 0);
            send(self.ui.answer, EM_SCROLLCARET, 0, 0);
            self.layout();
            return;
        }
        self.status_error = error;
        set_text(self.ui.status, status);
        self.layout();
    }

    fn update_enabled(&self) {
        let idle = self.job.is_none();
        for control in [
            self.ui.preset,
            self.ui.since,
            self.ui.before,
            self.ui.search,
            self.ui.sessions,
            self.ui.refresh,
            self.ui.back,
            self.ui.kind,
        ] {
            set_enabled(control, idle);
        }
        let session = self
            .selected_session
            .and_then(|index| self.sessions.get(index));
        let bounded = self
            .preset()
            .is_some_and(|preset| preset != Preset::AllArchived);
        set_enabled(self.ui.preview, idle && session.is_some_and(|s| s.archived));
        set_enabled(
            self.ui.load_open,
            idle && self.page == Page::Setup
                && bounded
                && session.is_some_and(|s| s.load_kind.is_some()),
        );
        set_text(
            self.ui.load_open,
            if bounded {
                "从微信载入…"
            } else {
                "请先选时段"
            },
        );
        set_enabled(
            self.ui.load_confirm,
            idle && self.page == Page::Load && self.pending_load.is_some(),
        );
        set_enabled(self.ui.model, idle && self.can_open_model());
        set_enabled(
            self.ui.change_model,
            idle && self.page == Page::Model && self.model.is_some(),
        );
        set_text(
            self.ui.preview,
            match session {
                Some(s) if s.archived => "预览消息 ›",
                Some(_) => "尚未归档",
                None => "先选择会话",
            },
        );
        set_enabled(self.ui.open, idle && self.output.is_some());
        let readable = idle && self.output.is_some() && self.projects.is_empty();
        set_enabled(self.ui.search_export, readable);
        let analyze = idle && self.can_analyze();
        set_enabled(self.ui.summarize, analyze);
        set_enabled(self.ui.ask_export, analyze);
        let asking = analyze && self.page == Page::Summary;
        set_enabled(self.ui.question, asking);
        set_enabled(self.ui.ask, asking && self.question_text().is_ok());
        set_enabled(self.ui.citations, asking && !self.citations.is_empty());
        set_enabled(self.ui.keyword, readable && self.page == Page::Search);
        set_enabled(
            self.ui.find,
            readable && self.page == Page::Search && !text(self.ui.keyword).trim().is_empty(),
        );
        set_enabled(
            self.ui.package,
            idle && self.output.is_some() && self.projects.is_empty(),
        );
        let can_add = idle && self.output.as_ref().is_some_and(|r| r.checked);
        set_enabled(self.ui.add, can_add && self.projects.is_empty());
        set_enabled(self.ui.project, can_add && !self.projects.is_empty());
        set_enabled(
            self.ui.confirm,
            can_add && self.selected_project().is_some(),
        );
        set_enabled(self.ui.cancel, can_add && !self.projects.is_empty());
        set_enabled(self.ui.messages, idle && self.complete_view());
        self.update_selection();
    }

    fn command(&mut self, id: u16, code: u32) {
        // A queued edit may arrive after starting a worker. Its result belongs
        // only to the original scope, even if the same text is entered again.
        let scope_edit =
            matches!(
                (id, code),
                (SESSIONS, LBN_SELCHANGE) | (SEARCH, EN_CHANGE) | (PRESET, CBN_SELCHANGE)
            ) || matches!(id, SINCE | BEFORE) && code == EN_CHANGE && self.custom_range();
        let changing_scope = scope_edit
            && (self.page == Page::Load || self.page == Page::Setup && self.request.is_some());
        if changing_scope && self.page == Page::Load {
            self.invalidate_preview();
        }
        if id == MODEL && code == BN_CLICKED {
            if self.job.is_none() && self.can_open_model() {
                self.open_model();
            }
            return;
        }
        if self.page.reading() {
            if self.job.is_some() {
                return;
            }
            match (id, code) {
                (BACK, BN_CLICKED) => {
                    self.model = None;
                    self.pending_load = None;
                    self.page = if matches!(self.page, Page::Model | Page::Load)
                        && self.preview.is_none()
                    {
                        Page::Setup
                    } else {
                        Page::Preview
                    };
                    set_text(
                        self.ui.title,
                        if self.page == Page::Setup {
                            "选择会话"
                        } else {
                            "消息预览"
                        },
                    );
                    set_text(self.ui.back, BACK_LABEL);
                    set_text(self.ui.keyword, "");
                    self.clear_citations();
                    set_text(self.ui.answer, "");
                    self.answer_error = false;
                    self.update_enabled();
                    self.layout();
                }
                (KEYWORD, EN_CHANGE) if self.page == Page::Search => {
                    self.answer_error = false;
                    set_text(self.ui.answer, "");
                    self.update_text_scroll(self.ui.answer);
                    set_enabled(self.ui.find, !text(self.ui.keyword).trim().is_empty());
                }
                (FIND, BN_CLICKED) if self.page == Page::Search => self.read_export(FIND),
                (QUESTION, EN_CHANGE | EN_MAXTEXT) if self.page == Page::Summary => {
                    self.edit_question()
                }
                (ASK, BN_CLICKED) if self.page == Page::Summary => self.submit_question(),
                (CITATIONS, CBN_SELCHANGE) if self.page == Page::Summary => self.jump_to_source(),
                (CHANGE_MODEL, BN_CLICKED) if self.page == Page::Model => self.change_model(),
                (LOAD_CONFIRM, BN_CLICKED) if self.page == Page::Load => self.confirm_load(),
                _ => {}
            }
            return;
        }
        // Scrolling a short pane must not leave its keyboard target outside view.
        let focus = (matches!(id, SINCE | BEFORE | SEARCH | DETAIL) && code == EN_SETFOCUS)
            || (matches!(id, SESSIONS | MESSAGES) && code == LBN_SETFOCUS)
            || (matches!(id, PRESET | KIND | PROJECT) && code == CBN_SETFOCUS as u32)
            || (matches!(
                id,
                REFRESH
                    | PREVIEW
                    | LOAD_OPEN
                    | BACK
                    | ALL
                    | NONE
                    | EXPORT_RANGE
                    | EXPORT_SELECTED
                    | OPEN
                    | PACKAGE
                    | SEARCH_EXPORT
                    | SUMMARIZE
                    | ASK_EXPORT
                    | MODEL
                    | ADD
                    | CONFIRM
                    | CANCEL
            ) && code == BN_SETFOCUS as u32);
        if focus {
            if let Some(control) = self.control(id) {
                self.ensure_visible(control);
            }
            return;
        }
        if self.job.is_some() && !changing_scope {
            return;
        }
        if id == PRESET && code == CBN_SELCHANGE as u32 {
            self.invalidate_preview();
            self.update_range();
            self.set_status("", false);
        } else if id == KIND && code == CBN_SELCHANGE as u32 && self.page == Page::Preview {
            self.filter_messages();
        } else if matches!(id, SINCE | BEFORE) && code == EN_CHANGE && self.custom_range() {
            self.invalidate_preview();
            self.set_status("", false);
        } else if id == SEARCH && code == EN_CHANGE {
            self.invalidate_preview();
            if self.filter_sessions() {
                self.set_status("", false);
            }
        } else if id == SESSIONS && code == LBN_SELCHANGE {
            let index = send(self.ui.sessions, LB_GETCURSEL, 0, 0).0;
            self.selected_session = self.filtered.get(index as usize).copied();
            self.invalidate_preview();
            self.update_session_info();
            self.set_status("", false);
        } else if id == PROJECT && code == CBN_SELCHANGE && !self.projects.is_empty() {
            self.update_enabled();
            if let Some(name) = self.selected_project() {
                self.set_status(&format!("仅添加到「{name}」，不更改跟踪来源。"), false);
            }
        } else if id == MESSAGES && code == LBN_SELCHANGE && self.complete_view() {
            self.clear_output();
            self.update_selection();
            self.show_detail();
            self.set_status("", false);
        } else if code == BN_CLICKED as u32 {
            match id {
                REFRESH => {
                    self.invalidate_preview();
                    self.load_sessions();
                }
                PREVIEW if self.page == Page::Setup => self.start_preview(),
                LOAD_OPEN if self.page == Page::Setup => self.open_load(),
                BACK => {
                    self.invalidate_preview();
                    self.scroll_y = 0;
                    self.update_range();
                    self.set_status("", false);
                }
                ALL | NONE if self.complete_view() => {
                    self.clear_output();
                    send(self.ui.messages, LB_SETSEL, usize::from(id == ALL), -1);
                    self.update_selection();
                    self.set_status("", false);
                }
                EXPORT_RANGE => self.start_export(false),
                EXPORT_SELECTED => self.start_export(true),
                SEARCH_EXPORT | SUMMARIZE | ASK_EXPORT => self.read_export(id),
                OPEN | PACKAGE | ADD | CONFIRM => self.reuse_export(id),
                CANCEL if !self.projects.is_empty() => {
                    self.reset_projects();
                    self.set_status("已取消添加。", false);
                    self.update_enabled();
                }
                _ => {}
            }
        }
    }

    fn read_export(&mut self, action: u16) {
        let Some(export) = self.output.clone().filter(|_| self.projects.is_empty()) else {
            return;
        };
        let data = self.data.clone();
        if action == FIND {
            let keyword = text(self.ui.keyword);
            if keyword.trim().is_empty() {
                return;
            }
            self.start(
                move || super::export_actions::search(&export, &data, &keyword).map(Job::Answer),
                "正在检索本次导出…",
            );
            return;
        }
        if self.page != Page::Preview {
            return;
        }
        if matches!(action, SUMMARIZE | ASK_EXPORT) {
            if !self.can_analyze() {
                return;
            }
            self.page = Page::Summary;
            set_text(self.ui.back, "‹ 返回导出结果");
            if action == SUMMARIZE {
                set_text(self.ui.title, "AI 总结");
                self.start_summary(export, None);
            } else {
                self.edit_question();
                self.update_enabled();
            }
            return;
        }
        set_text(self.ui.back, "‹ 返回导出结果");
        self.page = Page::Search;
        set_text(self.ui.title, "检索本次导出");
        self.set_status(
            &format!("仅查本次导出的 {} 条消息和可读附件。", export.count),
            false,
        );
        self.update_enabled();
    }

    fn reuse_export(&mut self, action: u16) {
        let Some(export) = self.output.clone() else {
            return;
        };
        let data = self.data.clone();
        match action {
            OPEN => self.start(
                move || {
                    let _documents = export.verify(&data)?;
                    export_io::open_directory(&export.directory, &data).map(|_| Job::Opened)
                },
                "正在核对并打开目录…",
            ),
            PACKAGE if self.projects.is_empty() => {
                if let Some(package) = self.package.clone() {
                    self.start(
                        move || package.locate(&data).map(|_| Job::Located),
                        "正在定位压缩包…",
                    );
                } else {
                    self.start(
                        move || export_material::package(&export, &data).map(Job::Package),
                        "正在核对并打包…",
                    );
                }
            }
            ADD if export.checked && self.projects.is_empty() => self.start(
                move || export_material::projects(&export, &data).map(Job::Projects),
                "正在读取同账号项目…",
            ),
            CONFIRM if export.checked => {
                if let Some(name) = self.selected_project().cloned() {
                    self.start(
                        move || export_material::add(&export, &name, &data).map(Job::Added),
                        "正在核对并添加本次材料…",
                    );
                }
            }
            _ => {}
        }
    }

    fn control(&self, id: u16) -> Option<HWND> {
        Some(match id {
            PRESET => self.ui.preset,
            KIND => self.ui.kind,
            SINCE => self.ui.since,
            BEFORE => self.ui.before,
            SEARCH => self.ui.search,
            SESSIONS => self.ui.sessions,
            REFRESH => self.ui.refresh,
            PREVIEW => self.ui.preview,
            LOAD_OPEN => self.ui.load_open,
            BACK => self.ui.back,
            MESSAGES => self.ui.messages,
            ALL => self.ui.all,
            NONE => self.ui.none,
            EXPORT_RANGE => self.ui.export_range,
            EXPORT_SELECTED => self.ui.export_selected,
            OPEN => self.ui.open,
            PACKAGE => self.ui.package,
            SEARCH_EXPORT => self.ui.search_export,
            SUMMARIZE => self.ui.summarize,
            ASK_EXPORT => self.ui.ask_export,
            QUESTION => self.ui.question,
            ASK => self.ui.ask,
            CITATIONS => self.ui.citations,
            MODEL => self.ui.model,
            ADD => self.ui.add,
            PROJECT => self.ui.project,
            CONFIRM => self.ui.confirm,
            CANCEL => self.ui.cancel,
            DETAIL => self.ui.detail,
            _ => return None,
        })
    }

    fn ensure_visible(&mut self, control: HWND) {
        let mut rect = RECT::default();
        let mut client = RECT::default();
        if unsafe { GetWindowRect(control, &mut rect) }.is_err()
            || unsafe { GetClientRect(self.window, &mut client) }.is_err()
        {
            return;
        }
        unsafe {
            MapWindowPoints(
                None,
                Some(self.window),
                std::slice::from_raw_parts_mut((&mut rect as *mut RECT).cast(), 2),
            );
        }
        let delta = if rect.top < self.px(4) {
            rect.top - self.px(4)
        } else if rect.bottom > client.bottom - self.px(4) {
            rect.bottom - client.bottom + self.px(4)
        } else {
            0
        };
        if delta != 0 {
            self.scroll_y += delta;
            // Delta and scroll_y belong to the current layout's pixel scale.
            // A DPI change gets its own full layout via WM_DPICHANGED/resize.
            self.layout_at_dpi(self.dpi);
        }
    }

    fn update_text_scroll(&self, control: HWND) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(control, &mut rect) }.is_err() {
            return;
        }
        let dc = unsafe { GetDC(Some(control)) };
        if dc.is_invalid() {
            return;
        }
        let mut metrics = TEXTMETRICW::default();
        let measured = unsafe {
            let old = SelectObject(dc, self.font.into());
            let measured = GetTextMetricsW(dc, &mut metrics).as_bool();
            SelectObject(dc, old);
            ReleaseDC(Some(control), dc);
            measured
        };
        let line_height = if measured {
            metrics.tmHeight
        } else {
            self.px(16)
        }
        .max(1);
        let overflow = unsafe { GetWindowTextLengthW(control) } > 0
            && send(control, EM_GETLINECOUNT, 0, 0).0 as i32 * line_height > rect.bottom - rect.top;
        let _ = unsafe { ShowScrollBar(control, SB_VERT, overflow) };
    }

    fn scroll(&mut self, code: u32, wheel: i32) {
        if self.page.reading() {
            if wheel != 0 {
                send(self.ui.answer, EM_LINESCROLL, 0, (-wheel / 40) as isize);
            }
            return;
        }
        let mut info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL,
            ..Default::default()
        };
        if unsafe { GetScrollInfo(self.window, SB_VERT, &mut info) }.is_err() {
            return;
        }
        self.scroll_y = if wheel != 0 {
            self.scroll_y - wheel * self.px(36) / 120
        } else {
            match code {
                x if x == SB_LINEUP.0 as u32 => self.scroll_y - self.px(28),
                x if x == SB_LINEDOWN.0 as u32 => self.scroll_y + self.px(28),
                x if x == SB_PAGEUP.0 as u32 => self.scroll_y - info.nPage as i32,
                x if x == SB_PAGEDOWN.0 as u32 => self.scroll_y + info.nPage as i32,
                x if x == SB_THUMBTRACK.0 as u32 || x == SB_THUMBPOSITION.0 as u32 => {
                    info.nTrackPos
                }
                x if x == SB_TOP.0 as u32 => 0,
                x if x == SB_BOTTOM.0 as u32 => info.nMax,
                _ => self.scroll_y,
            }
        };
        self.layout_at_dpi(self.dpi);
    }

    fn draw(&self, item: &DRAWITEMSTRUCT) {
        // The chosen chat remains visibly selected after focus moves to the time
        // preset or preview button. The request and the row use the same identity.
        let session_row = item.CtlID == u32::from(SESSIONS);
        let selected = if session_row {
            self.filtered
                .get(item.itemID as usize)
                .is_some_and(|&index| self.selected_session == Some(index))
        } else {
            item.itemState.0 & ODS_SELECTED.0 != 0
        };
        if matches!(item.CtlID as u16, SESSIONS | MESSAGES) {
            fill(
                item.hDC,
                item.rcItem,
                if selected && session_row {
                    GREEN
                } else if selected {
                    SOFT
                } else {
                    super::WHITE
                },
            );
            let (title, meta, body) = if item.CtlID == u32::from(SESSIONS) {
                let Some(session) = self
                    .filtered
                    .get(item.itemID as usize)
                    .and_then(|index| self.sessions.get(*index))
                else {
                    return;
                };
                (
                    if selected {
                        format!("✓ 已选 · {}", session.display_name)
                    } else {
                        session.display_name.clone()
                    },
                    self.session_meta(self.filtered[item.itemID as usize]),
                    String::new(),
                )
            } else {
                let Some(message) = self.message_at(item.itemID as usize) else {
                    return;
                };
                (
                    format!("{}  {}", if selected { "☑" } else { "☐" }, message.sender),
                    format!(
                        "{}{} · {}",
                        if message.unavailable_reason.is_some() {
                            "待核对 · "
                        } else {
                            ""
                        },
                        message.kind,
                        message.time.trim_end_matches(" +08:00")
                    ),
                    one_line(&message.text),
                )
            };
            let mut rect = item.rcItem;
            rect.left += self.px(9);
            rect.right -= self.px(6);
            rect.top += self.px(4);
            rect.bottom = rect.top + self.px(20);
            draw_text(
                item.hDC,
                &title,
                rect,
                self.font,
                if selected && session_row { PAPER } else { INK },
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            rect.top += self.px(22);
            rect.bottom = rect.top + self.px(15);
            draw_text(
                item.hDC,
                &meta,
                rect,
                self.meta_font,
                if selected && session_row {
                    SOFT
                } else if selected {
                    GREEN
                } else {
                    MUTED
                },
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
            if !body.is_empty() {
                rect.top += self.px(16);
                rect.bottom = rect.top + self.px(17);
                draw_text(
                    item.hDC,
                    &body,
                    rect,
                    self.meta_font,
                    MUTED,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            if selected {
                let mut marker = item.rcItem;
                marker.right = marker.left + self.px(3);
                marker.top += self.px(4);
                marker.bottom -= self.px(4);
                fill(item.hDC, marker, if session_row { PAPER } else { GREEN });
            }
        } else {
            let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
            let primary = matches!(
                item.CtlID as u16,
                PREVIEW
                    | EXPORT_RANGE
                    | EXPORT_SELECTED
                    | CONFIRM
                    | FIND
                    | ASK
                    | CHANGE_MODEL
                    | LOAD_CONFIRM
            );
            fill(item.hDC, item.rcItem, PAPER);
            fill_round(
                item.hDC,
                item.rcItem,
                self.px(6),
                if disabled {
                    DISABLED
                } else if selected && primary {
                    super::style::GREEN_PRESSED
                } else if selected {
                    STROKE
                } else if primary {
                    GREEN
                } else {
                    TRACK
                },
            );
            draw_text(
                item.hDC,
                &text(item.hwndItem),
                item.rcItem,
                self.font,
                if disabled {
                    MUTED
                } else if primary {
                    PAPER
                } else {
                    INK
                },
                DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS,
            );
        }
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let mut focus = item.rcItem;
            focus.left += self.px(3);
            focus.right -= self.px(3);
            focus.top += self.px(3);
            focus.bottom -= self.px(3);
            let _ = unsafe { DrawFocusRect(item.hDC, &focus) };
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        drop_font(self.font);
        drop_font(self.meta_font);
        drop_font(self.title_font);
    }
}

fn text(window: HWND) -> String {
    let mut buffer = vec![0; unsafe { GetWindowTextLengthW(window) } as usize + 1];
    let length = unsafe { GetWindowTextW(window, &mut buffer) } as usize;
    String::from_utf16_lossy(&buffer[..length])
}

fn one_line(text: &str) -> String {
    text.chars()
        .take(200)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

pub(super) unsafe extern "system" fn proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            PANE.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut() {
                    if state.as_ref().is_some_and(|pane| pane.window == window) {
                        state.take();
                    }
                }
            });
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        WM_ERASEBKGND => {
            let mut rect = RECT::default();
            if unsafe { GetClientRect(window, &mut rect) }.is_ok() {
                fill(HDC(wparam.0 as *mut _), rect, PAPER);
            }
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            let color = PANE
                .with(|state| {
                    state.try_borrow().ok().and_then(|state| {
                        state.as_ref().map(|pane| {
                            if pane.status_error && pane.ui.status.0 as isize == lparam.0
                                || pane.answer_error && pane.ui.answer.0 as isize == lparam.0
                            {
                                windows::Win32::Foundation::COLORREF(0x003232b0)
                            } else if [pane.ui.hint, pane.ui.range_info]
                                .iter()
                                .any(|h| h.0 as isize == lparam.0)
                            {
                                MUTED
                            } else {
                                INK
                            }
                        })
                    })
                })
                .unwrap_or(INK);
            unsafe {
                let background = if matches!(message, WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT) {
                    super::WHITE
                } else {
                    PAPER
                };
                SetTextColor(dc, color);
                SetBkColor(dc, background);
                SetDCBrushColor(dc, background);
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
        }
        WM_CLOSE => {
            if busy() {
                PANE.with(|state| {
                    if let Ok(mut state) = state.try_borrow_mut() {
                        if let Some(pane) = state.as_mut() {
                            pane.set_status("当前操作完成后可关闭。", true);
                        }
                    }
                });
            } else {
                let _ = unsafe { DestroyWindow(window) };
            }
            return LRESULT(0);
        }
        _ => {}
    }
    let handled = PANE.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let pane = state.as_mut()?;
        match message {
            WM_SIZE | WM_DPICHANGED => pane.layout(),
            WM_TIMER if wparam.0 == TIMER => pane.receive(),
            WM_VSCROLL if lparam.0 == 0 => pane.scroll((wparam.0 & 0xffff) as u32, 0),
            WM_MOUSEWHEEL => pane.scroll(0, ((wparam.0 >> 16) as i16) as i32),
            WM_COMMAND => pane.command(wparam.0 as u16, (wparam.0 >> 16) as u32),
            WM_DRAWITEM => pane.draw(unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) }),
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

#[cfg(test)]
mod render_tests;

#[cfg(test)]
mod tests {
    use super::*;
    mod range;
    use windows::Win32::{
        System::LibraryLoader::GetModuleHandleW, UI::Input::KeyboardAndMouse::IsWindowEnabled,
    };

    struct Hidden(HWND);
    impl Drop for Hidden {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn fixture() -> (Hidden, Pane) {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let parent = Hidden(
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("export parent fixture"),
                    WS_POPUP,
                    0,
                    0,
                    272,
                    660,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .unwrap(),
        );
        let child = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                w!("STATIC"),
                w!("export pane fixture"),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VSCROLL,
                0,
                0,
                272,
                660,
                Some(parent.0),
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        // Build native controls directly, with no show(), I/O, timer or focus change.
        let pane = Pane::new(child, instance).unwrap();
        (parent, pane)
    }

    fn deliver(pane: &mut Pane, result: Job) {
        let (sender, receiver) = mpsc::channel();
        pane.job = Some(receiver);
        assert!(sender.send(Ok(result)).is_ok());
        pane.receive();
    }

    #[test]
    fn hidden_question_reads_only_checked_messages_and_jumps_to_exported_file_line() {
        use std::time::{Duration, Instant};
        let question = format!(
            "--chat=outside\r\n{}小林在哪一组？问题末尾🧭",
            "对照附件原文。".repeat(170)
        );
        let (data, export, server) = export_actions::tests::question_fixture(question.clone());
        let (host, mut pane) = fixture();
        pane.data = data.0.clone();
        pane.page = Page::Preview;
        let wait = |pane: &mut Pane| {
            let until = Instant::now() + Duration::from_secs(30);
            while pane.job.is_some() {
                assert!(Instant::now() < until);
                super::super::assert_hidden_host(host.0);
                std::thread::sleep(Duration::from_millis(10));
                pane.receive();
            }
        };
        let enabled = |control| unsafe { IsWindowEnabled(control).as_bool() };
        let mut unchecked = export.clone();
        unchecked.checked = false;
        deliver(&mut pane, Job::Export(unchecked));
        pane.command(ASK_EXPORT, BN_CLICKED);
        assert!(!control_visible(pane.ui.ask_export) && !enabled(pane.ui.ask_export));
        assert!(pane.page == Page::Preview && pane.job.is_none());
        pane.invalidate_preview();
        deliver(
            &mut pane,
            Job::Sessions(vec![session("a", "chat", "合成班群")]),
        );
        send(pane.ui.sessions, LB_SETCURSEL, 0, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        pane.request = Some(export_io::ExportRequest {
            account_id: export.account.clone(),
            conversation_id: export.chat.clone(),
            range: export.range.clone(),
            selected_ids: None,
        });
        pane.page = Page::Preview;
        deliver(&mut pane, Job::Export(export.clone()));
        let sizes = [
            (155, 280, 96),
            (155, 280, 192),
            (272, 420, 144),
            (272, 660, 192),
            (420, 720, 96),
        ];
        for (w, h, dpi) in sizes {
            place(pane.window, 0, 0, w * dpi / 96, h * dpi / 96);
            pane.layout_at_dpi(dpi);
            pane.ensure_visible(pane.ui.ask_export);
            let rect = |control| child_rect(pane.window, control);
            let ask = rect(pane.ui.ask_export);
            let summarize = rect(pane.ui.summarize);
            assert!(enabled(pane.ui.ask_export) && control_visible(pane.ui.ask_export));
            assert!(
                rect(pane.ui.search_export).right < summarize.left && summarize.right < ask.left
            );
            assert!(ask.right <= w * dpi / 96 && ask.top >= 0 && ask.bottom <= h * dpi / 96);
            assert!(ask.bottom < rect(pane.ui.model).top && ask.right - ask.left >= pane.px(34));
        }
        pane.command(ASK_EXPORT, BN_CLICKED);
        assert!(pane.page == Page::Summary && pane.job.is_none());
        assert!(enabled(pane.ui.question) && !enabled(pane.ui.ask));
        assert!(text(pane.ui.answer).contains("本次勾选的 2 条消息"));
        for over in ["a".repeat(24577), "中".repeat(8193)] {
            set_text(pane.ui.question, &over);
            pane.command(QUESTION, EN_CHANGE);
            pane.command(ASK, BN_CLICKED);
            assert_eq!(text(pane.ui.question), over);
            assert!(pane.answer_error && pane.job.is_none() && !enabled(pane.ui.ask));
            assert!(text(pane.ui.answer).contains("24 KiB"));
        }
        set_text(pane.ui.question, &question);
        pane.command(QUESTION, EN_CHANGE);
        assert!(enabled(pane.ui.ask));
        pane.command(ASK, BN_CLICKED);
        assert!(pane.job.is_some() && !enabled(pane.ui.question) && !enabled(pane.ui.ask));
        pane.command(ASK, BN_CLICKED);
        pane.command(BACK, BN_CLICKED);
        assert!(pane.page == Page::Summary);
        wait(&mut pane);
        let answer = text(pane.ui.answer);
        assert!(!pane.answer_error, "{answer}");
        let listener = server.join().unwrap();
        assert_eq!(text(pane.ui.question), question);
        assert!(
            answer.contains("小林在第二组") && !answer.contains("不属于本次选择"),
            "{answer}"
        );
        assert_eq!(pane.citations.len(), 2);
        assert_eq!(send(pane.ui.citations, CB_GETCOUNT, 0, 0).0, 3);
        for (w, h, dpi) in sizes {
            place(pane.window, 0, 0, w * dpi / 96, h * dpi / 96);
            pane.layout_at_dpi(dpi);
            let rect = |control| child_rect(pane.window, control);
            let input = rect(pane.ui.question);
            let ask = rect(pane.ui.ask);
            let sources = rect(pane.ui.citations);
            let result = rect(pane.ui.answer);
            assert!(control_visible(pane.ui.model) && control_visible(pane.ui.citations));
            assert!(rect(pane.ui.title).right < rect(pane.ui.model).left);
            assert!(rect(pane.ui.back).bottom < input.top);
            assert!(input.right < ask.left || input.bottom < ask.top);
            assert!(ask.bottom < sources.top && sources.bottom < result.top);
            assert!(result.bottom <= h * dpi / 96 && result.bottom - result.top >= pane.px(90));
        }
        place(pane.window, 0, 0, 155, 280);
        pane.layout_at_dpi(96);
        let utf16 = answer.encode_utf16().collect::<Vec<_>>();
        for (i, expected) in [
            (
                1,
                &["对话.md 第 1 条", "外层发言人", "请查分组表 -Directory"][..],
            ),
            (
                2,
                &[
                    "对话.md 第 2 条",
                    "附件发言人",
                    "通知.txt",
                    "附件/",
                    "文本 第 2 行",
                    "分组表第二组为小林。",
                ][..],
            ),
        ] {
            send(pane.ui.citations, CB_SETCURSEL, i, 0);
            pane.command(CITATIONS, CBN_SELCHANGE);
            let mut start = 0u32;
            let mut end = 0u32;
            send(
                pane.ui.answer,
                EM_GETSEL,
                (&mut start as *mut u32) as usize,
                (&mut end as *mut u32) as isize,
            );
            let selected = String::from_utf16(&utf16[start as usize..end as usize]).unwrap();
            assert!(selected.starts_with(&format!("〔{i}〕")));
            let first = send(pane.ui.answer, EM_GETFIRSTVISIBLELINE, 0, 0).0;
            let line = send(pane.ui.answer, EM_LINEFROMCHAR, start as usize, 0).0;
            assert!(first > 0 && line >= first && line - first < 5);
            for value in expected {
                assert!(selected.contains(value), "{selected}");
            }
        }
        send(pane.ui.citations, CB_SETCURSEL, 0, 0);
        pane.command(CITATIONS, CBN_SELCHANGE);
        assert_eq!(send(pane.ui.answer, EM_GETFIRSTVISIBLELINE, 0, 0).0, 0);
        set_text(pane.ui.question, "改问新的问题");
        pane.command(QUESTION, EN_CHANGE);
        assert!(!text(pane.ui.answer).contains("小林在第二组"));
        assert!(pane.citations.is_empty() && !control_visible(pane.ui.citations));
        deliver(
            &mut pane,
            Job::Summary(
                export.clone(),
                Some(question),
                export_actions::Answer {
                    text: "滞后的旧答案".into(),
                    citations: vec![],
                },
            ),
        );
        assert!(pane.answer_error && text(pane.ui.answer).contains("已变化"));
        assert!(!text(pane.ui.answer).contains("滞后的旧答案"));
        std::fs::write(export.directory.join("对话.md"), "已替换").unwrap();
        pane.command(ASK, BN_CLICKED);
        wait(&mut pane);
        assert!(pane.answer_error && text(pane.ui.answer).contains("修改"));
        assert!(pane.citations.is_empty() && !text(pane.ui.answer).contains("小林在第二组"));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        pane.command(BACK, BN_CLICKED);
        pane.command(ASK_EXPORT, BN_CLICKED);
        assert_eq!(text(pane.ui.question), "改问新的问题");
        pane.command(BACK, BN_CLICKED);
        pane.invalidate_preview();
        assert!(text(pane.ui.question).is_empty());
        super::super::assert_hidden_host(host.0);
    }

    #[test]
    fn summary_reader_handles_long_text_and_replaces_it_with_the_worker_error() {
        let (parent, mut pane) = fixture();
        pane.page = Page::Summary;
        let report = "依据与出处\r\n".repeat(140);
        deliver(&mut pane, Job::Answer(report.clone()));
        assert_eq!(text(pane.ui.answer), report);
        assert!(control_visible(pane.ui.answer) && !control_visible(pane.ui.keyword));
        pane.scroll(0, -120);
        assert!(send(pane.ui.answer, EM_GETFIRSTVISIBLELINE, 0, 0).0 > 0);
        let message = "该会话未配置可用的本机模型。";
        let (sender, receiver) = mpsc::channel();
        pane.job = Some(receiver);
        sender.send(Err(message.to_owned())).unwrap();
        pane.receive();
        assert!(pane.answer_error);
        assert_eq!(text(pane.ui.answer), message);
        assert_eq!(send(pane.ui.answer, EM_GETFIRSTVISIBLELINE, 0, 0).0, 0);
        super::super::assert_hidden_host(parent.0);
    }

    fn messages() -> Vec<export_io::ExportMessage> {
        [
            ("stable-z", "文件"),
            ("stable-a", "文本"),
            ("stable-m", "图片"),
        ]
        .into_iter()
        .map(|(id, kind)| export_io::ExportMessage {
            id: id.into(),
            time: "2026-12-12 10:11:12".into(),
            sender: "同名发送者".into(),
            kind: kind.into(),
            text: "合成消息摘要".into(),
            unavailable_reason: None,
        })
        .collect()
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let path = super::super::project_files()
                .join(".tmp")
                .join(format!("sidebar-export-{:016x}", getrandom::u64().unwrap()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let base = super::super::project_files()
                .join(".tmp")
                .canonicalize()
                .unwrap();
            if self.0.canonicalize().unwrap().parent() == Some(base.as_path()) {
                std::fs::remove_dir_all(&self.0).unwrap();
            }
        }
    }

    #[test]
    fn hidden_sidebar_commands_export_only_visible_snapshot_and_forget_previous_result() {
        use crate::{
            core::store::Store,
            domain::{Conversation, ConversationKind},
        };
        use std::{
            fs,
            time::{Duration, Instant},
        };
        let data = Scratch::new();
        export_io::install_export_fixture(&data.0);
        let mut store = Store::open(&data.0).unwrap();
        store
            .save_conversations(&[Conversation {
                account_id: "account".into(),
                id: "chat".into(),
                display_name: "同文与图片".into(),
                kind: ConversationKind::Group,
                identity_verified: true,
            }])
            .unwrap();
        let insert = |n: i64, kind: &str| {
            let id = format!("id-{n}");
            let stamp = 1_767_196_800_000i64 + n * 1000;
            let msg = serde_json::json!({"account_id":"account","conversation_id":"chat","id":id,
                "timestamp_ms":stamp,"sequence":n,"sender_id":"person", "sender_name":"甲",
                "direction":"incoming","kind":kind,"text":"同一段文字","media":[]});
            store.conn.execute("INSERT INTO messages(account,conversation,id,ts,seq,json,observed) VALUES('account','chat',?1,?2,?3,?4,?2)",
                rusqlite::params![id,stamp,n,msg.to_string()]).unwrap();
        };
        insert(1, "text");
        insert(2, "image");
        insert(3, "text");
        // The user can switch applications during a long asynchronous export.
        // Check the test thread's actual activation/focus throughout the wait
        // and compare foreground handles around synchronous window operations.
        let foreground = unsafe { GetForegroundWindow() };
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        assert_ne!(
            unsafe {
                RegisterClassW(&WNDCLASSW {
                    hInstance: instance,
                    lpszClassName: CLASS,
                    lpfnWndProc: Some(super::proc),
                    ..Default::default()
                })
            },
            0
        );
        let parent = Hidden(
            unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    w!("hidden export host"),
                    WS_POPUP,
                    0,
                    0,
                    272,
                    600,
                    None,
                    None,
                    Some(instance),
                    None,
                )
            }
            .unwrap(),
        );
        let pane = show_at(
            parent.0,
            RECT {
                right: 272,
                bottom: 600,
                ..Default::default()
            },
            data.0.clone(),
        )
        .unwrap();
        let control = |id: u16| unsafe { GetDlgItem(Some(pane), i32::from(id)) }.unwrap();
        super::super::assert_hidden_host(parent.0);
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
        let command = |id: u16, code: u32| {
            let foreground = unsafe { GetForegroundWindow() };
            send(
                pane,
                WM_COMMAND,
                id as usize | ((code as usize) << 16),
                control(id).0 as isize,
            );
            super::super::assert_hidden_host(parent.0);
            assert_eq!(unsafe { GetForegroundWindow() }, foreground);
        };
        let wait = || {
            let deadline = Instant::now() + Duration::from_secs(30);
            while busy() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
                send(pane, WM_TIMER, TIMER, 0);
                super::super::assert_hidden_host(parent.0);
            }
            assert!(!busy());
            PANE.with(|p| {
                let state = p.borrow();
                let view = state.as_ref().unwrap();
                assert!(!view.status_error, "{}", text(view.ui.status));
            });
        };
        let output = || {
            PANE.with(|p| {
                p.borrow()
                    .as_ref()
                    .unwrap()
                    .output
                    .as_ref()
                    .map(|r| r.directory.clone())
            })
        };
        let exported_ids = || {
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(output().unwrap().join("messages.json")).unwrap())
                    .unwrap();
            manifest["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        wait();
        assert_eq!(send(control(SESSIONS), LB_GETCOUNT, 0, 0).0, 1);
        send(control(SESSIONS), LB_SETCURSEL, 0, 0);
        command(SESSIONS, LBN_SELCHANGE);
        assert_eq!(send(control(PRESET), CB_GETCOUNT, 0, 0).0, 7);
        send(control(PRESET), CB_SETCURSEL, 5, 0);
        command(PRESET, CBN_SELCHANGE);
        command(PREVIEW, BN_CLICKED);
        assert!(busy());
        assert!(!unsafe { IsWindowEnabled(control(SESSIONS)) }.as_bool());
        wait();
        assert!(!data.0.join("exports").exists());
        assert_eq!(send(control(MESSAGES), LB_GETCOUNT, 0, 0).0, 3);
        let text_type = PANE.with(|p| {
            let state = p.borrow();
            let view = state.as_ref().unwrap();
            assert!(text(view.ui.context).contains(TIME_ZONE));
            assert!(text(view.ui.context).contains("全部已归档"));
            assert_eq!(view.known_gaps, 1, "没有原件的图片应在预览标出");
            view.kinds.iter().position(|s| s == "普通文字").unwrap() + 1
        });
        send(control(MESSAGES), LB_SETSEL, 1, 1);
        command(MESSAGES, LBN_SELCHANGE);
        send(control(KIND), CB_SETCURSEL, text_type, 0);
        command(KIND, CBN_SELCHANGE);
        assert_eq!(send(control(MESSAGES), LB_GETCOUNT, 0, 0).0, 2);
        assert_eq!(send(control(MESSAGES), LB_GETSELCOUNT, 0, 0).0, 0);
        assert!(text(control(EXPORT_RANGE)).contains("筛选结果"));
        PANE.with(|p| assert_eq!(p.borrow().as_ref().unwrap().known_gaps, 0));
        insert(4, "text");
        drop(store);
        command(EXPORT_RANGE, BN_CLICKED);
        wait();
        assert_eq!(exported_ids(), ["id-1", "id-3"]);
        assert!(!control_visible(control(ADD)));
        assert!(unsafe { IsWindowEnabled(control(SUMMARIZE)) }.as_bool());
        assert!(control_visible(control(ASK_EXPORT)) && control_visible(control(MODEL)));
        command(SUMMARIZE, BN_CLICKED);
        wait();
        assert!(
            control_visible(control(ANSWER))
                && text(control(ANSWER)).contains("E_SUMMARY_LOCAL_MODEL")
        );
        command(BACK, BN_CLICKED);
        assert_eq!(exported_ids(), ["id-1", "id-3"]);
        command(ADD, BN_CLICKED);
        assert!(!busy(), "整段与筛选结果不能当作用户明确勾选");
        send(control(MESSAGES), LB_SETSEL, 1, 1);
        command(MESSAGES, LBN_SELCHANGE);
        assert!(output().is_none() && !control_visible(control(OPEN)));
        assert!(!unsafe { IsWindowEnabled(control(EXPORT_RANGE)) }.as_bool());
        command(EXPORT_SELECTED, BN_CLICKED);
        wait();
        assert_eq!(exported_ids(), ["id-3"]);
        assert!(control_visible(control(ADD)));
        assert!(unsafe { IsWindowEnabled(control(SUMMARIZE)) }.as_bool());
        assert!(control_visible(control(MODEL)));
        assert!(child_rect(pane, control(ADD)).right < child_rect(pane, control(MODEL)).left);
        let previous = output().unwrap();
        command(SEARCH_EXPORT, BN_CLICKED);
        assert!(!busy() && control_visible(control(KEYWORD)));
        assert!(!unsafe { IsWindowEnabled(control(FIND)) }.as_bool());
        assert!(!control_visible(control(MESSAGES)));
        assert!(!control_visible(control(ADD)));
        let keyword = wide("同一段");
        send(control(KEYWORD), WM_SETTEXT, 0, keyword.as_ptr() as isize);
        assert!(unsafe { IsWindowEnabled(control(FIND)) }.as_bool());
        command(FIND, BN_CLICKED);
        assert!(busy());
        command(BACK, BN_CLICKED);
        assert!(!unsafe { IsWindowEnabled(control(KEYWORD)) }.as_bool());
        wait();
        let answer = text(control(ANSWER));
        assert!(
            answer.contains("已命中 1 处") && answer.contains("同一段文字"),
            "{answer}"
        );
        assert_eq!(output(), Some(previous.clone()));
        PANE.with(|p| {
            let mut state = p.borrow_mut();
            let view = state.as_mut().unwrap();
            for (width, height, dpi) in [(155, 280, 96), (272, 440, 144), (272, 660, 192)] {
                place(pane, 0, 0, width * dpi / 96, height * dpi / 96);
                view.layout_at_dpi(dpi);
                let keyword = child_rect(pane, view.ui.keyword);
                let find = child_rect(pane, view.ui.find);
                let answer = child_rect(pane, view.ui.answer);
                assert!(keyword.right < find.left || keyword.bottom < find.top);
                assert!(find.bottom < answer.top && answer.bottom <= height * dpi / 96);
                assert!(answer.bottom - answer.top >= view.px(90));
            }
        });
        place(pane, 0, 0, 272, 600);
        send(
            control(KEYWORD),
            WM_SETTEXT,
            0,
            w!("另一个关键词").as_ptr() as isize,
        );
        assert!(text(control(ANSWER)).is_empty());
        command(BACK, BN_CLICKED);
        assert!(control_visible(control(MESSAGES)) && control_visible(control(ADD)));
        assert_eq!(send(control(MESSAGES), LB_GETSELCOUNT, 0, 0).0, 1);
        assert_eq!(output().as_ref(), Some(&previous));
        command(PACKAGE, BN_CLICKED);
        assert!(busy());
        wait();
        let package = PANE.with(|p| {
            p.borrow()
                .as_ref()
                .unwrap()
                .package
                .as_ref()
                .unwrap()
                .path
                .clone()
        });
        assert_eq!(&fs::read(package).unwrap()[..4], b"PK\x03\x04");
        let agenda = data.0.join("agenda");
        fs::create_dir_all(&agenda).unwrap();
        let bindings = agenda.join("project-sources.json");
        let config=serde_json::json!({"schema_version":2,"projects":[
            {"name":"项目甲","account":"account","enabled":false,"since":"2026-10-20T00:00:00+08:00","targets":[{"chat":"tracked","kind":"group","configured_name":"原有来源"}]},
            {"name":"跨账号项目","account":"other","enabled":true,"since":"2026-10-20T00:00:00+08:00","targets":[{"chat":"elsewhere","kind":"group","configured_name":"其他来源"}]}
        ]}).to_string();
        fs::write(&bindings, &config).unwrap();
        command(ADD, BN_CLICKED);
        wait();
        assert_eq!(send(control(PROJECT), CB_GETCOUNT, 0, 0).0, 1);
        assert!(!unsafe { IsWindowEnabled(control(CONFIRM)) }.as_bool());
        PANE.with(|p| {
            let mut state = p.borrow_mut();
            let view = state.as_mut().unwrap();
            for (width, height, dpi) in [(155, 280, 96), (272, 420, 144), (272, 660, 192)] {
                place(pane, 0, 0, width * dpi / 96, height * dpi / 96);
                view.layout_at_dpi(dpi);
                view.ensure_visible(view.ui.confirm);
                let open = child_rect(pane, view.ui.open);
                let package = child_rect(pane, view.ui.package);
                let project = child_rect(pane, view.ui.project);
                let confirm = child_rect(pane, view.ui.confirm);
                let cancel = child_rect(pane, view.ui.cancel);
                assert!(open.right < package.left && package.bottom < project.top);
                assert!(
                    confirm.left >= 0
                        && confirm.right < cancel.left
                        && cancel.right <= width * dpi / 96
                );
                assert!(confirm.top > project.top && confirm.bottom <= height * dpi / 96);
            }
        });
        place(pane, 0, 0, 272, 600);
        command(CONFIRM, BN_CLICKED);
        assert!(!busy() && !agenda.join("selected-materials.json").exists());
        send(control(PROJECT), CB_SETCURSEL, 0, 0);
        command(PROJECT, CBN_SELCHANGE);
        assert!(unsafe { IsWindowEnabled(control(CONFIRM)) }.as_bool());
        command(CONFIRM, BN_CLICKED);
        wait();
        assert_eq!(fs::read_to_string(&bindings).unwrap(), config);
        let index: serde_json::Value =
            serde_json::from_slice(&fs::read(agenda.join("selected-materials.json")).unwrap())
                .unwrap();
        assert_eq!(index["materials"][0]["project"], "项目甲");
        assert_eq!(
            index["materials"][0]["selected_message_ids"],
            serde_json::json!(["id-3"])
        );
        let export = PANE.with(|p| p.borrow().as_ref().unwrap().output.clone().unwrap());
        assert!(export_material::add(&export, "跨账号项目", &data.0).is_err());
        super::super::project_pane::tests::read_added_material(&data.0, true);
        assert_eq!(
            fs::read_to_string(&bindings).unwrap(),
            config,
            "新建待办不能自动订阅或改动来源"
        );
        let markdown = export.directory.join("对话.md");
        fs::write(&markdown, "已被替换").unwrap();
        // Mismatched documents must be rejected before invoking the CLI or a model.
        command(SUMMARIZE, BN_CLICKED);
        assert!(busy() && !control_visible(control(KEYWORD)));
        wait();
        assert!(PANE.with(|p| p.borrow().as_ref().unwrap().answer_error));
        assert!(control_visible(control(ANSWER)) && text(control(ANSWER)).contains("已被修改"));
        assert!(control_visible(control(MODEL)));
        command(MODEL, BN_CLICKED);
        wait();
        assert!(text(control(ANSWER)).contains("已被修改"));
        assert!(!control_visible(control(CHANGE_MODEL)));
        command(BACK, BN_CLICKED);
        assert_eq!(output().as_ref(), Some(&previous));
        assert!(control_visible(control(ADD)));
        command(SEARCH_EXPORT, BN_CLICKED);
        send(
            control(KEYWORD),
            WM_SETTEXT,
            0,
            w!("同一段").as_ptr() as isize,
        );
        command(FIND, BN_CLICKED);
        wait();
        assert!(PANE.with(|p| p.borrow().as_ref().unwrap().answer_error));
        assert!(!text(control(ANSWER)).contains("同一段文字"));
        command(BACK, BN_CLICKED);
        assert!(export_material::add(&export, "项目甲", &data.0).is_err());
        assert!(export_material::package(&export, &data.0).is_err());
        super::super::project_pane::tests::read_added_material(&data.0, false);
        send(control(KIND), CB_SETCURSEL, 0, 0);
        command(KIND, CBN_SELCHANGE);
        assert!(output().is_none() && !control_visible(control(OPEN)));
        assert!(!control_visible(control(PACKAGE)) && !control_visible(control(ADD)));
        assert!(!control_visible(control(SUMMARIZE)) && !control_visible(control(SEARCH_EXPORT)));
        assert!(text(control(ANSWER)).is_empty() && text(control(KEYWORD)).is_empty());
        assert_eq!(send(control(PROJECT), CB_GETCOUNT, 0, 0).0, 0);
        assert_eq!(send(control(MESSAGES), LB_GETSELCOUNT, 0, 0).0, 0);
        command(EXPORT_RANGE, BN_CLICKED);
        wait();
        assert_eq!(exported_ids(), ["id-1", "id-2", "id-3"]);
        command(BACK, BN_CLICKED);
        assert!(output().is_none() && !control_visible(control(OPEN)));
        assert_eq!(send(control(MESSAGES), LB_GETCOUNT, 0, 0).0, 0);
        assert!(!unsafe { IsWindowVisible(pane) }.as_bool());
        super::super::assert_hidden_host(parent.0);
        let foreground = unsafe { GetForegroundWindow() };
        drop(parent);
        unsafe { UnregisterClassW(CLASS, Some(instance)) }.unwrap();
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    #[test]
    fn hidden_export_native_multiselect_preserves_chat_identity_and_message_ids_without_focus() {
        let foreground = unsafe { GetForegroundWindow() };
        let (parent, mut pane) = fixture();
        deliver(
            &mut pane,
            Job::Sessions(vec![
                export_io::ExportSession {
                    account_id: "account-a".into(),
                    id: "friend-id".into(),
                    display_name: "同名会话".into(),
                    kind: "私聊".into(),
                    archived: true,
                    load_kind: Some("friend"),
                },
                export_io::ExportSession {
                    account_id: "account-a".into(),
                    id: "group-id".into(),
                    display_name: "同名会话".into(),
                    kind: "群聊".into(),
                    archived: true,
                    load_kind: Some("group"),
                },
                export_io::ExportSession {
                    account_id: "account-b".into(),
                    id: "friend-id".into(),
                    display_name: "同名会话".into(),
                    kind: "私聊".into(),
                    archived: true,
                    load_kind: Some("friend"),
                },
            ]),
        );
        assert_eq!(send(pane.ui.sessions, LB_GETCOUNT, 0, 0).0, 3);
        assert!(pane.selected_session.is_none(), "必须手动选择归档会话");
        send(pane.ui.sessions, LB_SETCURSEL, 2, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        let request = pane.prepare_request().unwrap();
        assert_eq!(request.account_id, "account-b");
        assert_eq!(request.conversation_id, "friend-id");
        assert!(request.selected_ids.is_none());
        assert!(text(pane.ui.session_info).starts_with("已选：同名会话"));
        assert_eq!(pane.session_meta(2), "私聊 · 已归档 · account-b");
        pane.request = Some(request);
        deliver(
            &mut pane,
            Job::Preview(export_io::ExportPreview {
                messages: messages(),
                total: 3,
                truncated: false,
            }),
        );
        assert_eq!(send(pane.ui.messages, LB_GETCOUNT, 0, 0).0, 3);
        let style = unsafe { GetWindowLongPtrW(pane.ui.messages, GWL_STYLE) } as u32;
        assert_ne!(style & LBS_NODATA as u32, 0);
        assert_ne!(style & LBS_OWNERDRAWFIXED as u32, 0);
        assert_ne!(style & LBS_MULTIPLESEL as u32, 0);
        assert_eq!(style & (LBS_HASSTRINGS | LBS_SORT) as u32, 0);
        assert!(send(pane.ui.messages, LB_SETSEL, 1, 0).0 >= 0);
        assert!(send(pane.ui.messages, LB_SETSEL, 1, 2).0 >= 0);
        send(pane.ui.messages, LB_SETCARETINDEX, 2, 0);
        pane.command(MESSAGES, LBN_SELCHANGE);
        assert_eq!(pane.selected_ids().unwrap(), ["stable-z", "stable-m"]);
        assert!(text(pane.ui.selection).contains("已勾选 2"));
        assert!(text(pane.ui.detail).contains("图片"));
        assert!(text(pane.ui.detail).contains("消息摘要"));
        assert!(unsafe { IsWindowEnabled(pane.ui.export_selected) }.as_bool());
        let selected = pane.export_request(true).unwrap();
        assert!(pane.export_request(false).is_err());
        assert!(!unsafe { IsWindowEnabled(pane.ui.export_range) }.as_bool());
        assert_eq!(selected.account_id, "account-b");
        assert_eq!(selected.conversation_id, "friend-id");
        assert_eq!(selected.selected_ids.unwrap(), ["stable-z", "stable-m"]);
        pane.command(ALL, BN_CLICKED);
        assert_eq!(
            pane.selected_ids().unwrap(),
            ["stable-z", "stable-a", "stable-m"]
        );
        pane.command(NONE, BN_CLICKED);
        assert!(pane.selected_ids().unwrap().is_empty());
        assert!(!unsafe { IsWindowEnabled(pane.ui.export_selected) }.as_bool());
        assert!(unsafe { IsWindowEnabled(pane.ui.export_range) }.as_bool());

        // A different same-name chat invalidates both the preview and its selections.
        pane.command(BACK, BN_CLICKED);
        send(pane.ui.sessions, LB_SETCURSEL, 1, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        let other = pane.prepare_request().unwrap();
        assert_eq!(other.account_id, "account-a");
        assert_eq!(other.conversation_id, "group-id");
        assert!(pane.preview.is_none());
        assert!(pane.request.is_none());
        assert!(pane.output.is_none());
        assert_eq!(send(pane.ui.messages, LB_GETCOUNT, 0, 0).0, 0);
        assert!(!unsafe { IsWindowEnabled(pane.ui.export_range) }.as_bool());
        pane.request = Some(other);
        deliver(
            &mut pane,
            Job::Preview(export_io::ExportPreview {
                messages: messages(),
                total: 6,
                truncated: true,
            }),
        );
        assert!(!unsafe { IsWindowEnabled(pane.ui.export_range) }.as_bool());
        assert!(!unsafe { IsWindowEnabled(pane.ui.export_selected) }.as_bool());
        assert!(text(pane.ui.status).contains("预览不完整"));
        assert!(!unsafe { IsWindowEnabled(pane.ui.messages) }.as_bool());
        pane.command(MESSAGES, LBN_SELCHANGE);
        assert!(text(pane.ui.status).contains("预览不完整"));
        assert!(!unsafe { IsWindowVisible(parent.0) }.as_bool());
        assert!(!unsafe { IsWindowVisible(pane.window) }.as_bool());
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    fn control_visible(control: HWND) -> bool {
        (unsafe { GetWindowLongPtrW(control, GWL_STYLE) } as u32) & WS_VISIBLE.0 != 0
    }

    fn child_rect(parent: HWND, child: HWND) -> RECT {
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(child, &mut rect).unwrap();
            MapWindowPoints(
                None,
                Some(parent),
                std::slice::from_raw_parts_mut((&mut rect as *mut RECT).cast(), 2),
            );
        }
        rect
    }

    fn session(account: &str, id: &str, name: &str) -> export_io::ExportSession {
        export_io::ExportSession {
            account_id: account.into(),
            id: id.into(),
            display_name: name.into(),
            kind: "私聊".into(),
            archived: true,
            load_kind: Some("friend"),
        }
    }

    #[test]
    fn model_actions_reject_missing_duplicate_and_changed_targets() {
        let (host, mut pane) = fixture();
        let a = session("a", "friend", "同名");
        let b = session("b", "friend", "同名");
        deliver(&mut pane, Job::Sessions(vec![a.clone(), a.clone()]));
        pane.command(MODEL, BN_CLICKED);
        assert!(pane.job.is_none() && !control_visible(pane.ui.model));
        send(pane.ui.sessions, LB_SETCURSEL, 0, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        pane.command(MODEL, BN_CLICKED);
        assert!(pane.job.is_none() && pane.selected_session.is_none());

        deliver(&mut pane, Job::Sessions(vec![a.clone(), b]));
        let target = ModelTarget {
            data: pane.data.clone(),
            session: a,
            export: None,
        };
        let state = ModelState {
            local_model: false,
            custom: false,
            auto_reply: false,
            reply_generation: 0,
        };
        for before_receive in [true, false] {
            send(pane.ui.sessions, LB_SETCURSEL, 0, 0);
            pane.command(SESSIONS, LBN_SELCHANGE);
            pane.page = Page::Model;
            if before_receive {
                send(pane.ui.sessions, LB_SETCURSEL, 1, 0);
            }
            deliver(&mut pane, Job::Model(target.clone(), Ok(state), false));
            if !before_receive {
                assert!(control_visible(pane.ui.change_model));
                send(pane.ui.sessions, LB_SETCURSEL, 1, 0);
                pane.command(CHANGE_MODEL, BN_CLICKED);
            }
            assert!(pane.job.is_none() && pane.model.is_none() && pane.page == Page::Setup);
            assert!(text(pane.ui.answer).is_empty() && !control_visible(pane.ui.change_model));
        }
        super::super::assert_hidden_host(host.0);
    }

    #[test]
    #[ignore = "requires matching debug wechat-cli.exe, no model or active desktop"]
    fn hidden_model_cli_changes_only_explicit_verified_chat_and_rereads_after_restart() {
        use crate::{
            core::{config::ReplyConfig, store::Store},
            domain::{Conversation, ConversationKind},
        };
        use std::time::{Duration, Instant};
        let data = Scratch::new();
        export_io::install_export_fixture(&data.0);
        let mut db = Store::open(&data.0).unwrap();
        for account in ["first", "second", "third"] {
            db.save_conversations(&[Conversation {
                account_id: account.into(),
                id: "shared".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Friend,
                identity_verified: account != "third",
            }])
            .unwrap();
            let msg = serde_json::json!({"account_id":account,"conversation_id":"shared","id":"id-1",
                "timestamp_ms":1767196800000i64,"sequence":1,"sender_id":"person","sender_name":"甲",
                "direction":"incoming","kind":"text","text":"本机模型设置测试","media":[]});
            db.conn.execute("INSERT INTO messages(account,conversation,id,ts,seq,json,observed) VALUES(?1,'shared','id-1',1767196800000,1,?2,1767196800000)",
                rusqlite::params![account,msg.to_string()]).unwrap();
        }
        let config = |account| db.config(account, "shared").unwrap();
        let wait = |pane: &mut Pane, host| {
            let limit = Instant::now() + Duration::from_secs(30);
            while pane.job.is_some() {
                assert!(Instant::now() < limit);
                super::super::assert_hidden_host(host);
                std::thread::sleep(Duration::from_millis(10));
                pane.receive();
            }
            super::super::assert_hidden_host(host);
        };
        let pick = |pane: &mut Pane, row| {
            send(pane.ui.sessions, LB_SETCURSEL, row, 0);
            pane.command(SESSIONS, LBN_SELCHANGE);
            assert!(control_visible(pane.ui.model));
        };
        let load = || {
            let (host, mut pane) = fixture();
            pane.data = data.0.clone();
            pane.load_sessions();
            wait(&mut pane, host.0);
            assert_eq!(pane.sessions.len(), 3);
            assert!(!control_visible(pane.ui.model) && pane.model.is_none());
            (host, pane)
        };
        {
            let (host, mut pane) = load();
            pick(&mut pane, 1);
            assert_eq!(pane.sessions[1].account_id, "second");
            send(pane.ui.preset, CB_SETCURSEL, 5, 0);
            pane.command(PRESET, CBN_SELCHANGE);
            pane.command(PREVIEW, BN_CLICKED);
            wait(&mut pane, host.0);
            pane.command(ALL, BN_CLICKED);
            pane.command(EXPORT_SELECTED, BN_CLICKED);
            wait(&mut pane, host.0);
            assert!(pane.output.is_some(), "{}", text(pane.ui.status));
            let directory = pane.output.as_ref().unwrap().directory.clone();
            for (width, height, dpi) in [(155, 280, 96), (272, 420, 144), (272, 660, 192)] {
                place(pane.window, 0, 0, width * dpi / 96, height * dpi / 96);
                pane.layout_at_dpi(dpi);
                pane.ensure_visible(pane.ui.model);
                let add = child_rect(pane.window, pane.ui.add);
                let model = child_rect(pane.window, pane.ui.model);
                assert!(add.right < model.left && model.bottom <= height * dpi / 96);
            }
            pane.command(MODEL, BN_CLICKED);
            assert!(pane.job.is_some() && !control_visible(pane.ui.change_model));
            pane.command(CHANGE_MODEL, BN_CLICKED);
            pane.command(BACK, BN_CLICKED);
            wait(&mut pane, host.0);
            assert!(pane.model.is_some(), "{}", text(pane.ui.answer));
            assert!(
                text(pane.ui.answer).contains("second")
                    && text(pane.ui.answer).contains("不会开启")
            );
            assert!(db.configs().unwrap().is_empty());
            assert_eq!(text(pane.ui.change_model), "仅此会话开启");
            assert!(
                child_rect(pane.window, pane.ui.answer).bottom
                    < child_rect(pane.window, pane.ui.change_model).top
            );
            pane.command(CHANGE_MODEL, BN_CLICKED);
            pane.command(CHANGE_MODEL, BN_CLICKED);
            wait(&mut pane, host.0);
            assert!(
                text(pane.ui.answer).contains("已开启"),
                "{}",
                text(pane.ui.answer)
            );
            pane.command(CHANGE_MODEL, BN_CLICKED);
            assert!(pane.job.is_none() && !control_visible(pane.ui.change_model));
            let saved = config("second");
            assert!(matches!(saved.reply, ReplyConfig::FullModel(_)) && !saved.auto_reply);
            assert_eq!(saved.reply_generation, 1);
            assert_eq!(config("first").reply_generation, 0);
            pane.command(BACK, BN_CLICKED);
            assert!(pane.page == Page::Preview);
            assert_eq!(pane.output.as_ref().unwrap().directory, directory);
            assert_eq!(send(pane.ui.messages, LB_GETSELCOUNT, 0, 0).0, 1);
        }
        let (host, mut pane) = load();
        let click = |pane: &mut Pane, id| {
            pane.command(id, BN_CLICKED);
            wait(pane, host.0);
        };
        pick(&mut pane, 1);
        click(&mut pane, MODEL);
        assert_eq!(text(pane.ui.change_model), "停用本机模型");
        // Simulate an existing configuration, never run a reply worker.
        let mut active = config("second");
        active.auto_reply = true;
        db.save_config(&active).unwrap();
        let saved = config("second");
        click(&mut pane, BACK);
        click(&mut pane, MODEL);
        assert!(text(pane.ui.answer).contains("已开启自动回复"));
        assert!(!control_visible(pane.ui.change_model));
        click(&mut pane, CHANGE_MODEL);
        assert_eq!(config("second"), saved);
        active.auto_reply = false;
        db.save_config(&active).unwrap();
        click(&mut pane, BACK);
        click(&mut pane, MODEL);
        assert!(control_visible(pane.ui.change_model));
        let generation = config("second").reply_generation;
        click(&mut pane, CHANGE_MODEL);
        let disabled = config("second");
        assert_eq!(disabled.reply_generation, generation + 1);
        assert!(matches!(disabled.reply, ReplyConfig::Template { .. }) && !disabled.auto_reply);
        click(&mut pane, BACK);
        assert!(pane.page == Page::Setup);
        pick(&mut pane, 0);
        click(&mut pane, MODEL);
        assert!(text(pane.ui.answer).contains("first") && !text(pane.ui.answer).contains("second"));
        let initial = config("first");
        let mut custom = config("first");
        custom.reply = ReplyConfig::Template {
            text: "已有自定义设置".into(),
        };
        db.save_config(&custom).unwrap();
        db.save_config(&initial).unwrap();
        // Same booleans, different generation, so the earlier consent is stale.
        let restored = config("first");
        click(&mut pane, CHANGE_MODEL);
        assert!(pane.answer_error && text(pane.ui.answer).contains("已变化"));
        assert_eq!(config("first"), restored);
        db.save_config(&custom).unwrap();
        let saved = config("first");
        click(&mut pane, BACK);
        click(&mut pane, MODEL);
        assert!(text(pane.ui.answer).contains("自定义") && !control_visible(pane.ui.change_model));
        click(&mut pane, CHANGE_MODEL);
        assert_eq!(config("first"), saved);
        click(&mut pane, BACK);
        pick(&mut pane, 2);
        click(&mut pane, MODEL);
        assert!(pane.answer_error && !control_visible(pane.ui.change_model));
        assert_eq!(config("third").reply_generation, 0);
        assert!(db.jobs(10).unwrap().is_empty());
    }

    #[test]
    fn hidden_export_picker_exposes_real_selection_and_clears_it_when_search_hides_chat() {
        let foreground = unsafe { GetForegroundWindow() };
        let (_parent, mut pane) = fixture();
        deliver(
            &mut pane,
            Job::Sessions(vec![
                session("a", "friend", "bob"),
                session("a", "other", "其他会话"),
            ]),
        );
        assert!(text(pane.ui.session_info).contains("未选择"));
        assert!(!unsafe { IsWindowEnabled(pane.ui.preview) }.as_bool());
        assert_eq!(text(pane.ui.preview), "先选择会话");
        assert!(
            !control_visible(pane.ui.status),
            "正常列表不占用空洞的状态区"
        );
        for label in [pane.ui.session_info, pane.ui.context, pane.ui.status] {
            let mut class = [0u16; 32];
            let length = unsafe { GetClassNameW(label, &mut class) } as usize;
            assert!(String::from_utf16_lossy(&class[..length]).eq_ignore_ascii_case("static"));
            assert_eq!(
                unsafe { GetWindowLongPtrW(label, GWL_STYLE) } as u32 & WS_VSCROLL.0,
                0
            );
        }
        assert_eq!(pane.session_meta(0), "私聊 · 已归档 · a");
        send(pane.ui.sessions, LB_SETCURSEL, 0, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        assert_eq!(pane.selected_session, Some(0));
        assert_eq!(text(pane.ui.session_info), "已选：bob · 私聊 · 已归档 · a");
        assert!(unsafe { IsWindowEnabled(pane.ui.preview) }.as_bool());
        assert!(text(pane.ui.preview).contains("预览消息"));
        set_text(pane.ui.search, "other");
        pane.command(SEARCH, EN_CHANGE);
        assert!(pane.selected_session.is_none());
        assert_eq!(send(pane.ui.sessions, LB_GETCURSEL, 0, 0).0, -1);
        assert!(pane.prepare_request().is_err());
        assert!(!unsafe { IsWindowEnabled(pane.ui.preview) }.as_bool());
        assert!(text(pane.ui.session_info).contains("未选择"));
        set_text(pane.ui.search, "no-such-session");
        pane.command(SEARCH, EN_CHANGE);
        assert!(text(pane.ui.session_info).contains("没有匹配会话"));
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    #[test]
    fn hidden_export_picker_moves_identity_to_metadata_and_resolves_presets_at_preview_time() {
        let (_parent, mut pane) = fixture();
        deliver(
            &mut pane,
            Job::Sessions(vec![
                session("a", "friend", "同名"),
                session("b", "friend", "同名"),
                session("a", "other", "同名"),
                session("a", "literal", "合法名称  ·  a/literal"),
            ]),
        );
        assert_eq!(pane.session_meta(0), "私聊 · 已归档 · a · friend");
        assert_eq!(pane.session_meta(1), "私聊 · 已归档 · b");
        assert_eq!(pane.session_meta(2), "私聊 · 已归档 · a · other");
        send(pane.ui.sessions, LB_SETCURSEL, 3, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        assert_eq!(
            text(pane.ui.session_info),
            "已选：合法名称  ·  a/literal · 私聊 · 已归档 · a"
        );
        send(pane.ui.sessions, LB_SETCURSEL, 1, 0);
        pane.command(SESSIONS, LBN_SELCHANGE);
        set_text(pane.ui.since, "2001-01-01 00:00:00");
        set_text(pane.ui.before, "2001-01-02 00:00:00");
        let recent = pane.prepare_request().unwrap();
        assert!(!recent.range.caption().contains("2001-01-01"));
        send(pane.ui.preset, CB_SETCURSEL, 1, 0);
        let today = pane.prepare_request().unwrap();
        assert_eq!(today.range, Preset::Today.resolve("", "").unwrap());
        send(pane.ui.preset, CB_SETCURSEL, 6, 0);
        let custom = pane.prepare_request().unwrap();
        assert_eq!(
            custom.range,
            TimeRange::Between {
                start: "2001-01-01 00:00:00".into(),
                end: "2001-01-02 00:00:00".into()
            }
        );
        assert_eq!(today.account_id, "b");
    }

    #[test]
    fn hidden_export_picker_reflows_conversation_then_time_and_keeps_custom_fields_conditional() {
        let foreground = unsafe { GetForegroundWindow() };
        let (_parent, mut pane) = fixture();
        for dpi in [96, 144, 192] {
            for (width, height) in [(155, 280), (272, 420), (272, 660), (420, 720)] {
                place(pane.window, 0, 0, width * dpi / 96, height * dpi / 96);
                for custom in [false, true] {
                    pane.page = Page::Setup;
                    pane.scroll_y = 0;
                    send(pane.ui.preset, CB_SETCURSEL, if custom { 6 } else { 0 }, 0);
                    pane.layout_at_dpi(dpi);
                    assert_eq!(control_visible(pane.ui.since), custom);
                    assert_eq!(control_visible(pane.ui.before), custom);
                    assert_eq!(control_visible(pane.ui.range_info), !custom);
                    let search = child_rect(pane.window, pane.ui.search);
                    let rows = child_rect(pane.window, pane.ui.sessions);
                    let summary = child_rect(pane.window, pane.ui.session_info);
                    let time = child_rect(pane.window, pane.ui.time_label);
                    let preview = child_rect(pane.window, pane.ui.preview);
                    assert!(search.bottom < rows.top && rows.bottom < summary.top);
                    assert!(summary.bottom <= time.top && time.bottom < preview.top);
                    assert!(rows.bottom - rows.top >= pane.px(120));
                    if custom {
                        assert!(child_rect(pane.window, pane.ui.before).bottom < preview.top);
                    } else {
                        assert!(child_rect(pane.window, pane.ui.range_info).bottom < preview.top);
                    }
                    let mut client = RECT::default();
                    unsafe { GetClientRect(pane.window, &mut client) }.unwrap();
                    for control in pane.ui.all().filter(|&c| control_visible(c)) {
                        let rect = child_rect(pane.window, control);
                        assert!(
                            rect.left >= 0 && rect.right <= client.right,
                            "dpi={dpi} width={width}: {rect:?}"
                        );
                        assert!(rect.bottom > rect.top && rect.right > rect.left);
                    }
                    pane.ensure_visible(pane.ui.preview);
                    let preview = child_rect(pane.window, pane.ui.preview);
                    assert_eq!(pane.dpi, dpi, "键盘滚动必须沿用被测布局的像素尺度");
                    assert!(
                        preview.top >= 0 && preview.bottom <= client.bottom,
                        "dpi={dpi} width={width} height={height} custom={custom} scroll={} preview={preview:?} client={client:?}",
                        pane.scroll_y
                    );
                    let settled = preview;
                    pane.layout_at_dpi(dpi);
                    let reflowed = child_rect(pane.window, pane.ui.preview);
                    assert_eq!(
                        (settled.top, settled.bottom),
                        (reflowed.top, reflowed.bottom),
                        "滚动条出现后的文字换行应在首次布局内稳定"
                    );
                    pane.scroll(SB_BOTTOM.0 as u32, 0);
                    assert_eq!(pane.dpi, dpi, "滚动条事件不能悄悄更换布局DPI");
                }
                pane.page = Page::Preview;
                pane.scroll_y = 0;
                pane.request = Some(export_io::ExportRequest {
                    account_id: "synthetic-account-with-a-long-identity".into(),
                    conversation_id: "synthetic-conversation-with-a-long-identity".into(),
                    range: TimeRange::Between {
                        start: "2026-12-12 00:00:00".into(),
                        end: "2026-12-13 00:00:00".into(),
                    },
                    selected_ids: None,
                });
                pane.preview = Some(export_io::ExportPreview {
                    messages: messages(),
                    total: 3,
                    truncated: false,
                });
                pane.update_context();
                pane.update_selection();
                pane.layout_at_dpi(dpi);
                let context = child_rect(pane.window, pane.ui.context);
                let selection = child_rect(pane.window, pane.ui.selection);
                let all = child_rect(pane.window, pane.ui.all);
                let rows = child_rect(pane.window, pane.ui.messages);
                let detail = child_rect(pane.window, pane.ui.detail);
                assert!(context.bottom < selection.top && selection.bottom < all.top);
                assert!(all.bottom < rows.top && rows.bottom < detail.top);
                let mut client = RECT::default();
                unsafe { GetClientRect(pane.window, &mut client) }.unwrap();
                for control in pane.ui.all().filter(|&c| control_visible(c)) {
                    let rect = child_rect(pane.window, control);
                    assert!(rect.left >= 0 && rect.right <= client.right);
                }
                pane.ensure_visible(pane.ui.export_selected);
                let action = child_rect(pane.window, pane.ui.export_selected);
                assert_eq!(pane.dpi, dpi);
                assert!(
                    action.top >= 0 && action.bottom <= client.bottom,
                    "dpi={dpi} width={width} height={height} scroll={} action={action:?} client={client:?}",
                    pane.scroll_y
                );
            }
        }
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
    }

    #[test]
    fn hidden_export_long_errors_have_complete_wrapped_space_without_fake_edit_scrollbars() {
        let (_parent, mut pane) = fixture();
        let error = "读取归档失败：这是合成的完整错误内容，请核对归档后重试。".repeat(24);
        pane.set_status(&error, true);
        assert!(pane.status_error);
        assert_eq!(text(pane.ui.status), error);
        let rect = child_rect(pane.window, pane.ui.status);
        assert!(
            rect.bottom - rect.top >= pane.label_height(pane.ui.status, rect.right - rect.left)
        );
        assert_eq!(
            unsafe { GetWindowLongPtrW(pane.ui.status, GWL_STYLE) } as u32 & WS_VSCROLL.0,
            0
        );
        pane.ensure_visible(pane.ui.preview);
        let mut client = RECT::default();
        unsafe { GetClientRect(pane.window, &mut client) }.unwrap();
        assert!(child_rect(pane.window, pane.ui.preview).bottom <= client.bottom);
        pane.set_status("", false);
        assert!(!control_visible(pane.ui.status));
    }
}
