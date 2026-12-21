use super::{
    Agenda, DISABLED, GREEN, INK, MUTED, PAPER, SOFT, STROKE, TRACK, WHITE, create_font, draw_text,
    draw_title, drop_font, export_material, fill, fill_round, place, project,
    projects::{self, Project, SaveInput},
    send, set_enabled, set_text, set_visible,
    tasks::Actions,
    wide,
};
use crate::domain::{Conversation, ConversationKind};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::SystemTime,
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{Controls::*, HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

pub(super) const CLASS: PCWSTR = w!("WeChatAgendaProjectPane");
const PROJECT: u16 = 201;
const NEW: u16 = 202;
const EDIT: u16 = 203;
const TOGGLE: u16 = 204;
const CHANGES: u16 = 205;
const CURRENT: u16 = 206;
const ROWS: u16 = 207;
const ORIGIN: u16 = 208;
const WORK: u16 = 209;
const NAME: u16 = 210;
const ACCOUNT: u16 = 211;
const SEARCH: u16 = 212;
const CHATS: u16 = 213;
const SAVE: u16 = 214;
const CANCEL: u16 = 215;
const REFRESH: u16 = 216;
const SUMMARY: u16 = 217;
const DETAIL: u16 = 218;
const STATUS: u16 = 219;
const MANAGE: u16 = 220;
const DETAIL_OPEN: u16 = 221;
const BACK: u16 = 222;
const PAGE_TITLE: u16 = 223;
const MATERIALS: u16 = 224;
const MATERIAL: u16 = 225;
const OPEN_MATERIAL: u16 = 226;
const CREATE_TASK: u16 = 227;
const TASK_TITLE: u16 = 228;
const TASK_DATE: u16 = 229;
const CONFIRM_TASK: u16 = 230;
const TIMER: usize = 1;

thread_local! { static TRACKER: RefCell<Option<Tracker>> = const { RefCell::new(None) }; }

pub(super) fn origin_status(message: &str) {
    TRACKER.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut() && let Some(pane) = state.as_mut() {
            pane.set_status(message, false);
        }
    });
}

pub(super) fn busy() -> bool {
    TRACKER.with(|s| {
        s.try_borrow().ok().is_none_or(|s| {
            s.as_ref().is_some_and(|t| {
                t.job.is_some() || t.origin_read.is_some() || !t.retired_reads.is_empty()
            })
        })
    })
}

pub(super) fn editing() -> bool {
    TRACKER.with(|state| {
        state.try_borrow().ok().is_none_or(|s| {
            s.as_ref()
                .is_some_and(|t| t.editor.is_some() || t.page == Page::Draft)
        })
    })
}

pub(super) fn close() {
    let window = TRACKER.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|s| s.as_ref().map(|s| s.window))
    });
    if let Some(window) = window {
        let _ = unsafe { DestroyWindow(window) };
    }
}

pub(super) fn hide() {
    TRACKER.with(|state| {
        if let Ok(state) = state.try_borrow() {
            if let Some(tracker) = state.as_ref() {
                set_visible(tracker.window, false);
            }
        }
    });
}

pub(super) fn resize(bounds: RECT) {
    TRACKER.with(|state| {
        if let Ok(mut state) = state.try_borrow_mut() {
            if let Some(tracker) = state.as_mut() {
                let dimensions = (bounds.left, bounds.top, bounds.right, bounds.bottom);
                let dpi = unsafe { GetDpiForWindow(tracker.window) }.max(96) as i32;
                if tracker.bounds != Some(dimensions) || tracker.dpi != dpi {
                    tracker.bounds = Some(dimensions);
                    place(
                        tracker.window,
                        bounds.left,
                        bounds.top,
                        bounds.right - bounds.left,
                        bounds.bottom - bounds.top,
                    );
                    tracker.layout();
                }
            }
        }
    });
}

pub(super) fn show(parent: HWND, bounds: RECT) -> windows::core::Result<HWND> {
    if let Some(window) = TRACKER.with(|s| s.borrow().as_ref().map(|s| s.window)) {
        let was_visible = control_visible(window);
        resize(bounds);
        set_visible(window, true);
        if !was_visible {
            TRACKER.with(|state| {
                if let Ok(mut state) = state.try_borrow_mut() {
                    if let Some(tracker) = state.as_mut() {
                        tracker.refresh_agenda();
                        if tracker.page == Page::Materials {
                            tracker.load_materials();
                        }
                    }
                }
            });
        }
        return Ok(window);
    }
    unsafe {
        let instance = HINSTANCE(GetWindowLongPtrW(parent, GWLP_HINSTANCE) as *mut _);
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("项目跟踪"),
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
        let mut tracker = match Tracker::new(window, instance) {
            Ok(tracker) => tracker,
            Err(error) => {
                let _ = DestroyWindow(window);
                return Err(error);
            }
        };
        if SetTimer(Some(window), TIMER, 300, None) == 0 {
            let error = windows::core::Error::from_thread();
            let _ = DestroyWindow(window);
            return Err(error);
        }
        tracker.refresh_agenda();
        tracker.load_projects();
        TRACKER.with(|state| *state.borrow_mut() = Some(tracker));
        let _ = ShowWindow(window, SW_SHOWNA);
        Ok(window)
    }
}

struct Controls {
    project: HWND,
    new: HWND,
    edit: HWND,
    toggle: HWND,
    refresh: HWND,
    summary: HWND,
    changes: HWND,
    current: HWND,
    rows: HWND,
    detail: HWND,
    origin: HWND,
    work: HWND,
    name_label: HWND,
    name: HWND,
    account_label: HWND,
    account: HWND,
    search_label: HWND,
    search: HWND,
    chats: HWND,
    selection: HWND,
    save: HWND,
    cancel: HWND,
    status: HWND,
    manage: HWND,
    detail_open: HWND,
    back: HWND,
    page_title: HWND,
    materials: HWND,
    material: HWND,
    open_material: HWND,
    create_task: HWND,
    task_title: HWND,
    task_date: HWND,
    task_title_label: HWND,
    task_date_label: HWND,
    confirm_task: HWND,
}

impl Controls {
    fn new(window: HWND, instance: HINSTANCE) -> windows::core::Result<Self> {
        let child = |class, caption: &str, id, style| {
            let text = wide(caption);
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR(text.as_ptr()),
                    WS_CHILD | WS_VISIBLE | style,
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
        let label = |caption| child(w!("STATIC"), caption, 0, WINDOW_STYLE(0));
        let button = |caption, id| {
            child(
                w!("BUTTON"),
                caption,
                id,
                WS_TABSTOP | WINDOW_STYLE((BS_OWNERDRAW | BS_NOTIFY) as u32),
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
        let edit = |id| {
            child(
                w!("EDIT"),
                "",
                id,
                WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
        };
        Ok(Self {
            project: combo(PROJECT)?,
            manage: button("管理", MANAGE)?,
            current: button("当前安排", CURRENT)?,
            changes: button("本轮变更", CHANGES)?,
            materials: button("材料", MATERIALS)?,
            material: combo(MATERIAL)?,
            open_material: button("打开目录", OPEN_MATERIAL)?,
            create_task: button("建为待办", CREATE_TASK)?,
            task_title: edit(TASK_TITLE)?,
            task_date: edit(TASK_DATE)?,
            task_title_label: label("待办标题（必填）")?,
            task_date_label: label("本人动手日（可选）")?,
            confirm_task: button("确认创建", CONFIRM_TASK)?,
            rows: child(
                w!("LISTBOX"),
                "",
                ROWS,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE(
                        (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS)
                            as u32,
                    ),
            )?,
            detail_open: button("查看详情", DETAIL_OPEN)?,
            back: button("‹ 返回", BACK)?,
            detail: child(
                w!("EDIT"),
                "",
                DETAIL,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            )?,
            origin: button("查看原文", ORIGIN)?,
            work: button("工作底稿", WORK)?,
            edit: button("编辑来源", EDIT)?,
            toggle: button("暂停跟踪", TOGGLE)?,
            new: button("新建项目", NEW)?,
            name_label: label("项目名称 · 保存后固定")?,
            name: edit(NAME)?,
            account_label: label("来源账号 · 同一项目使用同一账号")?,
            account: combo(ACCOUNT)?,
            search_label: label("搜索群或好友 · 点击多选，保留已选")?,
            search: edit(SEARCH)?,
            chats: child(
                w!("LISTBOX"),
                "",
                CHATS,
                WS_TABSTOP
                    | WS_VSCROLL
                    | WS_BORDER
                    | WINDOW_STYLE(
                        (LBS_MULTIPLESEL
                            | LBS_NOTIFY
                            | LBS_NOINTEGRALHEIGHT
                            | LBS_OWNERDRAWFIXED
                            | LBS_HASSTRINGS) as u32,
                    ),
            )?,
            selection: child(
                w!("EDIT"),
                "尚未选择会话",
                0,
                WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
            )?,
            refresh: button("刷新", REFRESH)?,
            save: button("保存项目", SAVE)?,
            cancel: button("取消编辑", CANCEL)?,
            status: child(
                w!("EDIT"),
                "",
                STATUS,
                WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY) as u32),
            )?,
            summary: child(w!("STATIC"), "尚无项目取样", SUMMARY, WINDOW_STYLE(0))?,
            page_title: child(w!("STATIC"), "", PAGE_TITLE, WINDOW_STYLE(0))?,
        })
    }
    fn editing_controls(&self) -> [HWND; 10] {
        [
            self.name_label,
            self.name,
            self.account_label,
            self.account,
            self.search_label,
            self.search,
            self.chats,
            self.selection,
            self.save,
            self.cancel,
        ]
    }
    fn browsing_controls(&self) -> [HWND; 6] {
        [
            self.changes,
            self.current,
            self.rows,
            self.detail,
            self.origin,
            self.work,
        ]
    }
    fn all(&self) -> impl Iterator<Item = HWND> {
        [
            self.project,
            self.new,
            self.edit,
            self.toggle,
            self.refresh,
            self.summary,
            self.status,
            self.manage,
            self.detail_open,
            self.back,
            self.page_title,
            self.materials,
            self.material,
            self.open_material,
            self.create_task,
            self.task_title,
            self.task_date,
            self.task_title_label,
            self.task_date_label,
            self.confirm_task,
        ]
        .into_iter()
        .chain(self.browsing_controls())
        .chain(self.editing_controls())
    }
}

struct Editor {
    existing: bool,
    account: String,
    selected: BTreeSet<String>,
    visible_ids: Vec<String>,
}

enum Job {
    Projects {
        projects: Vec<Project>,
        select: Option<String>,
        saved: bool,
    },
    Chats(Vec<Conversation>),
    Materials {
        project: String,
        account: String,
        previous: Option<String>,
        rows: Vec<export_material::Material>,
    },
    Opened,
    Created(String),
    Work,
}

#[derive(Clone, Copy)]
enum Row {
    Task(usize),
    Change(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    List,
    Detail,
    Origin,
    Manage,
    Materials,
    Draft,
}

struct Tracker {
    window: HWND,
    ui: Controls,
    font: HFONT,
    meta_font: HFONT,
    dpi: i32,
    projects: Vec<Project>,
    data: std::path::PathBuf,
    materials: Vec<export_material::Material>,
    names: Vec<String>,
    selected_name: Option<String>,
    agenda: Agenda,
    stamp: Option<(SystemTime, u64)>,
    actions: Actions,
    actions_stamp: Option<(SystemTime, u64)>,
    row_ids: Vec<Option<(String, String)>>,
    last_refresh: std::time::Instant,
    chats: Option<Vec<Conversation>>,
    accounts: Vec<String>,
    editor: Option<Editor>,
    changes: bool,
    rows: Vec<Row>,
    page: Page,
    summary_text: String,
    status_error: bool,
    scroll_y: i32,
    bounds: Option<(i32, i32, i32, i32)>,
    job: Option<Receiver<Result<Job, String>>>,
    origin_request: Option<super::origin::DocumentRequest>,
    origin_read: Option<Receiver<super::navigation::Outcome>>,
    retired_reads: Vec<Receiver<super::navigation::Outcome>>,
}

impl Tracker {
    fn new(window: HWND, instance: HINSTANCE) -> windows::core::Result<Self> {
        let ui = Controls::new(window, instance)?;
        let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
        let font = create_font(13 * dpi / 96, 400);
        let meta_font = create_font(11 * dpi / 96, 400);
        for control in ui.all() {
            send(control, WM_SETFONT, font.0 as usize, 0);
        }
        send(ui.name, EM_SETLIMITTEXT, 80, 0);
        send(ui.task_title, EM_SETLIMITTEXT, 160, 0);
        send(ui.task_date, EM_SETLIMITTEXT, 10, 0);
        let cue = wide("YYYY-MM-DD");
        send(ui.task_date, EM_SETCUEBANNER, 1, cue.as_ptr() as isize);
        send(ui.detail, EM_SETLIMITTEXT, 0x7ffffffe, 0);
        let mut tracker = Self {
            window,
            ui,
            font,
            meta_font,
            dpi,
            projects: vec![],
            data: project().join("data"),
            materials: vec![],
            names: vec![],
            selected_name: None,
            agenda: Agenda::default(),
            stamp: None,
            actions: Actions::new(),
            actions_stamp: None,
            row_ids: vec![],
            last_refresh: std::time::Instant::now(),
            chats: None,
            accounts: vec![],
            editor: None,
            changes: false,
            rows: vec![],
            page: Page::List,
            summary_text: String::new(),
            status_error: false,
            scroll_y: 0,
            bounds: None,
            job: None,
            origin_request: None,
            origin_read: None,
            retired_reads: vec![],
        };
        tracker.layout();
        tracker.rebuild_projects(None);
        Ok(tracker)
    }
    fn px(&self, n: i32) -> i32 {
        n * self.dpi / 96
    }
    fn layout(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96) as i32;
        self.layout_at_dpi(dpi);
    }
    fn layout_at_dpi(&mut self, dpi: i32) {
        if dpi != self.dpi {
            self.dpi = dpi;
            let old = self.font;
            let old_meta = self.meta_font;
            self.font = create_font(self.px(13), 400);
            self.meta_font = create_font(self.px(11), 400);
            for control in self.ui.all() {
                send(control, WM_SETFONT, self.font.0 as usize, 1);
            }
            drop_font(old);
            drop_font(old_meta);
        }
        let mut r = RECT::default();
        if unsafe { GetClientRect(self.window, &mut r) }.is_err() {
            return;
        }
        let minimum = self.px(if self.editor.is_some() {
            550
        } else {
            match self.page {
                Page::List => 310,
                Page::Manage => 320,
                Page::Draft => 360,
                Page::Materials => 290,
                _ => 240,
            }
        });
        let height = r.bottom.max(minimum);
        self.scroll_y = self.scroll_y.clamp(0, height - r.bottom);
        let scroll = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: height - 1,
            nPage: r.bottom.max(1) as u32,
            nPos: self.scroll_y,
            ..Default::default()
        };
        unsafe {
            SetScrollInfo(self.window, SB_VERT, &scroll, true);
        }
        // A short pane scrolls the page rather than overlapping the editor's controls.
        let _ = unsafe { GetClientRect(self.window, &mut r) };
        let pad = self.px(10);
        let gap = self.px(6);
        let width = (r.right - 2 * pad).max(self.px(60));
        let half = (width - gap) / 2;
        let button = self.px(30);
        let has_status = unsafe { GetWindowTextLengthW(self.ui.status) } != 0;
        let bottom = height - self.px(if has_status { 50 } else { 10 });
        let offset = self.scroll_y;
        let at = |control, x, y, w, h| place(control, x, y - offset, w, h);
        let editing = self.editor.is_some();
        let mut visible = Vec::new();
        if has_status {
            visible.push(self.ui.status);
        }
        if editing {
            visible.extend([self.ui.page_title, self.ui.refresh]);
            visible.extend(self.ui.editing_controls());
        } else if self.page == Page::List {
            visible.extend([
                self.ui.project,
                self.ui.manage,
                self.ui.current,
                self.ui.changes,
                self.ui.summary,
                self.ui.rows,
                self.ui.detail_open,
                self.ui.materials,
                self.ui.refresh,
            ]);
        } else {
            visible.extend([self.ui.back, self.ui.page_title, self.ui.detail]);
            match self.page {
                Page::Manage => {
                    visible.extend([self.ui.edit, self.ui.toggle, self.ui.new, self.ui.refresh])
                }
                Page::Detail => visible.extend([self.ui.origin, self.ui.work]),
                Page::Materials => visible.extend([
                    self.ui.material,
                    self.ui.open_material,
                    self.ui.create_task,
                    self.ui.refresh,
                ]),
                Page::Draft => visible.extend([
                    self.ui.task_title_label,
                    self.ui.task_title,
                    self.ui.task_date_label,
                    self.ui.task_date,
                    self.ui.confirm_task,
                ]),
                _ => {}
            }
        }
        for control in self.ui.all() {
            set_visible(control, visible.contains(&control));
        }
        at(
            self.ui.status,
            pad,
            height - self.px(44),
            width,
            self.px(38),
        );
        if editing {
            set_text(
                self.ui.page_title,
                if self.editor.as_ref().is_some_and(|e| e.existing) {
                    "编辑来源"
                } else {
                    "新建项目"
                },
            );
            at(self.ui.page_title, pad, self.px(6), width, self.px(24));
            at(self.ui.name_label, pad, self.px(36), width, self.px(34));
            at(self.ui.name, pad, self.px(72), width, self.px(28));
            at(self.ui.account_label, pad, self.px(108), width, self.px(34));
            at(self.ui.account, pad, self.px(144), width, self.px(240));
            at(self.ui.search_label, pad, self.px(180), width, self.px(36));
            at(self.ui.search, pad, self.px(218), width, self.px(28));
            at(
                self.ui.chats,
                pad,
                self.px(256),
                width,
                bottom - self.px(372),
            );
            at(
                self.ui.selection,
                pad,
                bottom - self.px(110),
                width,
                self.px(38),
            );
            at(self.ui.refresh, pad, bottom - self.px(68), width, button);
            at(self.ui.save, pad, bottom - button, half, button);
            at(
                self.ui.cancel,
                pad + half + gap,
                bottom - button,
                half,
                button,
            );
        } else if self.page == Page::List {
            set_text(
                self.ui.page_title,
                if self.changes {
                    "本轮变更"
                } else {
                    "当前安排"
                },
            );
            let manage_width = self.px(46);
            at(
                self.ui.project,
                pad,
                self.px(6),
                width - manage_width - gap,
                self.px(260),
            );
            at(
                self.ui.manage,
                pad + width - manage_width,
                self.px(6),
                manage_width,
                button,
            );
            at(self.ui.current, pad, self.px(46), half, button);
            at(self.ui.changes, pad + half + gap, self.px(46), half, button);
            at(self.ui.summary, pad, self.px(84), width, self.px(40));
            at(
                self.ui.rows,
                pad,
                self.px(132),
                width,
                bottom - self.px(170),
            );
            let side = ((width - 2 * gap) / 3).min(self.px(66));
            let main = width - 2 * (side + gap);
            set_text(
                self.ui.detail_open,
                if main < self.px(68) {
                    "详情"
                } else {
                    "查看详情"
                },
            );
            at(self.ui.detail_open, pad, bottom - button, main, button);
            at(
                self.ui.materials,
                pad + main + gap,
                bottom - button,
                side,
                button,
            );
            at(
                self.ui.refresh,
                pad + width - side,
                bottom - button,
                side,
                button,
            );
        } else {
            set_text(
                self.ui.back,
                if self.page == Page::Draft {
                    "取消"
                } else {
                    "‹ 返回"
                },
            );
            at(self.ui.back, pad, self.px(6), self.px(54), button);
            at(
                self.ui.page_title,
                pad + self.px(60),
                self.px(10),
                width - self.px(60),
                self.px(24),
            );
            let manage = self.page == Page::Manage;
            set_text(
                self.ui.page_title,
                match self.page {
                    Page::Manage => "项目管理",
                    Page::Origin => "来源原文",
                    Page::Materials => "一次性材料",
                    Page::Draft => "建为待办",
                    _ => "安排详情",
                },
            );
            let actions = if self.page == Page::Draft {
                self.px(158)
            } else if manage {
                self.px(70)
            } else if self.page == Page::Origin {
                0
            } else {
                self.px(38)
            };
            let top = if self.page == Page::Materials {
                self.px(82)
            } else {
                self.px(46)
            };
            at(self.ui.detail, pad, top, width, bottom - top - actions);
            if self.page == Page::Materials {
                at(
                    self.ui.material,
                    pad,
                    self.px(46),
                    width - self.px(52),
                    self.px(240),
                );
                at(
                    self.ui.refresh,
                    pad + width - self.px(46),
                    self.px(46),
                    self.px(46),
                    button,
                );
                at(self.ui.open_material, pad, bottom - button, half, button);
                at(
                    self.ui.create_task,
                    pad + half + gap,
                    bottom - button,
                    half,
                    button,
                );
            } else if self.page == Page::Draft {
                at(
                    self.ui.task_title_label,
                    pad,
                    bottom - self.px(152),
                    width,
                    self.px(20),
                );
                at(
                    self.ui.task_title,
                    pad,
                    bottom - self.px(130),
                    width,
                    self.px(28),
                );
                at(
                    self.ui.task_date_label,
                    pad,
                    bottom - self.px(94),
                    width,
                    self.px(20),
                );
                at(
                    self.ui.task_date,
                    pad,
                    bottom - self.px(72),
                    width,
                    self.px(28),
                );
                at(self.ui.confirm_task, pad, bottom - button, width, button);
            } else if manage {
                at(self.ui.edit, pad, bottom - self.px(68), half, button);
                at(
                    self.ui.toggle,
                    pad + half + gap,
                    bottom - self.px(68),
                    half,
                    button,
                );
                at(self.ui.new, pad, bottom - button, half, button);
                at(
                    self.ui.refresh,
                    pad + half + gap,
                    bottom - button,
                    half,
                    button,
                );
            } else if self.page == Page::Detail {
                at(self.ui.origin, pad, bottom - button, half, button);
                at(
                    self.ui.work,
                    pad + half + gap,
                    bottom - button,
                    half,
                    button,
                );
            }
        }
        send(self.ui.rows, LB_SETITEMHEIGHT, 0, self.px(58) as isize);
        send(self.ui.chats, LB_SETITEMHEIGHT, 0, self.px(58) as isize);
        self.update_list_scroll(self.ui.rows);
        self.update_list_scroll(self.ui.chats);
        self.update_edit_scroll(self.ui.status);
        self.update_edit_scroll(self.ui.detail);
        self.update_edit_scroll(self.ui.selection);
        set_text(self.ui.refresh, if editing { "刷新名单" } else { "刷新" });
        self.availability();
        unsafe {
            let _ = RedrawWindow(
                Some(self.window),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }
    fn retire_origin(&mut self) {
        // Dropping the receiver would hide a still-running archive read from
        // the stop command. Drain it without applying it to the next item.
        if let Some(rx) = self.origin_read.take() {
            self.retired_reads.push(rx);
        }
    }
    fn navigate(&mut self, page: Page) {
        if !matches!(page, Page::Materials | Page::Draft) {
            self.materials.clear();
            send(self.ui.material, CB_RESETCONTENT, 0, 0);
        }
        if page != Page::Origin {
            self.origin_request = None;
            self.retire_origin();
        }
        self.page = page;
        self.scroll_y = 0;
        if page == Page::List && !self.status_error && self.job.is_none() {
            set_text(self.ui.status, "");
        }
        self.selection_detail();
        self.layout();
    }
    fn set_status(&mut self, message: &str, error: bool) {
        let was_empty = unsafe { GetWindowTextLengthW(self.ui.status) } == 0;
        self.status_error = error;
        set_text(self.ui.status, message);
        if was_empty != message.is_empty() {
            self.layout();
        } else {
            self.update_edit_scroll(self.ui.status);
        }
    }
    fn update_edit_scroll(&self, control: HWND) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(control, &mut rect) }.is_err() {
            return;
        }
        let mut metrics = TEXTMETRICW::default();
        let dc = unsafe { GetDC(Some(control)) };
        let old = unsafe { SelectObject(dc, self.font.into()) };
        let measured = unsafe { GetTextMetricsW(dc, &mut metrics) }.as_bool();
        unsafe {
            SelectObject(dc, old);
            ReleaseDC(Some(control), dc);
        }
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
    fn update_list_scroll(&self, control: HWND) {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(control, &mut rect) }.is_err() {
            return;
        }
        let count = send(control, LB_GETCOUNT, 0, 0).0.max(0);
        let row_height = send(control, LB_GETITEMHEIGHT, 0, 0).0.max(0);
        let overflow = count * row_height > (rect.bottom - rect.top) as isize;
        let _ = unsafe { ShowScrollBar(control, SB_VERT, overflow) };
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
            self.layout();
        }
    }
    fn scroll(&mut self, code: u32, wheel: i32) {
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
        self.layout();
    }
    fn selected_project(&self) -> Option<&Project> {
        self.selected_name
            .as_deref()
            .and_then(|name| self.projects.iter().find(|p| p.name == name))
    }
    fn rebuild_projects(&mut self, select: Option<&str>) {
        let previous = select
            .map(str::to_owned)
            .or_else(|| self.selected_name.clone());
        let mut names: Vec<_> = self.projects.iter().map(|p| p.name.clone()).collect();
        for name in self
            .agenda
            .project_tasks
            .iter()
            .map(|t| &t.project)
            .chain(self.agenda.project_snapshots.iter().map(|s| &s.project))
        {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        send(self.ui.project, CB_RESETCONTENT, 0, 0);
        for name in &names {
            let p = self.projects.iter().find(|p| &p.name == name);
            let label = format!(
                "{}{}",
                if name.is_empty() {
                    "未命名项目"
                } else {
                    name
                },
                match p {
                    Some(p) if p.enabled => "",
                    Some(_) => " · 已暂停",
                    None => " · 历史",
                }
            );
            let units = wide(&label);
            send(self.ui.project, CB_ADDSTRING, 0, units.as_ptr() as isize);
        }
        let selected = previous
            .as_ref()
            .and_then(|name| names.iter().position(|n| n == name))
            .or_else(|| (!names.is_empty()).then_some(0));
        self.selected_name = selected.map(|i| names[i].clone());
        self.names = names;
        send(
            self.ui.project,
            CB_SETCURSEL,
            selected.unwrap_or(usize::MAX),
            0,
        );
        self.refresh_rows();
        self.availability();
    }
    fn snapshot(&self) -> Option<&projects::Snapshot> {
        self.selected_name.as_deref().and_then(|name| {
            self.agenda
                .project_snapshots
                .iter()
                .find(|s| s.project == name)
        })
    }
    fn list_title<'a>(&self, title: &'a str) -> &'a str {
        self.selected_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .and_then(|name| title.strip_prefix(&format!("{name} · ")))
            .filter(|title| !title.is_empty())
            .unwrap_or(title)
    }
    fn refresh_rows(&mut self) {
        // Old indices cannot be dereferenced in a newly read agenda. Keep
        // identity alongside the displayed rows, including unlinked changes.
        let old_row = send(self.ui.rows, LB_GETCURSEL, 0, 0).0;
        let old_top = send(self.ui.rows, LB_GETTOPINDEX, 0, 0).0;
        let previous = self.row_ids.get(old_row as usize).cloned().flatten();
        self.rows = if self.changes {
            self.snapshot()
                .map(|s| (0..s.changes.len()).map(Row::Change).collect())
                .unwrap_or_default()
        } else {
            self.agenda
                .project_tasks
                .iter()
                .enumerate()
                .filter(|(_, task)| self.selected_name.as_deref() == Some(task.project.as_str()))
                .map(|(i, _)| Row::Task(i))
                .collect()
        };
        self.row_ids = self
            .rows
            .iter()
            .map(|row| {
                let name = self.selected_name.as_ref()?;
                let id = match *row {
                    Row::Task(i) => self.agenda.project_tasks.get(i)?.task.id.as_ref()?,
                    Row::Change(i) => &self.snapshot()?.changes.get(i)?.task_id,
                };
                (!id.is_empty()).then(|| (name.clone(), id.clone()))
            })
            .collect();
        let redraw_rows = control_visible(self.ui.rows);
        if redraw_rows {
            send(self.ui.rows, WM_SETREDRAW, 0, 0);
        }
        send(self.ui.rows, LB_RESETCONTENT, 0, 0);
        for row in &self.rows {
            let label = match row {
                Row::Task(i) => {
                    let t = &self.agenda.project_tasks[*i];
                    format!(
                        "{}\n{}{}",
                        self.list_title(t.task.title()),
                        if t.tracking_missing {
                            "沿用上次·"
                        } else {
                            ""
                        },
                        self.task_caption(t)
                    )
                }
                Row::Change(i) => self
                    .snapshot()
                    .map(|s| {
                        format!(
                            "{}\n{}{}{}",
                            self.list_title(&s.changes[*i].title),
                            if s.current_changes() { "" } else { "历史·" },
                            s.changes[*i].label(),
                            self.task_for_row(*row)
                                .map(|t| format!(" · {}", self.task_caption(t)))
                                .unwrap_or_default()
                        )
                    })
                    .unwrap_or_default(),
            };
            let units = wide(&label);
            send(self.ui.rows, LB_ADDSTRING, 0, units.as_ptr() as isize);
        }
        if self.rows.is_empty() {
            let units = wide(if self.selected_name.is_none() {
                "新建一个项目开始跟踪"
            } else if self.changes {
                self.snapshot()
                    .map(|s| s.changes_caption())
                    .unwrap_or("此项目没有变更记录，可查看当前安排")
            } else {
                "当前没有可显示的安排"
            });
            send(self.ui.rows, LB_ADDSTRING, 0, units.as_ptr() as isize);
        }
        let retained = previous.as_ref().and_then(|key| {
            let mut candidates = self
                .row_ids
                .iter()
                .enumerate()
                .filter_map(|(i, candidate)| (candidate.as_ref() == Some(key)).then_some(i));
            let row = candidates.next()?;
            candidates.next().is_none().then_some(row)
        });
        let lost_detail = matches!(self.page, Page::Detail | Page::Origin) && retained.is_none();
        let selected = retained.or_else(|| (!lost_detail && !self.rows.is_empty()).then_some(0));
        send(
            self.ui.rows,
            LB_SETCURSEL,
            selected.unwrap_or(usize::MAX),
            0,
        );
        if let Some(row) = retained {
            super::restore_list_position(self.ui.rows, old_row, old_top, row);
        }
        if redraw_rows {
            send(self.ui.rows, WM_SETREDRAW, 1, 0);
        }
        self.update_list_scroll(self.ui.rows);
        let summary = self.snapshot().map(|s| s.caption()).unwrap_or_else(|| {
            self.agenda
                .project_snapshot
                .as_ref()
                .and_then(|s| s.updated.as_deref())
                .filter(|_| {
                    !self.rows.is_empty()
                        || self.selected_name.as_deref().is_some_and(|name| {
                            self.agenda.project_tasks.iter().any(|t| t.project == name)
                        })
                })
                .map(|time| format!("历史取样 {time} · 本轮变更未记录"))
                .unwrap_or_else(|| {
                    "尚无项目取样；保存后由早晚同步更新，不代表当前没有任务。".into()
                })
        });
        let suffix = match self.selected_project() {
            Some(p) if p.enabled => " · 跟踪已启用",
            Some(_) => " · 已暂停，保留上次取样",
            None => " · 历史结果（未启用跟踪）",
        };
        self.summary_text = format!("{summary}{suffix}");
        let mut compact = self.snapshot().map(|s| s.glance()).unwrap_or_else(|| {
            if self.selected_name.is_some() {
                "暂无取样 · 不代表没有待办\r\n状态与来源见管理".into()
            } else {
                "选择或新建项目\r\n在管理中添加群与好友".into()
            }
        });
        if self.selected_project().is_some_and(|p| !p.enabled) {
            let counts = compact
                .split_once("\r\n")
                .map(|(_, second)| second)
                .unwrap_or("");
            compact = format!("已暂停 · 保留已有安排\r\n{counts}");
        } else if self.selected_project().is_none() && self.selected_name.is_some() {
            let state = compact.lines().next().unwrap_or("已有取样");
            compact = format!("{state}\r\n历史结果 · 未配置跟踪");
        }
        set_text(self.ui.summary, &compact);
        if lost_detail {
            self.navigate(Page::List);
            self.set_status("原事项已变化或无法唯一确认，请重新选择。", true);
        } else {
            self.selection_detail();
        }
    }
    fn task_caption(&self, task: &super::tasks::ProjectTask) -> String {
        let status = task.status(&self.actions);
        let mut label = status.label().to_owned();
        if status.open() {
            if let Some(date) = task
                .state(&self.actions)
                .and_then(|s| s.planned_date.as_deref())
                .or_else(|| task.personal["planned_date"].as_str())
                .filter(|s| !s.is_empty())
            {
                label.push_str(&format!(" · 安排 {date}"));
            }
        }
        label.push_str(&due_label(task));
        label
    }
    fn selected_row(&self) -> Option<Row> {
        self.rows
            .get(send(self.ui.rows, LB_GETCURSEL, 0, 0).0 as usize)
            .copied()
    }
    fn task_for_row(&self, row: Row) -> Option<&super::tasks::ProjectTask> {
        match row {
            Row::Task(i) => self.agenda.project_tasks.get(i),
            Row::Change(i) => {
                let id = &self.snapshot()?.changes.get(i)?.task_id;
                self.agenda.project_tasks.iter().find(|t| {
                    t.task.id.as_deref() == Some(id)
                        && Some(t.project.as_str()) == self.selected_name.as_deref()
                })
            }
        }
    }
    fn selected_task(&self) -> Option<&super::tasks::ProjectTask> {
        self.selected_row().and_then(|r| self.task_for_row(r))
    }
    fn selected_material(&self) -> Option<&export_material::Material> {
        let row = send(self.ui.material, CB_GETCURSEL, 0, 0).0 as usize;
        self.materials.get(row)
    }

    fn load_materials(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(p) = self.selected_project() else {
            self.navigate(Page::List);
            return;
        };
        let (project, account, data) = (p.name.clone(), p.account.clone(), self.data.clone());
        let previous = self.selected_material().map(|m| m.id.clone());
        set_text(self.ui.detail, "");
        self.materials.clear();
        send(self.ui.material, CB_RESETCONTENT, 0, 0);
        self.start_job(
            move || {
                let rows = export_material::list(&project, &account, &data)?;
                Ok(Job::Materials {
                    project,
                    account,
                    previous,
                    rows,
                })
            },
            "正在读取一次性材料…",
        );
    }

    fn show_materials(
        &mut self,
        mut rows: Vec<export_material::Material>,
        previous: Option<String>,
    ) {
        rows.reverse();
        for (index, row) in rows.iter().enumerate() {
            let units = wide(&format!("{} · {}", index + 1, row.title));
            if send(self.ui.material, CB_ADDSTRING, 0, units.as_ptr() as isize).0 != index as isize
            {
                send(self.ui.material, CB_RESETCONTENT, 0, 0);
                self.set_status("无法列出材料，请刷新重试。", true);
                return;
            }
        }
        self.materials = rows;
        let position = previous.as_ref().map_or(Some(0), |id| {
            self.materials.iter().position(|m| &m.id == id)
        });
        send(
            self.ui.material,
            CB_SETCURSEL,
            position.unwrap_or(usize::MAX),
            0,
        );
        self.set_status("", false);
        self.material_detail();
    }

    fn material_detail(&mut self) {
        let project = self.selected_name.as_deref().unwrap_or_default();
        let body = match self.selected_material() {
            Some(row) => row.detail(project),
            None if !self.materials.is_empty() => "原材料已不在本项目，请重新选择。".into(),
            None => format!(
                "{project}\r\n\r\n暂无一次性材料。在「导出」中勾选消息，点「仅导出勾选」，再点「仅加本次材料」。此操作不改变项目跟踪来源。"
            ),
        };
        set_text(self.ui.detail, &body);
        send(self.ui.detail, EM_SETSEL, 0, 0);
        self.update_edit_scroll(self.ui.detail);
        self.availability();
    }

    fn selection_detail(&mut self) {
        if matches!(self.page, Page::Materials | Page::Draft) {
            self.availability();
            return;
        }
        if self.page == Page::Manage {
            let project = self.selected_name.as_deref().unwrap_or("尚未选择项目");
            let mut detail = format!(
                "{project}\r\n\r\n{}\r\n\r\n跟踪来源\r\n{}",
                self.summary_text,
                self.sources_text()
            );
            detail.push_str("\r\n\r\n保存来源后，早晚同步更新项目取样。刷新仅重新读取本机已保存结果。暂停会保留已有安排。\r\n\r\n事项的原文、要求与材料线索在安排详情中查看。");
            set_text(self.ui.detail, &detail);
            self.update_edit_scroll(self.ui.detail);
            self.availability();
            return;
        }
        if self.page == Page::Origin {
            let request = self.selected_task().map(|task| task.task.origin_request());
            if self.origin_request != request || request.is_none() {
                self.origin_request = request.clone();
                self.retire_origin();
                match request {
                    Some(request) => match super::navigation::start(request, None, None) {
                        Ok(rx) => {
                            self.origin_read = Some(rx);
                            set_text(self.ui.detail, "正在读取来源…");
                        }
                        Err(error) => set_text(self.ui.detail, &error),
                    }
                    None => set_text(self.ui.detail, "此变更没有可关联的事项原文。"),
                }
            }
            self.update_edit_scroll(self.ui.detail);
            send(self.ui.detail, EM_SETSEL, 0, 0);
            self.availability();
            return;
        }
        let mut detail = self
            .selected_task()
            .map(|task| task.detail(&self.actions, &super::today()))
            .unwrap_or_default();
        if let Some(Row::Change(i)) = self.selected_row() {
            if let Some(change) = self.snapshot().and_then(|s| s.changes.get(i)) {
                detail = format!(
                    "{}{} · {}\r\n{}\r\n\r\n{}",
                    if self.snapshot().is_some_and(|s| s.current_changes()) {
                        ""
                    } else {
                        "历史变更 · "
                    },
                    change.label(),
                    change.title,
                    change.detail,
                    detail
                );
            }
        }
        if detail.is_empty() {
            detail = if self.changes {
                format!(
                    "{}。\r\n可切换‘当前安排’查看已有事项；没有变更记录不代表没有待办。",
                    self.snapshot()
                        .map(|s| s.changes_caption())
                        .unwrap_or("此项目没有变更记录")
                )
            } else {
                "当前取样没有安排。读取范围与最近取样以状态为准。".into()
            };
        }
        if self.selected_project().is_some() {
            detail.push_str(&format!("\r\n\r\n跟踪来源：\r\n{}", self.sources_text()));
        }
        set_text(self.ui.detail, &detail);
        self.update_edit_scroll(self.ui.detail);
        send(self.ui.detail, EM_SETSEL, 0, 0);
        self.availability();
    }
    fn sources_text(&self) -> String {
        let Some(project) = self.selected_project() else {
            return "未配置跟踪来源；历史安排保留可查。可新建项目继续跟踪。".into();
        };
        let sources = project
            .targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                let name = if target.configured_name.trim().is_empty() {
                    self.chats
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .find(|chat| chat.account_id == project.account && chat.id == target.chat)
                        .map(|chat| chat.display_name.as_str())
                        .unwrap_or("未命名会话")
                } else {
                    &target.configured_name
                };
                let kind = match target.kind.as_str() {
                    "group" => "群聊",
                    "friend" | "private" => "好友",
                    _ => "会话",
                };
                format!(
                    "{}. {} · {}\r\n   会话标识：{}",
                    index + 1,
                    name,
                    kind,
                    target.chat
                )
            })
            .collect::<Vec<_>>()
            .join("\r\n\r\n");
        format!("账号：{}\r\n\r\n{sources}", project.account)
    }
    fn availability(&self) {
        let busy = self.job.is_some();
        let editing = self.editor.is_some();
        let configured = self.selected_project().is_some();
        set_enabled(self.ui.project, !busy && !editing);
        set_enabled(self.ui.new, !busy && !editing);
        set_enabled(self.ui.edit, !busy && !editing && configured);
        set_enabled(self.ui.toggle, !busy && !editing && configured);
        set_enabled(self.ui.refresh, !busy);
        set_enabled(self.ui.manage, !busy && !editing);
        set_enabled(self.ui.materials, !busy && !editing && configured);
        set_enabled(self.ui.material, !busy && !self.materials.is_empty());
        let reusable = !busy && self.selected_material().is_some_and(|m| m.can_open());
        set_enabled(self.ui.open_material, reusable);
        set_enabled(self.ui.create_task, reusable);
        set_enabled(self.ui.task_title, !busy);
        set_enabled(self.ui.task_date, !busy);
        set_enabled(
            self.ui.confirm_task,
            reusable && !text(self.ui.task_title).trim().is_empty(),
        );
        set_enabled(
            self.ui.detail_open,
            !editing && self.selected_row().is_some(),
        );
        set_enabled(
            self.ui.back,
            !editing && !(self.page == Page::Draft && busy),
        );
        set_enabled(self.ui.save, !busy && self.chats.is_some());
        set_enabled(self.ui.cancel, !busy);
        set_enabled(self.ui.search, !busy && self.chats.is_some());
        set_enabled(self.ui.chats, !busy && self.chats.is_some());
        set_enabled(
            self.ui.name,
            !busy && self.editor.as_ref().is_some_and(|e| !e.existing),
        );
        set_enabled(
            self.ui.account,
            !busy && self.editor.as_ref().is_some_and(|e| !e.existing),
        );
        set_text(
            self.ui.toggle,
            if self.selected_project().is_some_and(|p| p.enabled) {
                "暂停跟踪"
            } else {
                "继续跟踪"
            },
        );
        set_enabled(self.ui.origin, self.selected_task().is_some());
        set_enabled(
            self.ui.work,
            !busy
                && self
                    .selected_task()
                    .is_some_and(|t| t.task.id.as_deref().is_some_and(|id| !id.is_empty())),
        );
    }
    fn start_job(
        &mut self,
        work: impl FnOnce() -> Result<Job, String> + Send + 'static,
        status: &str,
    ) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new()
            .name("wechat-project-tracking".into())
            .spawn(move || {
                let _ = tx.send(work());
            }) {
            Ok(_) => {
                self.job = Some(rx);
                self.set_status(status, false);
            }
            Err(_) => self.set_status("无法启动操作，请重试", true),
        }
        self.availability();
    }
    fn load_projects(&mut self) {
        self.start_job(
            || {
                projects::list().map(|projects| Job::Projects {
                    projects,
                    select: None,
                    saved: false,
                })
            },
            "正在读取项目配置…",
        );
    }
    fn receive(&mut self) {
        self.retired_reads
            .retain(|rx| matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        if let Some(rx) = &self.origin_read {
            match rx.try_recv() {
                Ok(super::navigation::Outcome::Archive(text)) => {
                    self.origin_read = None;
                    set_text(self.ui.detail, &text);
                    self.update_edit_scroll(self.ui.detail);
                    send(self.ui.detail, EM_SETSEL, 0, 0);
                }
                Ok(_) | Err(TryRecvError::Disconnected) => {
                    self.origin_read = None;
                    set_text(self.ui.detail, "原文读取未完成，请重新打开");
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let Some(job) = &self.job else {
            return;
        };
        let result = match job.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(_) => Err("操作中断，请重试".into()),
        };
        self.job = None;
        match result {
            Ok(Job::Projects {
                projects,
                select,
                saved,
            }) => {
                self.projects = projects;
                if saved {
                    self.editor = None;
                    self.page = Page::Manage;
                    self.scroll_y = 0;
                }
                self.rebuild_projects(select.as_deref());
                self.layout();
                self.set_status(
                    if saved {
                        "配置已保存并读回；同步时更新项目取样"
                    } else if self.page == Page::List {
                        ""
                    } else {
                        "项目配置已读回"
                    },
                    false,
                );
            }
            Ok(Job::Chats(chats)) => {
                self.chats = Some(chats);
                self.populate_accounts();
                self.render_chats();
                self.set_status("名单来自本机缓存，仅显示已核实会话", false);
            }
            Ok(Job::Work) => self.set_status("已打开工作底稿，已有人工修改保留", false),
            Ok(Job::Opened) => self.set_status("已请求打开本次材料目录。", false),
            Ok(Job::Created(message)) => {
                self.stamp = None;
                self.refresh_agenda();
                self.navigate(Page::Materials);
                self.set_status(&message, false);
            }
            Ok(Job::Materials {
                project,
                account,
                previous,
                rows,
            }) => {
                if self.page == Page::Materials
                    && self
                        .selected_project()
                        .is_some_and(|p| p.name == project && p.account == account)
                {
                    self.show_materials(rows, previous);
                } else {
                    self.set_status("", false);
                }
            }
            Err(error) => self.set_status(&error, true),
        }
        self.availability();
    }
    fn refresh_agenda(&mut self) {
        let actions_path = self.data.join("agenda/project-task-actions.json");
        let actions_stamp = match fs::metadata(&actions_path) {
            Ok(m) => m.modified().ok().map(|t| (t, m.len())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                self.set_status("人工状态暂不可读，保留上次结果", true);
                self.actions_stamp
            }
        };
        if actions_stamp != self.actions_stamp {
            if let Some(actions) = fs::read(&actions_path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
            {
                self.actions = actions;
                self.actions_stamp = actions_stamp;
                self.refresh_rows();
            } else if actions_stamp.is_none() {
                self.actions.clear();
                self.actions_stamp = None;
                self.refresh_rows();
            }
        }
        let path = self.data.join("agenda/agenda.json");
        let stamp = fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
        if stamp.is_some() && stamp == self.stamp {
            return;
        }
        match fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(agenda) => {
                self.agenda = agenda;
                self.stamp = stamp;
                self.rebuild_projects(None);
            }
            None if self.stamp.is_some() => self.set_status("最新取样暂不可读，保留上次结果", true),
            None => {}
        }
    }
    fn begin_edit(&mut self, existing: bool) {
        if self.job.is_some() {
            return;
        }
        let p = if existing {
            self.selected_project().cloned()
        } else {
            None
        };
        if existing && p.is_none() {
            return;
        }
        let name = p.as_ref().map(|p| p.name.as_str()).unwrap_or("");
        set_text(self.ui.name, name);
        self.editor = Some(Editor {
            existing,
            account: p.as_ref().map(|p| p.account.clone()).unwrap_or_default(),
            selected: p
                .map(|p| p.targets.into_iter().map(|t| t.chat).collect())
                .unwrap_or_default(),
            visible_ids: vec![],
        });
        self.scroll_y = 0;
        set_enabled(self.ui.name, !existing);
        set_enabled(self.ui.account, !existing);
        set_text(self.ui.search, "");
        self.populate_accounts();
        self.render_chats();
        self.layout();
        if self.chats.is_none() {
            self.start_job(
                || projects::cached_chats().map(Job::Chats),
                "正在读取本机已核实名单…",
            );
        } else {
            self.set_status(
                "只配置本机跟踪，不向会话发送消息。已有项目名称和账号保持稳定。",
                false,
            );
        }
    }
    fn populate_accounts(&mut self) {
        self.accounts = self
            .chats
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|c| projects::trackable(c))
            .map(|c| c.account_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(editor) = &self.editor {
            if !editor.account.is_empty() && !self.accounts.contains(&editor.account) {
                self.accounts.push(editor.account.clone());
            }
        }
        send(self.ui.account, CB_RESETCONTENT, 0, 0);
        for account in &self.accounts {
            let units = wide(account);
            send(self.ui.account, CB_ADDSTRING, 0, units.as_ptr() as isize);
        }
        if let Some(editor) = &mut self.editor {
            let index = self
                .accounts
                .iter()
                .position(|a| a == &editor.account)
                .or_else(|| (!self.accounts.is_empty()).then_some(0));
            if let Some(i) = index {
                editor.account = self.accounts[i].clone();
            }
            send(
                self.ui.account,
                CB_SETCURSEL,
                index.unwrap_or(usize::MAX),
                0,
            );
        }
    }
    fn capture_chat_selection(&mut self) {
        if let Some(editor) = &mut self.editor {
            for (i, id) in editor.visible_ids.iter().enumerate() {
                if send(self.ui.chats, LB_GETSEL, i, 0).0 > 0 {
                    editor.selected.insert(id.clone());
                } else {
                    editor.selected.remove(id);
                }
            }
        }
        self.selection_caption();
    }
    fn render_chats(&mut self) {
        let filter = text(self.ui.search).trim().to_lowercase();
        let Some(editor) = &mut self.editor else {
            return;
        };
        let redraw_chats = control_visible(self.ui.chats);
        if redraw_chats {
            send(self.ui.chats, WM_SETREDRAW, 0, 0);
        }
        send(self.ui.chats, LB_RESETCONTENT, 0, 0);
        editor.visible_ids.clear();
        for chat in self
            .chats
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|c| projects::trackable(c) && c.account_id == editor.account)
        {
            let kind = match chat.kind {
                ConversationKind::Group => "群",
                ConversationKind::Friend => "私聊",
                ConversationKind::Other => "会话",
            };
            let label = format!("{}\n{kind} · {}", chat.display_name, chat.id);
            if !filter.is_empty() && !label.to_lowercase().contains(&filter) {
                continue;
            }
            let units = wide(&label);
            let i = send(self.ui.chats, LB_ADDSTRING, 0, units.as_ptr() as isize).0;
            if i >= 0 {
                editor.visible_ids.push(chat.id.clone());
                send(
                    self.ui.chats,
                    LB_SETSEL,
                    usize::from(editor.selected.contains(&chat.id)),
                    i,
                );
            }
        }
        // An existing unavailable source is never silently discarded while editing.
        for id in
            editor.selected.iter().filter(|id| {
                !self.chats.as_deref().unwrap_or_default().iter().any(|c| {
                    c.account_id == editor.account && &c.id == *id && projects::trackable(c)
                })
            })
        {
            let known_name = self
                .projects
                .iter()
                .filter(|p| p.account == editor.account)
                .flat_map(|p| &p.targets)
                .find(|t| &t.chat == id)
                .map(|t| t.configured_name.as_str())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or("来源当前不可用");
            let label = wide(&format!("{known_name}\n已选·不可用 · {id}"));
            let i = send(self.ui.chats, LB_ADDSTRING, 0, label.as_ptr() as isize).0;
            if i >= 0 {
                editor.visible_ids.push(id.clone());
                send(self.ui.chats, LB_SETSEL, 1, i);
            }
        }
        if redraw_chats {
            send(self.ui.chats, WM_SETREDRAW, 1, 0);
        }
        self.update_list_scroll(self.ui.chats);
        self.selection_caption();
    }
    fn selection_caption(&self) {
        if let Some(editor) = &self.editor {
            let missing = editor
                .selected
                .iter()
                .filter(|id| {
                    !self.chats.as_deref().unwrap_or_default().iter().any(|c| {
                        c.account_id == editor.account && &c.id == *id && projects::trackable(c)
                    })
                })
                .count();
            set_text(
                self.ui.selection,
                &format!(
                    "已选 {} 个会话{}",
                    editor.selected.len(),
                    if missing == 0 {
                        String::new()
                    } else {
                        format!(" · {missing} 个当前不可用，需重选或取消")
                    }
                ),
            );
            self.update_edit_scroll(self.ui.selection);
        }
    }
    fn prepare_save(&mut self) -> Result<SaveInput, String> {
        self.capture_chat_selection();
        let editor = self.editor.as_ref().ok_or("未在编辑项目")?;
        let input = projects::save_input(
            &text(self.ui.name),
            &editor.account,
            &editor.selected,
            self.chats.as_deref().unwrap_or_default(),
        )?;
        if !editor.existing && self.projects.iter().any(|p| p.name == input.name) {
            return Err("已有同名项目，请换一个名称或编辑原项目".into());
        }
        Ok(input)
    }
    fn command(&mut self, id: u16, notification: u32) {
        let focus = match id {
            NAME | SEARCH | TASK_TITLE | TASK_DATE => notification == EN_SETFOCUS,
            ACCOUNT | PROJECT | MATERIAL => notification == CBN_SETFOCUS,
            ROWS | CHATS => notification == LBN_SETFOCUS,
            NEW | EDIT | TOGGLE | CHANGES | CURRENT | ORIGIN | WORK | SAVE | CANCEL | REFRESH
            | MANAGE | DETAIL_OPEN | BACK | MATERIALS | OPEN_MATERIAL | CREATE_TASK
            | CONFIRM_TASK => notification == BN_SETFOCUS,
            _ => false,
        };
        if focus {
            if let Ok(control) = unsafe { GetDlgItem(Some(self.window), i32::from(id)) } {
                self.ensure_visible(control);
            }
            return;
        }
        if matches!(
            id,
            NEW | EDIT
                | TOGGLE
                | CHANGES
                | CURRENT
                | ORIGIN
                | WORK
                | SAVE
                | CANCEL
                | REFRESH
                | MANAGE
                | DETAIL_OPEN
                | BACK
                | MATERIALS
                | OPEN_MATERIAL
                | CREATE_TASK
                | CONFIRM_TASK
        ) && notification != BN_CLICKED
        {
            return;
        }
        match id {
            PROJECT if notification == CBN_SELCHANGE => {
                self.selected_name = self
                    .names
                    .get(send(self.ui.project, CB_GETCURSEL, 0, 0).0 as usize)
                    .cloned();
                self.refresh_rows();
            }
            MANAGE => self.navigate(Page::Manage),
            MATERIALS
                if self.page == Page::List
                    && self.job.is_none()
                    && self.selected_project().is_some() =>
            {
                self.navigate(Page::Materials);
                self.load_materials();
            }
            MATERIAL if notification == CBN_SELCHANGE && self.page == Page::Materials => {
                self.material_detail()
            }
            CREATE_TASK
                if self.page == Page::Materials
                    && self.job.is_none()
                    && self.selected_material().is_some_and(|m| m.can_open()) =>
            {
                set_text(self.ui.task_title, "");
                set_text(self.ui.task_date, "");
                self.set_status("", false);
                self.navigate(Page::Draft);
                self.ensure_visible(self.ui.task_title);
            }
            TASK_TITLE if notification == EN_CHANGE && self.page == Page::Draft => {
                self.availability()
            }
            CONFIRM_TASK if self.page == Page::Draft && self.job.is_none() => {
                let title = text(self.ui.task_title).trim().to_owned();
                let date = text(self.ui.task_date).trim().to_owned();
                if title.is_empty() {
                    self.set_status("请填写待办标题。", true);
                    return;
                }
                if let (Some(p), Some(m)) = (
                    self.selected_project(),
                    self.selected_material().filter(|m| m.can_open()),
                ) {
                    let (name, account, id, data) = (
                        p.name.clone(),
                        p.account.clone(),
                        m.id.clone(),
                        self.data.clone(),
                    );
                    self.start_job(
                        move || {
                            export_material::create_task(&name, &account, &id, &title, &date, &data)
                                .map(Job::Created)
                        },
                        "正在核对并创建待办…",
                    );
                }
            }
            OPEN_MATERIAL if self.page == Page::Materials => {
                if let (Some(p), Some(m)) = (
                    self.selected_project(),
                    self.selected_material().filter(|m| m.can_open()),
                ) {
                    let (name, account, id, data) = (
                        p.name.clone(),
                        p.account.clone(),
                        m.id.clone(),
                        self.data.clone(),
                    );
                    self.start_job(
                        move || {
                            export_material::open(&name, &account, &id, &data).map(|_| Job::Opened)
                        },
                        "正在核对材料文件…",
                    );
                }
            }
            DETAIL_OPEN => {
                if self.selected_row().is_some() {
                    self.navigate(Page::Detail);
                }
            }
            BACK if self.page == Page::Draft => {
                if self.job.is_none() {
                    self.navigate(Page::Materials);
                    self.set_status("", false);
                }
            }
            BACK => self.navigate(if self.page == Page::Origin {
                Page::Detail
            } else {
                Page::List
            }),
            NEW => self.begin_edit(false),
            EDIT => self.begin_edit(true),
            TOGGLE => {
                if let Some(p) = self.selected_project() {
                    let name = p.name.clone();
                    let enabled = !p.enabled;
                    self.start_job(
                        move || {
                            projects::toggle(&name, enabled).map(|projects| Job::Projects {
                                projects,
                                select: Some(name),
                                saved: false,
                            })
                        },
                        "正在保存启停状态…",
                    );
                }
            }
            REFRESH if self.page == Page::Materials => self.load_materials(),
            REFRESH => {
                if self.editor.is_some() {
                    self.capture_chat_selection();
                    self.start_job(
                        || projects::cached_chats().map(Job::Chats),
                        "正在重新读取本机缓存名单…",
                    );
                } else {
                    self.chats = None;
                    self.stamp = None;
                    self.refresh_agenda();
                    self.load_projects();
                }
            }
            CHANGES | CURRENT => {
                self.changes = id == CHANGES;
                self.refresh_rows();
                self.layout();
            }
            ROWS if notification == LBN_SELCHANGE => self.selection_detail(),
            ROWS if notification == LBN_DBLCLK => {
                if let Some(task) = self.selected_task() {
                    let request = task.task.origin_request();
                    super::APP.with(|state| {
                        if let Ok(mut state) = state.try_borrow_mut() && let Some(app) = state.as_mut() {
                            app.start_origin(request, true);
                            if app.origin_result.is_some() {
                                self.set_status("正在微信中定位所选来源…", false);
                            }
                        }
                    });
                } else if self.selected_row().is_some() {
                    self.navigate(Page::Detail);
                }
            }
            ORIGIN => {
                if self.selected_task().is_some() {
                    self.navigate(Page::Origin);
                }
            }
            WORK => {
                if let Some(id) = self.selected_task().and_then(|t| t.task.id.clone()) {
                    self.start_job(
                        move || super::run_task_action(&id, "work").map(|()| Job::Work),
                        "正在打开工作底稿…",
                    );
                }
            }
            ACCOUNT if notification == CBN_SELCHANGE => {
                if let Some(editor) = &mut self.editor {
                    if !editor.existing {
                        editor.account = self
                            .accounts
                            .get(send(self.ui.account, CB_GETCURSEL, 0, 0).0 as usize)
                            .cloned()
                            .unwrap_or_default();
                        editor.selected.clear();
                    }
                }
                self.render_chats();
            }
            SEARCH if notification == EN_CHANGE => {
                self.capture_chat_selection();
                self.render_chats();
            }
            CHATS if notification == LBN_SELCHANGE => self.capture_chat_selection(),
            SAVE => match self.prepare_save() {
                Ok(input) => self.start_job(
                    move || {
                        projects::save(&input).map(|projects| Job::Projects {
                            projects,
                            select: Some(input.name),
                            saved: true,
                        })
                    },
                    "正在保存项目来源…",
                ),
                Err(error) => self.set_status(&error, true),
            },
            CANCEL if self.job.is_none() => {
                self.editor = None;
                self.navigate(Page::Manage);
                self.set_status("未保存的编辑已取消", false);
            }
            _ => {}
        }
    }
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        if item.CtlID == u32::from(ROWS) || item.CtlID == u32::from(CHATS) {
            fill(item.hDC, item.rcItem, if selected { SOFT } else { WHITE });
            if item.itemID == u32::MAX {
                return;
            }
            let label = list_text(item.hwndItem, item.itemID as usize);
            let (title, meta) = label.split_once('\n').unwrap_or((&label, ""));
            if selected {
                let mut marker = item.rcItem;
                marker.right = marker.left + self.px(3);
                marker.top += self.px(5);
                marker.bottom -= self.px(5);
                fill(item.hDC, marker, GREEN);
            }
            let mut title_rect = item.rcItem;
            title_rect.left += self.px(10);
            title_rect.right -= self.px(6);
            title_rect.top += self.px(4);
            title_rect.bottom = title_rect.top + self.px(32);
            let title_bottom = draw_title(item.hDC, title, title_rect, self.font, self.px(16));
            if !meta.is_empty() {
                let mut meta_rect = item.rcItem;
                meta_rect.left += self.px(10);
                meta_rect.right -= self.px(6);
                meta_rect.top = title_bottom + self.px(2);
                meta_rect.bottom =
                    (meta_rect.top + self.px(14)).min(item.rcItem.bottom - self.px(3));
                draw_text(
                    item.hDC,
                    meta,
                    meta_rect,
                    self.meta_font,
                    if selected { GREEN } else { MUTED },
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            if item.itemState.0 & ODS_FOCUS.0 != 0 {
                let _ = unsafe { DrawFocusRect(item.hDC, &item.rcItem) };
            }
            return;
        }
        let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
        let active = (item.CtlID == u32::from(CHANGES) && self.changes)
            || (item.CtlID == u32::from(CURRENT) && !self.changes);
        let primary = matches!(
            item.CtlID as u16,
            DETAIL_OPEN | SAVE | CREATE_TASK | CONFIRM_TASK
        );
        fill(item.hDC, item.rcItem, PAPER);
        fill_round(
            item.hDC,
            item.rcItem,
            self.px(6),
            if disabled {
                DISABLED
            } else if primary && selected {
                super::style::GREEN_PRESSED
            } else if primary {
                GREEN
            } else if selected {
                STROKE
            } else if active {
                SOFT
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
            } else if active {
                GREEN
            } else {
                INK
            },
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS,
        );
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

impl Drop for Tracker {
    fn drop(&mut self) {
        drop_font(self.font);
        drop_font(self.meta_font);
    }
}
fn list_text(window: HWND, index: usize) -> String {
    let length = send(window, LB_GETTEXTLEN, index, 0).0;
    if length < 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let read = send(window, LB_GETTEXT, index, buffer.as_mut_ptr() as isize).0;
    if read < 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buffer[..read as usize])
    }
}
fn due_label(task: &super::tasks::ProjectTask) -> String {
    let date = task.deadline().filter(|s| !s.trim().is_empty());
    let time = if task.personal["deadline_source"] == "manual" {
        task.personal["time"].as_str()
    } else {
        task.personal["time"].as_str().or(task.task.time.as_deref())
    }
    .filter(|s| !s.trim().is_empty());
    match (date, time) {
        (Some(date), Some(time)) => format!(" · 截止 {date} {time}"),
        (Some(date), None) => format!(" · 截止 {date}"),
        (None, Some(time)) => format!(" · 时间 {time}"),
        _ => String::new(),
    }
}
fn control_visible(window: HWND) -> bool {
    unsafe { GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
}
fn text(window: HWND) -> String {
    let mut buffer = vec![0; unsafe { GetWindowTextLengthW(window) } as usize + 1];
    let len = unsafe { GetWindowTextW(window, &mut buffer) } as usize;
    String::from_utf16_lossy(&buffer[..len])
}

pub(super) unsafe extern "system" fn proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCDESTROY => {
            TRACKER.with(|s| {
                if let Ok(mut state) = s.try_borrow_mut() {
                    if state.as_ref().is_some_and(|s| s.window == window) {
                        state.take();
                    }
                }
            });
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
        WM_ERASEBKGND => {
            let mut r = RECT::default();
            if unsafe { GetClientRect(window, &mut r) }.is_ok() {
                fill(HDC(wparam.0 as *mut _), r, PAPER);
            }
            return LRESULT(1);
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut _);
            let background = if message == WM_CTLCOLORSTATIC { PAPER } else { WHITE };
            unsafe {
                SetTextColor(dc, INK);
                SetBkColor(dc, background);
                SetDCBrushColor(dc, background);
                return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
            }
        }
        WM_CLOSE => {
            if busy() || editing() {
                TRACKER.with(|s| {
                    if let Ok(mut s) = s.try_borrow_mut() {
                        if let Some(t) = s.as_mut() {
                            t.set_status("请等待操作结束，并保存或取消编辑后再关闭。", true);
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
    let handled = TRACKER.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let tracker = state.as_mut()?;
        match message {
            WM_SIZE | WM_DPICHANGED => tracker.layout(),
            WM_TIMER if wparam.0 == TIMER => {
                tracker.receive();
                if tracker.last_refresh.elapsed() >= std::time::Duration::from_millis(1500)
                    && unsafe { IsWindowVisible(window) }.as_bool() {
                    tracker.last_refresh = std::time::Instant::now();
                    tracker.refresh_agenda();
                }
            }
            WM_VSCROLL => tracker.scroll((wparam.0 & 0xffff) as u32, 0),
            WM_MOUSEWHEEL => tracker.scroll(0, ((wparam.0 >> 16) as i16) as i32),
            WM_COMMAND => tracker.command(wparam.0 as u16, (wparam.0 >> 16) as u32),
            WM_DRAWITEM => tracker.draw(unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) }),
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use windows::Win32::{
        System::LibraryLoader::GetModuleHandleW, UI::Input::KeyboardAndMouse::IsWindowEnabled,
    };
    struct Hidden(HWND);
    impl Drop for Hidden {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    fn fixture() -> (Hidden, Tracker) {
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        let window = Hidden(
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("project tracking fixture"),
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
        let tracker = Tracker::new(window.0, instance).unwrap();
        (window, tracker)
    }
    fn wait_for_result(tracker: &mut Tracker) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while tracker.job.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            tracker.receive();
            super::super::assert_hidden_host(tracker.window);
        }
        assert!(
            !tracker.status_error && tracker.job.is_none(),
            "{}",
            text(tracker.ui.status)
        );
    }

    // Reuse the exact directory and project written via the export controls.
    pub(in crate::sidebar) fn read_added_material(data: &std::path::Path, intact: bool) {
        let (_window, mut tracker) = fixture();
        tracker.data = data.to_owned();
        tracker.projects = vec![Project {
            name: "项目甲".into(),
            account: "account".into(),
            ..Default::default()
        }];
        tracker.rebuild_projects(Some("项目甲"));
        tracker.command(MATERIALS, BN_CLICKED);
        assert_eq!(tracker.page, Page::Materials);
        assert!(tracker.job.is_some());
        wait_for_result(&mut tracker);
        assert_eq!(tracker.materials.len(), 1);
        assert!(text(tracker.ui.detail).contains("同一段文字"));
        assert_eq!(
            unsafe { IsWindowEnabled(tracker.ui.open_material) }.as_bool(),
            intact
        );
        assert_eq!(
            unsafe { IsWindowEnabled(tracker.ui.create_task) }.as_bool(),
            intact
        );
        assert!(control_visible(tracker.ui.material) && !control_visible(tracker.ui.rows));
        let agenda = data.join("agenda/agenda.json");
        let before = fs::read(&agenda).ok();
        tracker.command(CREATE_TASK, BN_CLICKED);
        if intact {
            assert_eq!(tracker.page, Page::Draft);
            assert!(!unsafe { IsWindowEnabled(tracker.ui.confirm_task) }.as_bool());
            set_text(tracker.ui.task_title, "准备提交");
            tracker.command(TASK_TITLE, EN_CHANGE);
            assert!(unsafe { IsWindowEnabled(tracker.ui.confirm_task) }.as_bool());
            tracker.command(BACK, BN_CLICKED);
        }
        assert_eq!(tracker.page, Page::Materials);
        assert!(tracker.job.is_none() && fs::read(&agenda).ok() == before);
        if intact {
            for (title, expected) in [("确认交付计划", "已创建"), ("重试不覆盖", "未重复创建")]
            {
                tracker.command(CREATE_TASK, BN_CLICKED);
                set_text(tracker.ui.task_title, title);
                tracker.command(TASK_TITLE, EN_CHANGE);
                set_text(tracker.ui.task_date, "2026-12-15");
                tracker.command(CONFIRM_TASK, BN_CLICKED);
                assert!(tracker.job.is_some());
                tracker.command(BACK, BN_CLICKED);
                assert_eq!(tracker.page, Page::Draft);
                wait_for_result(&mut tracker);
                assert!(
                    !tracker.status_error && text(tracker.ui.status).contains(expected),
                    "{}",
                    text(tracker.ui.status)
                );
                assert_eq!(tracker.page, Page::Materials);
            }
            assert_eq!(tracker.agenda.project_tasks.len(), 1);
            let task = &tracker.agenda.project_tasks[0];
            assert_eq!(task.task.title, "确认交付计划");
            assert_eq!(
                task.state(&tracker.actions)
                    .unwrap()
                    .planned_date
                    .as_deref(),
                Some("2026-12-15")
            );
            assert_eq!(task.task.source.as_deref(), Some("同一段文字"));
        }
        tracker.command(BACK, BN_CLICKED);
        assert_eq!(tracker.page, Page::List);
        assert!(tracker.materials.is_empty() && control_visible(tracker.ui.rows));
        super::super::assert_hidden_host(tracker.window);
        if intact {
            assert!(list_text(tracker.ui.rows, 0).contains("确认交付计划"));
        }
    }

    fn chats() -> Vec<Conversation> {
        vec![
            Conversation {
                account_id: "a".into(),
                id: "group".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Group,
                identity_verified: true,
            },
            Conversation {
                account_id: "a".into(),
                id: "private".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Friend,
                identity_verified: true,
            },
            Conversation {
                account_id: "b".into(),
                id: "other".into(),
                display_name: "同名".into(),
                kind: ConversationKind::Friend,
                identity_verified: true,
            },
            Conversation {
                account_id: "a".into(),
                id: "unknown".into(),
                display_name: "未核实".into(),
                kind: ConversationKind::Other,
                identity_verified: false,
            },
        ]
    }
    #[test]
    fn native_editor_mixes_group_and_private_with_stable_identity_and_search_retention() {
        let (window, mut t) = fixture();
        t.chats = Some(chats());
        t.begin_edit(false);
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());
        assert_eq!(send(t.ui.chats, LB_GETCOUNT, 0, 0).0, 2);
        set_text(t.ui.name, "协作项目");
        send(t.ui.chats, LB_SETSEL, 1, 0);
        send(t.ui.chats, LB_SETSEL, 1, 1);
        t.capture_chat_selection();
        set_text(t.ui.search, "private");
        t.command(SEARCH, EN_CHANGE);
        assert_eq!(send(t.ui.chats, LB_GETCOUNT, 0, 0).0, 1);
        assert_eq!(send(t.ui.chats, LB_GETSEL, 0, 0).0, 1);
        assert!(text(t.ui.selection).contains("已选 2"));
        let input = t.prepare_save().unwrap();
        assert_eq!(input.chat_ids, ["group", "private"]);
        assert_eq!(input.account, "a");
        send(t.ui.account, CB_SETCURSEL, 1, 0);
        t.command(ACCOUNT, CBN_SELCHANGE);
        assert!(t.editor.as_ref().unwrap().selected.is_empty());
        assert!(t.prepare_save().is_err());
        t.command(CANCEL, 0);
        assert!(t.editor.is_none());
    }
    #[test]
    fn native_editor_keeps_missing_source_visible_and_failed_save_preserves_edit() {
        let (_window, mut t) = fixture();
        t.chats = Some(chats());
        t.projects = serde_json::from_value(
            serde_json::json!([{"name":"固定名","enabled":true,"account":"a",
            "targets":[{"chat":"group"},{"chat":"missing"}]}]),
        )
        .unwrap();
        t.rebuild_projects(Some("固定名"));
        t.begin_edit(true);
        assert!(!unsafe { IsWindowEnabled(t.ui.name) }.as_bool());
        assert!(!unsafe { IsWindowEnabled(t.ui.account) }.as_bool());
        assert_eq!(send(t.ui.chats, LB_GETCOUNT, 0, 0).0, 3);
        assert!(text(t.ui.selection).contains("1 个当前不可用"));
        assert!(t.prepare_save().is_err());
        let (tx, rx) = mpsc::channel();
        t.job = Some(rx);
        tx.send(Err("保存失败".into())).unwrap();
        t.receive();
        assert!(t.editor.is_some());
        assert_eq!(text(t.ui.name), "固定名");
        assert_eq!(text(t.ui.status), "保存失败");
        send(t.ui.chats, LB_SETSEL, 0, 2);
        t.capture_chat_selection();
        assert_eq!(t.prepare_save().unwrap().chat_ids, ["group"]);
    }
    #[test]
    fn native_project_browser_shows_changes_and_current_history_with_sources() {
        let (window, mut t) = fixture();
        t.agenda=serde_json::from_value(serde_json::json!({"updated":"fixture", "project_tasks":[
            {"id":"old","title":"验收旧卡","project":"旧项目","ownership":"mine","group":"历史群","source":"保留原话","tracking_missing":true},
            {"id":"a","title":"新版材料","project":"项目甲","ownership":"mine","group":"项目群","evidence_status":"open"},
            {"id":"c","title":"已取消的安排","project":"项目甲","group":"项目群","evidence_status":"cancelled"}],
            "project_snapshots":[{"project":"项目甲","updated":"2026-12-02T20:00:00+08:00","enabled":true,
                "refresh_state":"updated","changes_current":true,"summary":{"open":1,"mine":1,"cancelled":1},
                "changes":[{"kind":"new","task_id":"a","title":"新版材料","detail":"补交签字页"},{"kind":"cancelled","task_id":"c","title":"已取消的安排"}]}]})).unwrap();
        t.rebuild_projects(Some("项目甲"));
        assert!(!t.changes, "项目默认先显示安排");
        assert_eq!(send(t.ui.rows, LB_GETCOUNT, 0, 0).0, 2);
        assert!(list_text(t.ui.rows, 0).starts_with("新版材料\n"));
        t.command(CHANGES, 0);
        assert!(text(t.ui.detail).contains("补交签字页"));
        assert!(unsafe { IsWindowEnabled(t.ui.origin) }.as_bool());
        assert!(t.summary_text.contains("未结 1"));
        t.command(CURRENT, 0);
        send(t.ui.rows, LB_SETCURSEL, 1, 0);
        t.selection_detail();
        assert!(text(t.ui.detail).contains("已取消（来源）"));
        t.rebuild_projects(Some("旧项目"));
        assert_eq!(send(t.ui.rows, LB_GETCOUNT, 0, 0).0, 1);
        assert!(text(t.ui.summary).contains("历史结果"));
        assert!(text(t.ui.detail).contains("保留原话"));
        assert!(text(t.ui.detail).contains("沿用上次，来源待复核"));
        assert!(unsafe { IsWindowEnabled(t.ui.origin) }.as_bool());
        assert!(unsafe { IsWindowEnabled(t.ui.work) }.as_bool());
        assert!(!unsafe { IsWindowEnabled(t.ui.edit) }.as_bool());
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());
    }
    #[test]
    fn project_rows_follow_effective_status_and_refresh_by_identity() {
        let (_window, mut tracker) = fixture();
        tracker.agenda = serde_json::from_value(serde_json::json!({
            "updated":"fixture", "project_tasks":[
                {"id":"a","title":"已有回执","project":"项目","ownership":"mine","personal":{"status":"accepted"}},
                {"id":"b","title":"要求重交","project":"项目","evidence_status":"submitted",
                    "time":"15:30","personal":{"status":"open","ownership":"mine","date":"2026-12-15","deadline_source":"manual"}},
                {"id":"c","title":"取消","project":"项目","ownership":"mine"},
                {"id":"d","title":"完成","project":"项目","ownership":"mine"},
                {"id":"e","title":"已交","project":"项目","evidence_status":"submitted"},
                {"id":"f","title":"待核对","project":"项目"}
            ],"project_snapshots":[{"project":"项目","changes":[
                {"kind":"changed","task_id":"b","title":"要求重交","detail":"需新材料"}
            ]}]
        })).unwrap();
        tracker.actions = serde_json::from_value(serde_json::json!({
            "b":{"status":"submitted","planned_date":"2026-12-14"},
            "c":{"status":"cancelled"},"d":{"status":"completed"}
        }))
        .unwrap();
        tracker.rebuild_projects(Some("项目"));
        for (i, status) in [
            "已验收",
            "我负责",
            "已取消",
            "已完成",
            "已提交",
            "归属待核对",
        ]
        .iter()
        .enumerate()
        {
            assert!(list_text(tracker.ui.rows, i).contains(status));
        }
        let caption = list_text(tracker.ui.rows, 1);
        assert!(caption.contains("安排 2026-12-14") && caption.contains("截止 2026-12-15"));
        assert!(!caption.contains("15:30"));
        send(tracker.ui.rows, LB_SETCURSEL, 1, 0);
        tracker.command(CHANGES, BN_CLICKED);
        assert!(list_text(tracker.ui.rows, 0).contains("我负责"));
        tracker.command(CURRENT, BN_CLICKED);
        tracker.command(DETAIL_OPEN, BN_CLICKED);
        tracker.agenda.project_tasks.swap(0, 1);
        tracker.rebuild_projects(None);
        assert_eq!(tracker.page, Page::Detail);
        assert_eq!(
            tracker.selected_task().unwrap().task.id.as_deref(),
            Some("b")
        );
        tracker.agenda.project_tasks.remove(0);
        tracker.rebuild_projects(None);
        assert_eq!(tracker.page, Page::List);
        assert!(tracker.selected_task().is_none());
        assert!(!unsafe { IsWindowEnabled(tracker.ui.work) }.as_bool());
    }

    #[test]
    fn whole_agenda_accepts_pending_null_snapshots_and_does_not_report_failed_as_no_changes() {
        let (_window, mut t) = fixture();
        t.agenda=serde_json::from_str(r#"{"updated":"fixture","events":[{"title":"班群安排"}],
            "project_snapshots":[{"project":"新项目","updated":null,"changes":null,"summary":null,"refresh_state":"failed","changes_current":false,"error":"缓存读取失败"}]}"#).unwrap();
        assert_eq!(t.agenda.events.len(), 1);
        t.rebuild_projects(Some("新项目"));
        assert!(t.summary_text.contains("本轮更新失败"));
        assert!(t.summary_text.contains("缓存读取失败"));
        assert!(t.summary_text.contains("尚无可用统计"));
        t.command(CHANGES, 0);
        assert!(text(t.ui.detail).contains("没有可用的本轮变更"));
        assert!(!text(t.ui.detail).contains("本轮没有记录到变更"));
        t.command(MANAGE, 0);
        assert!(text(t.ui.detail).contains("缓存读取失败"));
        let legacy: Agenda =
            serde_json::from_str(r#"{"updated":"fixture","project_snapshots":null}"#).unwrap();
        assert!(legacy.project_snapshots.is_empty());
    }
    #[test]
    fn native_nested_pages_keep_selection_and_expand_origin_without_another_window() {
        assert!(project().starts_with(super::super::project_files().join(".tmp")));
        assert!(!project().join("data").exists());
        let (window, mut t) = fixture();
        t.projects = serde_json::from_value(serde_json::json!([
            {"name":"项目甲","account":"a","enabled":true,
             "targets":[{"chat":"private","configured_name":"资料协作人","kind":"friend"}]}
        ]))
        .unwrap();
        t.agenda = serde_json::from_value(serde_json::json!({"updated":"fixture","project_tasks":[
            {"id":"first","title":"甲安排","project":"项目甲","source":"甲的原话","group":"资料协作人"},
            {"id":"second","title":"乙安排","project":"项目甲","source":"乙的原话","group":"资料协作人",
             "material_clues":["材料原件线索"],"requirements":["签字后交付"]}
        ]})).unwrap();
        t.rebuild_projects(Some("项目甲"));
        t.command(NEW, BN_KILLFOCUS);
        assert!(t.editor.is_none(), "失焦通知不能误触新建");
        send(t.ui.rows, LB_SETCURSEL, 1, 0);
        t.command(ROWS, LBN_SELCHANGE);
        assert!(!control_visible(t.ui.detail));
        t.command(DETAIL_OPEN, 0);
        assert_eq!(t.page, Page::Detail);
        assert!(text(t.ui.detail).contains("材料原件线索"));
        assert!(text(t.ui.detail).contains("签字后交付"));
        assert!(!control_visible(t.ui.rows));
        assert!(control_visible(t.ui.origin));
        t.command(ORIGIN, 0);
        assert_eq!(t.page, Page::Origin);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while t.origin_read.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            t.receive();
        }
        assert!(text(t.ui.detail).contains("乙的原话"));
        assert_eq!(unsafe { GetParent(t.ui.detail) }.unwrap(), window.0);
        assert!(!control_visible(t.ui.origin));
        t.refresh_rows();
        assert!(!control_visible(t.ui.rows), "隐藏列表刷新不能重新显现");
        t.command(BACK, 0);
        assert_eq!(t.page, Page::Detail);
        t.command(BACK, 0);
        assert_eq!(t.page, Page::List);
        assert_eq!(send(t.ui.rows, LB_GETCURSEL, 0, 0).0, 1);
        t.command(MANAGE, 0);
        assert!(text(t.ui.detail).contains("资料协作人 · 好友"));
        assert!(text(t.ui.detail).contains("会话标识：private"));
        assert!(!control_visible(t.ui.rows));
        t.chats = Some(chats());
        t.command(EDIT, 0);
        assert_eq!(text(t.ui.page_title), "编辑来源");
        t.render_chats();
        assert!(!control_visible(t.ui.rows));
        t.command(CANCEL, 0);
        assert_eq!(t.page, Page::Manage);
        assert!(!control_visible(t.ui.chats));
        t.render_chats();
        assert!(!control_visible(t.ui.chats), "取消后隐藏名单不能因刷新显现");
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());
    }
    #[test]
    fn native_compact_rows_remove_only_exact_project_prefix_and_keep_full_detail_and_time() {
        let (_window, mut t) = fixture();
        t.agenda = serde_json::from_value(serde_json::json!({"updated":"fixture","project_tasks":[
            {"id":"a","title":"项目甲 · 签字材料","project":"项目甲","date":"2026-12-04","time":"14:30"},
            {"id":"b","title":"项目甲·无分隔空格","project":"项目甲"},
            {"id":"c","title":"项目乙 · 相关事项","project":"项目甲"}],
            "project_snapshots":[{"project":"项目甲","changes":[
                {"kind":"changed","task_id":"a","title":"项目甲 · 签字材料","detail":"补齐签字"}]}]
        })).unwrap();
        t.rebuild_projects(Some("项目甲"));
        assert!(list_text(t.ui.rows, 0).starts_with("签字材料\n"));
        assert!(list_text(t.ui.rows, 0).contains("2026-12-04 14:30"));
        assert!(list_text(t.ui.rows, 1).starts_with("项目甲·无分隔空格\n"));
        assert!(list_text(t.ui.rows, 2).starts_with("项目乙 · 相关事项\n"));
        assert_eq!(send(t.ui.rows, LB_GETITEMHEIGHT, 0, 0).0, t.px(58) as isize);
        assert_eq!(
            unsafe { GetWindowLongPtrW(t.ui.rows, GWL_STYLE) } as u32 & WS_BORDER.0,
            0
        );
        assert_eq!(
            unsafe { GetWindowLongPtrW(t.ui.detail, GWL_STYLE) } as u32 & WS_BORDER.0,
            0
        );
        t.command(DETAIL_OPEN, 0);
        assert!(text(t.ui.detail).contains("项目甲 · 签字材料"));
        t.command(BACK, 0);
        t.command(CHANGES, 0);
        assert!(list_text(t.ui.rows, 0).starts_with("签字材料\n"));
        assert!(list_text(t.ui.rows, 0).contains("14:30"));
        t.command(DETAIL_OPEN, 0);
        assert!(text(t.ui.detail).contains("项目甲 · 签字材料"));
    }
    #[test]
    fn native_status_hides_empty_scrollbar_clears_receipts_but_retains_scrollable_errors() {
        let (_window, mut t) = fixture();
        assert!(!control_visible(t.ui.status));
        assert_eq!(
            unsafe { GetWindowLongPtrW(t.ui.status, GWL_STYLE) } as u32 & WS_VSCROLL.0,
            0
        );
        assert_eq!(
            unsafe { GetWindowLongPtrW(t.ui.rows, GWL_STYLE) } as u32 & WS_VSCROLL.0,
            0
        );
        t.set_status("未保存的编辑已取消", false);
        t.navigate(Page::List);
        assert_eq!(text(t.ui.status), "");
        assert!(!control_visible(t.ui.status));
        let error = "保存失败，以下是可复制的完整错误内容。".repeat(60);
        t.set_status(&error, true);
        assert!(control_visible(t.ui.status));
        let style = unsafe { GetWindowLongPtrW(t.ui.status, GWL_STYLE) } as u32;
        assert_ne!(style & WS_VSCROLL.0, 0);
        assert_ne!(style & WS_TABSTOP.0, 0);
        t.navigate(Page::Manage);
        t.command(BACK, 0);
        assert_eq!(text(t.ui.status), error);
        assert!(control_visible(t.ui.status));
        send(t.ui.status, EM_SETSEL, 0, -1);
        assert_ne!(send(t.ui.status, EM_GETSEL, 0, 0).0, 0);
        t.set_status("", false);
        assert!(!control_visible(t.ui.status));
        assert_eq!(
            unsafe { GetWindowLongPtrW(t.ui.status, GWL_STYLE) } as u32 & WS_VSCROLL.0,
            0
        );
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
    #[test]
    fn native_pane_reflows_narrow_short_and_scaled_pages_with_reachable_editor_actions() {
        let (window, mut t) = fixture();
        let foreground = unsafe { GetForegroundWindow() };
        t.chats = Some(chats());
        for dpi in [96, 144, 192] {
            for (width, height) in [(155, 280), (272, 420), (272, 660)] {
                for page in [
                    Page::List,
                    Page::Manage,
                    Page::Detail,
                    Page::Origin,
                    Page::Materials,
                    Page::Draft,
                ] {
                    t.editor = None;
                    t.page = page;
                    t.scroll_y = 0;
                    place(window.0, 0, 0, width * dpi / 96, height * dpi / 96);
                    t.layout_at_dpi(dpi);
                    let mut client = RECT::default();
                    unsafe { GetClientRect(window.0, &mut client) }.unwrap();
                    let mut scroll = SCROLLINFO {
                        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                        fMask: SIF_ALL,
                        ..Default::default()
                    };
                    unsafe { GetScrollInfo(window.0, SB_VERT, &mut scroll) }.unwrap();
                    for control in t.ui.all().filter(|c| control_visible(*c)) {
                        let rect = child_rect(window.0, control);
                        assert!(
                            rect.left >= 0 && rect.right <= client.right,
                            "水平超出：dpi={dpi} width={width} page={page:?} {rect:?}"
                        );
                        assert!(rect.right > rect.left && rect.bottom > rect.top);
                        // Combo dropdowns intentionally extend below their collapsed field.
                        if control != t.ui.project
                            && control != t.ui.account
                            && control != t.ui.material
                        {
                            assert!(rect.top >= 0 && rect.bottom <= scroll.nMax + 1);
                        }
                    }
                }
                t.begin_edit(false);
                t.layout_at_dpi(dpi);
                set_text(t.ui.search, "private");
                send(t.ui.search, EM_SETSEL, 2, 5);
                t.layout_at_dpi(dpi);
                assert_eq!(text(t.ui.search), "private");
                assert!(control_visible(t.ui.refresh));
                assert!(!control_visible(t.ui.rows));
                t.ensure_visible(t.ui.save);
                let save = child_rect(window.0, t.ui.save);
                let mut client = RECT::default();
                unsafe { GetClientRect(window.0, &mut client) }.unwrap();
                assert!(
                    save.top >= 0 && save.bottom <= client.bottom,
                    "保存按钮必须可滚动到可视区：{save:?} {client:?}"
                );
                t.command(CANCEL, 0);
            }
        }
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
        assert!(!unsafe { IsWindowVisible(window.0) }.as_bool());
    }
}
