//! On-demand Direct2D/DirectWrite Dashboard Panel host (`daydial.exe --panel`).
//!
//! Overlaps background snapshot loading with Direct2D/DirectWrite initialization & font
//! prewarming, applies Win11 DWM frame styling, handles keyboard/mouse/IPC/export actions,
//! and exits the subprocess completely on close so Windows reclaims 100% of graphics memory.

use std::cell::RefCell;
use std::io::Write as _;
use std::time::{Duration, Instant};

use chrono::{Days, Local, NaiveDate};
use daydial_core::analytics::build_focus_card_data_with_rules;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{
    build_demo_snapshot, build_demo_snapshot_with_rules, default_demo_date, search_demo_history,
};
use daydial_core::merger::local_date_of_unix;
use daydial_core::model::{
    DashboardSnapshot, DashboardTab, DayAnnotation, PeriodScope, ReportScope, ReportVerbosity,
    ThemeMode,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::{export_day_json, generate_markdown_report};
use daydial_core::rules::RuleEngine;
use daydial_core::storage::{DataDir, DataStore};
use daydial_ui::d2d::{
    create_d2d_factory, init_dwrite_and_fonts_bg, D2DFactories, Fonts, WindowSurface,
};
use daydial_ui::panel::popover::{POPOVER_H_DIP, POPOVER_W_DIP};
use daydial_ui::panel::{
    today as panel_today, PanelAction, PanelMode, PanelView, DEFAULT_H_DIP, DEFAULT_W_DIP,
    MIN_H_DIP, MIN_W_DIP,
};
use daydial_ui::platform::{
    apply_win11_frame, apply_win11_popover_frame, copy_text_to_clipboard, dpi_for_point,
    enable_dpi_awareness, get_cursor_pos, get_work_area, is_autostart_enabled, is_packaged_msix,
    monitor_and_work_for_point, monitor_work_center, open_external_url, open_folder_in_explorer,
    popover_rect_near_tray, prompt_save_file, read_self_private_mb, set_autostart_enabled,
    to_wide_null, window_dpi_scale, GITHUB_ISSUES_URL, GITHUB_REPO_URL, WINDOWS_STARTUP_APPS_URI,
};
use daydial_ui::theme::theme_for;
use daydial_ui::widgets::{InlineEditKind, PanelUiState};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, SetBkColor,
    SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_MODERN, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, GetWindowTextLengthW, GetWindowTextW, KillTimer, LoadCursorW, MoveWindow,
    PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, ES_AUTOHSCROLL, GWL_EXSTYLE, GWL_STYLE, HCURSOR, HICON, HMENU, HWND_NOTOPMOST,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, MINMAXINFO, MSG, SM_CXICON, SM_CXSMICON, SM_CYICON,
    SM_CYSMICON, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_QUERYENDSESSION, WM_SETCURSOR, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_TABSTOP,
};

use crate::cli::AppOptions;
use crate::ipc::{
    acquire_panel_guard, activate_existing_panel, broadcast_config_sync, load_res_icon,
    notify_daemon_panel_state, notify_daemon_rules_changed, request_daemon_flush_live,
    send_daemon_focus_timer, CLASS_PANEL, RES_ICON_ACTIVE, WM_APP_ACTIVATE_INSTANCE,
    WM_APP_DATA_UPDATED, WM_APP_OPEN_OFFLINE_LOG, WM_APP_SYNC_CONFIG,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;
const EN_CHANGE: u16 = 0x0300;
const IDC_RULE_EDIT: usize = 5101;
const TIMER_LIVE_REFRESH: usize = 10;
const TIMER_TOAST_CLEAR: usize = 11;

#[derive(Default)]
struct RuleEditControl {
    hwnd: HWND,
    font: HFONT,
    font_dpi: i32,
    bg_brush: HBRUSH,
    brush_light: bool,
    visible: bool,
    edit_kind: Option<InlineEditKind>,
    suppress_change: bool,
    last_rect_px: (i32, i32, i32, i32),
}

impl Drop for RuleEditControl {
    fn drop(&mut self) {
        unsafe {
            if !self.font.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.bg_brush.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bg_brush.0));
            }
        }
    }
}

impl RuleEditControl {
    fn colors(light: bool) -> (COLORREF, COLORREF) {
        if light {
            // bg #ECEAE3, text #18191C (COLORREF 0x00BBGGRR)
            (COLORREF(0x00E3EAEC), COLORREF(0x001C1918))
        } else {
            // bg #131417, text #ECECEF
            (COLORREF(0x00171413), COLORREF(0x00EFECEC))
        }
    }

    fn ensure_style(&mut self, dpi: f32, light: bool) {
        let dpi_i = dpi.round() as i32;
        if self.bg_brush.0.is_null() || self.brush_light != light {
            unsafe {
                if !self.bg_brush.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.bg_brush.0));
                }
                let (bg, _) = Self::colors(light);
                self.bg_brush = CreateSolidBrush(bg);
                self.brush_light = light;
                if !self.hwnd.0.is_null() {
                    let _ = InvalidateRect(self.hwnd, None, true);
                }
            }
        }
        if self.font.0.is_null() || self.font_dpi != dpi_i {
            unsafe {
                if !self.font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.font.0));
                }
                let height = -((12.5 * dpi / 96.0).round() as i32).max(11);
                self.font = CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.0 as u32,
                    OUT_DEFAULT_PRECIS.0 as u32,
                    CLIP_DEFAULT_PRECIS.0 as u32,
                    CLEARTYPE_QUALITY.0 as u32,
                    (DEFAULT_PITCH.0 | FF_MODERN.0) as u32,
                    w!("Consolas"),
                );
                self.font_dpi = dpi_i;
                if !self.hwnd.0.is_null() {
                    let _ = SendMessageW(self.hwnd, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(1));
                }
            }
        }
    }

    fn sync(
        &mut self,
        parent: HWND,
        dpi: f32,
        light: bool,
        rect_dip: Option<(f32, f32, f32, f32)>,
        current_text: &str,
        kind: Option<InlineEditKind>,
    ) {
        let (Some((l, t, r, b)), Some(active_kind)) = (rect_dip, kind) else {
            if self.visible && !self.hwnd.0.is_null() {
                self.suppress_change = true;
                // SAFETY: `self.hwnd` is a live child `EDIT` window owned by `parent` on this UI
                // thread; clearing its text buffer while `suppress_change` is set ensures no stale
                // plaintext remains in the Win32 control when Privacy Mode hides an editor.
                unsafe {
                    let _ = SetWindowTextW(self.hwnd, w!(""));
                    if GetFocus() == self.hwnd {
                        let _ = SetFocus(parent);
                    }
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                self.suppress_change = false;
                self.visible = false;
                self.edit_kind = None;
            }
            return;
        };
        self.ensure_style(dpi, light);
        if self.hwnd.0.is_null() {
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let style = WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
                if let Ok(h) = CreateWindowExW(
                    Default::default(),
                    w!("EDIT"),
                    w!(""),
                    style,
                    0,
                    0,
                    10,
                    10,
                    parent,
                    HMENU(IDC_RULE_EDIT as *mut core::ffi::c_void),
                    hinst,
                    None,
                ) {
                    if !self.font.0.is_null() {
                        let _ = SendMessageW(h, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(0));
                    }
                    self.hwnd = h;
                    self.edit_kind = None;
                }
            }
        }
        if self.hwnd.0.is_null() {
            return;
        }
        let kind_changed = self.edit_kind != Some(active_kind);
        if kind_changed {
            let cue = match active_kind {
                InlineEditKind::Category => to_wide_null("输入分类名称，如：学习、论文、摸鱼"),
                InlineEditKind::Rule => to_wide_null("进程 / 域名 / 标题 / re:正则 / !排除"),
                InlineEditKind::Search => to_wide_null("搜索历史应用、标题、项目、域名或备注…"),
                InlineEditKind::OfflineLog => to_wide_null("输入活动标题，如：客户评审会 / 读《DDIA》…"),
                InlineEditKind::SegmentNote => to_wide_null("记录本段工作要点或说明（留空保存可清除）…"),
            };
            unsafe {
                let _ = SendMessageW(
                    self.hwnd,
                    EM_SETCUEBANNER,
                    WPARAM(1),
                    LPARAM(cue.as_ptr() as isize),
                );
            }
            self.edit_kind = Some(active_kind);
        }
        let scale = (dpi / 96.0).max(1.0);
        let px = (
            (l * scale).round() as i32,
            (t * scale).round() as i32,
            ((r - l) * scale).round().max(24.0) as i32,
            ((b - t) * scale).round().max(16.0) as i32,
        );
        if !self.visible || self.last_rect_px != px {
            unsafe {
                let _ = MoveWindow(self.hwnd, px.0, px.1, px.2, px.3, true);
            }
            self.last_rect_px = px;
        }
        let needs_text_sync = !self.visible || kind_changed || self.read_text() != current_text;
        if needs_text_sync {
            self.suppress_change = true;
            let w = to_wide_null(current_text);
            let end = current_text.encode_utf16().count();
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(w.as_ptr()));
                let _ = SendMessageW(self.hwnd, EM_SETSEL, WPARAM(end), LPARAM(end as isize));
            }
            self.suppress_change = false;
        }
        if !self.visible || kind_changed {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = SetFocus(self.hwnd);
            }
            self.visible = true;
        }
    }

    fn read_text(&self) -> String {
        if self.hwnd.0.is_null() {
            return String::new();
        }
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(self.hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got as usize])
        }
    }
}

/// Modal file-save request deferred until `PANEL` `RefCell` borrow is released,
/// preventing re-entrant borrow panics during `GetSaveFileNameW`'s nested Win32 modal loop.
enum PendingSaveDialog {
    Markdown {
        owner: HWND,
        default_name: String,
        content: String,
    },
    CardPng {
        owner: HWND,
        default_name: String,
        scope: ReportScope,
        theme: ThemeMode,
    },
    CardSvg {
        owner: HWND,
        default_name: String,
        content: String,
    },
    DayJson {
        owner: HWND,
        default_name: String,
        content: String,
    },
}

/// Snapshot of child `EDIT` layout extracted during `paint_now()` and applied OUTSIDE `PANEL`
/// borrow so synchronous `WM_COMMAND(EN_CHANGE)` from `SetWindowTextW` never re-enters `PANEL`.
struct RuleEditSyncRequest {
    parent: HWND,
    dpi: f32,
    light: bool,
    rect_dip: Option<(f32, f32, f32, f32)>,
    text: String,
    kind: Option<InlineEditKind>,
}

struct PanelHostState {
    hwnd: HWND,
    factories: D2DFactories,
    fonts: Fonts,
    surface: Option<WindowSurface>,
    view: PanelView,
    snapshot: DashboardSnapshot,
    store: DataStore,
    current_date: NaiveDate,
    is_demo: bool,
    self_test: bool,
    suppress_initial_activate: bool,
    popover_activated_once: bool,
    popover_opened_at: Instant,
    suppress_deactivate_dismiss: bool,
    tracking_mouse: bool,
    ribbon_captured: bool,
    toast_until: Option<Instant>,
    icon_big: HICON,
    icon_sm: HICON,
    cursor_arrow: HCURSOR,
    cursor_hand: HCURSOR,
}

impl Drop for PanelHostState {
    fn drop(&mut self) {
        self.view.icon_cache.clear();
        self.surface.take();
        unsafe {
            if !self.icon_big.0.is_null() {
                let _ = DestroyIcon(self.icon_big);
            }
            if !self.icon_sm.0.is_null() && self.icon_sm != self.icon_big {
                let _ = DestroyIcon(self.icon_sm);
            }
        }
    }
}

thread_local! {
    static PANEL: RefCell<Option<PanelHostState>> = const { RefCell::new(None) };
    static RULE_EDIT: RefCell<RuleEditControl> = RefCell::new(RuleEditControl::default());
}

fn with_panel<R>(f: impl FnOnce(&mut PanelHostState) -> R) -> Option<R> {
    PANEL.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        borrow.as_mut().map(f)
    })
}

fn with_rule_edit<R>(f: impl FnOnce(&mut RuleEditControl) -> R) -> Option<R> {
    RULE_EDIT.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        Some(f(&mut borrow))
    })
}

/// Applies a deferred native Win32 child `EDIT` sync request strictly OUTSIDE `PANEL`'s `RefCell`
/// borrow so synchronous `WM_COMMAND(EN_CHANGE)` / `WM_CTLCOLOREDIT` never re-enter `PANEL`.
fn sync_native_edit_control(req: RuleEditSyncRequest) {
    with_rule_edit(|ed| {
        ed.sync(
            req.parent,
            req.dpi,
            req.light,
            req.rect_dip,
            &req.text,
            req.kind,
        );
    });
}

/// Hardens inline/modal UI state whenever Privacy Mode transitions (including external
/// `WM_APP_SYNC_CONFIG` toggles from the tray or focus capsule).
///
/// Entering Privacy Mode closes and clears all plaintext-bearing editors (`seg_note`,
/// `rule_editor`, `cat_editor`, `offline_log`) and category pickers so zero unredacted text
/// lingers in D2D or the native Win32 `EDIT` control, while preserving `search_open` so the
/// host can immediately re-run search under Privacy Mode.
fn apply_privacy_transition_to_ui(ui: &mut PanelUiState, privacy_enabled: bool) {
    if privacy_enabled {
        ui.close_cat_picker();
        ui.seg_note_open = false;
        ui.seg_note_text.clear();
        ui.seg_note_label.clear();
        ui.seg_note_edit_rect = None;
        ui.seg_note_card_bounds = None;
        ui.rule_editor_open = false;
        ui.rule_editor_pattern.clear();
        ui.rule_editor_edit_rect = None;
        ui.cat_editor_open = false;
        ui.cat_editor_id = None;
        ui.offline_log_open = false;
        ui.offline_log_title.clear();
        ui.offline_log_edit_rect = None;
        ui.offline_log_card_bounds = None;
    }
    if !ui.search_open {
        ui.search_hits.clear();
    }
}

/// Resolves the calendar date to load before opening the Offline Activity Sheet from
/// tray/IPC (`WM_APP_OPEN_OFFLINE_LOG` or `--offline-log`).
///
/// Uses `local_date_of_unix(start_unix)` when a valid away span is supplied (or `today` when
/// no span is supplied), preventing today's away span from clamping to `23:55–24:00` on a stale
/// historical date if the panel was previously browsing an earlier day.
fn resolve_offline_log_target_date(
    span: Option<(i64, i64)>,
    is_demo: bool,
    demo_today: NaiveDate,
    today: NaiveDate,
) -> NaiveDate {
    if is_demo {
        return demo_today;
    }
    match span {
        Some((s, e)) if e > s => local_date_of_unix(s),
        _ => today,
    }
}

/// Executes any deferred modal Save File dialog strictly outside `PANEL`'s `RefCell` borrow.
/// Canceling the dialog (`None`) returns cleanly without writing any file.
fn run_pending_save_dialog(dialog: PendingSaveDialog) {
    match dialog {
        PendingSaveDialog::Markdown {
            owner,
            default_name,
            content,
        } => {
            let Some(path) = prompt_save_file(owner, &default_name, "Markdown (*.md)", "md") else {
                return;
            };
            let msg = if std::fs::write(&path, &content).is_ok() {
                format!("已保存日报：{}", path.display())
            } else {
                "保存 Markdown 失败".to_string()
            };
            with_panel(|p| p.show_toast(msg));
        }
        PendingSaveDialog::CardPng {
            owner,
            default_name,
            scope,
            theme,
        } => {
            let Some(path) = prompt_save_file(owner, &default_name, "PNG Image (*.png)", "png")
            else {
                return;
            };
            with_panel(|p| {
                match PanelView::export_focus_card_png(
                    &p.factories,
                    &p.fonts,
                    &p.snapshot,
                    scope,
                    theme,
                    p.view.privacy_mode,
                    path.clone(),
                ) {
                    Ok(()) => p.show_toast(format!("已保存高清卡片：{}", path.display())),
                    Err(_) => p.show_toast("导出 PNG 分享卡失败"),
                }
            });
        }
        PendingSaveDialog::CardSvg {
            owner,
            default_name,
            content,
        } => {
            let Some(path) = prompt_save_file(owner, &default_name, "SVG Image (*.svg)", "svg")
            else {
                return;
            };
            let msg = if std::fs::write(&path, &content).is_ok() {
                format!("已保存矢量 SVG：{}", path.display())
            } else {
                "导出 SVG 失败".to_string()
            };
            with_panel(|p| p.show_toast(msg));
        }
        PendingSaveDialog::DayJson {
            owner,
            default_name,
            content,
        } => {
            let Some(path) = prompt_save_file(owner, &default_name, "JSON (*.json)", "json")
            else {
                return;
            };
            let msg = if std::fs::write(&path, &content).is_ok() {
                format!("已导出 JSON：{}", path.display())
            } else {
                "导出 JSON 失败".to_string()
            };
            with_panel(|p| p.show_toast(msg));
        }
    }
}

impl PanelHostState {
    fn dpi(&self) -> f32 {
        (window_dpi_scale(self.hwnd) * 96.0).max(96.0)
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn arm_toast_timer(&mut self) {
        self.toast_until = Some(Instant::now() + Duration::from_millis(2200));
        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_TOAST_CLEAR, 2300, None);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.view.set_toast(msg);
        self.arm_toast_timer();
        self.invalidate();
    }

    fn sync_dwm_frame(&self) {
        let th = theme_for(self.view.theme_mode);
        if self.view.mode == PanelMode::Popover {
            apply_win11_popover_frame(self.hwnd, th.is_dark);
        } else {
            apply_win11_frame(self.hwnd, th.is_dark, th.caption_colorref);
        }
    }

    fn transition_mode(&mut self, next_mode: PanelMode, target_tab: Option<DashboardTab>) {
        let preserve_search = next_mode == PanelMode::Expanded && self.view.ui.search_open;
        if let Some(tab) = target_tab {
            self.view.set_tab(tab);
        }
        if self.view.mode == next_mode {
            if preserve_search {
                self.view.ui.search_open = true;
            }
            self.invalidate();
            return;
        }
        self.suppress_deactivate_dismiss = true;
        self.view.set_mode(next_mode);
        if preserve_search {
            self.view.ui.search_open = true;
            self.view.ui.search_scroll = 0.0;
        }

        let cursor = get_cursor_pos();
        let (monitor, work) = if let Some((cx, cy)) = cursor {
            monitor_and_work_for_point(cx, cy)
        } else {
            let w = get_work_area(0);
            (w, w)
        };
        let (wcx, wcy) = monitor_work_center(work);
        let dpi = dpi_for_point(wcx, wcy).max(96.0);

        let (style, ex_style, z_insert, (wx, wy, ww, wh)) = match next_mode {
            PanelMode::Popover => (
                (WS_POPUP | WS_CLIPCHILDREN).0 as i32,
                (WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0 as i32,
                HWND_TOPMOST,
                popover_rect_near_tray(cursor, work, monitor, dpi, POPOVER_W_DIP, POPOVER_H_DIP),
            ),
            PanelMode::Expanded => (
                (WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN).0 as i32,
                WS_EX_APPWINDOW.0 as i32,
                HWND_NOTOPMOST,
                centered_window_rect_for_work(work, dpi),
            ),
        };

        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = SetWindowLongW(self.hwnd, GWL_STYLE, style);
            let _ = SetWindowLongW(self.hwnd, GWL_EXSTYLE, ex_style);
            self.sync_dwm_frame();
            let _ = SetWindowPos(
                self.hwnd,
                z_insert,
                wx,
                wy,
                ww,
                wh,
                SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.popover_activated_once = next_mode == PanelMode::Popover;
        self.popover_opened_at = Instant::now();
        self.suppress_deactivate_dismiss = false;
        self.invalidate();
    }

    fn reclassify_live_segment_in_memory(snap: &mut DashboardSnapshot) {
        let engine = RuleEngine::from_config(snap.rules.clone());
        if let Some(live) = &mut snap.live {
            if let Some(seg) = &mut live.current_segment {
                let res = engine.classify(seg);
                seg.cat = Some(res.category);
                if res.project.is_some() {
                    seg.proj = res.project;
                }
            }
        }
    }

    fn reload_date(&mut self, date: NaiveDate, include_rhythm: bool) {
        let today = if self.is_demo {
            default_demo_date()
        } else {
            Local::now().date_naive()
        };
        let clamped = if date > today { today } else { date };
        self.current_date = clamped;
        let theme = self.view.theme_mode;
        let privacy = self.view.privacy_mode;
        if self.is_demo {
            let edited_rules = self.snapshot.rules.clone();
            let edited_collector = self.snapshot.config.collector.clone();
            let edited_capsule = self.snapshot.config.capsule.clone();
            let mut snap = if !edited_rules.rules.is_empty() || !edited_rules.projects.is_empty() {
                build_demo_snapshot_with_rules(clamped, theme, privacy, edited_rules)
            } else {
                build_demo_snapshot(clamped, theme, privacy)
            };
            snap.config.collector = edited_collector;
            snap.config.capsule = edited_capsule;
            Self::reclassify_live_segment_in_memory(&mut snap);
            self.snapshot = snap;
        } else {
            let prev_rhythm = if include_rhythm {
                None
            } else {
                Some(self.snapshot.rhythm.clone())
            };
            let mut snap = self.store.load_dashboard_snapshot(clamped, include_rhythm);
            if let Some(r) = prev_rhythm {
                snap.rhythm = r;
            }
            snap.config.theme = theme;
            snap.config.privacy_mode = privacy;
            snap.config.autostart = is_autostart_enabled();
            Self::reclassify_live_segment_in_memory(&mut snap);
            self.snapshot = snap;
        }
        self.invalidate();
    }

    fn persist_config_and_sync(&mut self) {
        self.snapshot.config.theme = self.view.theme_mode;
        self.snapshot.config.privacy_mode = self.view.privacy_mode;
        if !self.is_demo && !self.self_test {
            self.snapshot.config.autostart = is_autostart_enabled();
            let _ = self.store.save_config(&self.snapshot.config);
            broadcast_config_sync(self.hwnd);
        }
    }

    fn run_live_search(&mut self) {
        let q = self.view.ui.search_query.trim().to_string();
        if q.is_empty() {
            self.view.ui.search_hits.clear();
            self.view.ui.search_scroll = 0.0;
            return;
        }
        let days = self.view.ui.search_days;
        let privacy = self.view.privacy_mode;
        let hits = if self.is_demo {
            search_demo_history(
                &q,
                default_demo_date(),
                days,
                &self.snapshot.rules,
                privacy,
            )
        } else {
            self.store
                .search_history(&q, days, &self.snapshot.rules, privacy)
        };
        self.view.ui.search_hits = hits;
        self.view.ui.search_scroll = 0.0;
    }

    fn handle_privacy_mode_changed(&mut self) {
        apply_privacy_transition_to_ui(&mut self.view.ui, self.view.privacy_mode);
        if self.view.ui.search_open && !self.view.ui.search_query.trim().is_empty() {
            self.run_live_search();
        }
    }

    fn build_rule_edit_sync_request(&self, dpi: f32) -> Option<RuleEditSyncRequest> {
        if self.self_test {
            return None;
        }
        let (kind, edit_rect) = match self.view.ui.active_inline_edit() {
            Some((k, r)) => (Some(k), Some((r.left, r.top, r.right, r.bottom))),
            None => (None, None),
        };
        Some(RuleEditSyncRequest {
            parent: self.hwnd,
            dpi,
            light: self.view.theme_mode.is_light(),
            rect_dip: edit_rect,
            text: self.view.ui.active_inline_text().to_string(),
            kind,
        })
    }

    fn paint_now(&mut self) -> Option<RuleEditSyncRequest> {
        let dpi = self.dpi();

        if self.surface.is_none() {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut rc);
            }
            let w = (rc.right - rc.left).max(1);
            let h = (rc.bottom - rc.top).max(1);
            self.surface = WindowSurface::new(&self.factories, self.hwnd, w, h, dpi).ok();
        }

        let Some(mut surf) = self.surface.take() else {
            return None;
        };
        let _ = self.view.render_to_hwnd(
            &self.factories,
            &self.fonts,
            &mut surf,
            self.hwnd,
            dpi,
            &self.snapshot,
        );
        self.surface = Some(surf);
        self.build_rule_edit_sync_request(dpi)
    }

    fn handle_action(
        &mut self,
        action: PanelAction,
        ui_set_toast: bool,
    ) -> Option<PendingSaveDialog> {
        match action {
            PanelAction::None => {}
            PanelAction::Redraw => self.invalidate(),
            PanelAction::NavigatePrevDay => {
                if let Some(prev) = self.current_date.checked_sub_days(Days::new(1)) {
                    self.reload_date(prev, false);
                }
            }
            PanelAction::NavigateNextDay => {
                if let Some(next) = self.current_date.checked_add_days(Days::new(1)) {
                    self.reload_date(next, false);
                }
            }
            PanelAction::JumpToday => {
                let today = if self.is_demo {
                    default_demo_date()
                } else {
                    Local::now().date_naive()
                };
                self.reload_date(today, false);
            }
            PanelAction::JumpToDate(date_str) => {
                if let Ok(d) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d") {
                    self.view.set_tab(DashboardTab::Today);
                    self.reload_date(d, false);
                }
            }
            PanelAction::ToggleTheme => {
                // `PanelView` already flipped `self.view.theme_mode` before returning this action.
                self.sync_dwm_frame();
                self.persist_config_and_sync();
                let name = if self.view.theme_mode.is_light() {
                    "已切换至浅色纸感主题"
                } else {
                    "已切换至深色工作室主题"
                };
                self.show_toast(name);
            }
            PanelAction::TogglePrivacy => {
                // `PanelView::toggle_privacy_action()` already flipped `privacy_mode` & set styled toast.
                self.persist_config_and_sync();
                self.handle_privacy_mode_changed();
                self.arm_toast_timer();
                self.invalidate();
            }
            PanelAction::RefreshData => {
                if !self.is_demo && !self.self_test {
                    let _ = request_daemon_flush_live();
                }
                self.reload_date(self.current_date, true);
                self.show_toast("已刷新本地轨迹数据");
            }
            PanelAction::CopyMarkdown(md) => {
                let payload = if md.is_empty() {
                    let mut r = Redactor::new(self.view.privacy_mode, self.snapshot.config.language);
                    generate_markdown_report(
                        &self.snapshot.day,
                        &self.snapshot.rhythm,
                        ReportScope::Daily,
                        ReportVerbosity::Compact,
                        &mut r,
                        self.snapshot.config.language,
                    )
                } else {
                    md
                };
                if copy_text_to_clipboard(&payload) {
                    self.show_toast("✓ 已复制 Markdown 日报到剪贴板");
                } else {
                    self.show_toast("复制失败：无法访问系统剪贴板");
                }
            }
            PanelAction::SaveMarkdown(md) => {
                return Some(PendingSaveDialog::Markdown {
                    owner: self.hwnd,
                    default_name: format!("daydial-report-{}.md", self.snapshot.date),
                    content: md,
                });
            }
            PanelAction::ExportCardPng { scope, theme } => {
                return Some(PendingSaveDialog::CardPng {
                    owner: self.hwnd,
                    default_name: format!("daydial-card-{}.png", self.snapshot.date),
                    scope,
                    theme,
                });
            }
            PanelAction::ExportCardSvg { scope, theme } => {
                let mut card = build_focus_card_data_with_rules(
                    &self.snapshot.day,
                    &self.snapshot.rhythm,
                    &self.snapshot.rules,
                    scope,
                    self.view.privacy_mode,
                );
                if self.view.privacy_mode {
                    let mut r = Redactor::new(true, self.snapshot.config.language);
                    card = r.redact_focus_card(&card);
                }
                let svg = render_focus_card_svg(&card, theme);
                return Some(PendingSaveDialog::CardSvg {
                    owner: self.hwnd,
                    default_name: format!("daydial-card-{}.svg", self.snapshot.date),
                    content: svg,
                });
            }
            PanelAction::ExportDayJson => {
                let mut r = Redactor::new(self.view.privacy_mode, self.snapshot.config.language);
                let json = export_day_json(&self.snapshot.day, &mut r);
                return Some(PendingSaveDialog::DayJson {
                    owner: self.hwnd,
                    default_name: format!("daydial-{}.json", self.snapshot.date),
                    content: json,
                });
            }
            PanelAction::SaveConfig(cfg) => {
                let prev_uia = self.snapshot.config.collector.enable_browser_uia;
                let prev_afk = self.snapshot.config.collector.idle_timeout_secs;
                let prev_titles = self.snapshot.config.collector.record_window_titles;
                let prev_goal = self.snapshot.config.collector.daily_deep_goal_secs;
                let prev_cap_vis = self.snapshot.config.capsule.visible;
                let prev_cap_mode = self.snapshot.config.capsule.display_mode;
                let prev_distract = self.snapshot.config.capsule.auto_surface_distraction_mins;
                let prev_stretch = self.snapshot.config.capsule.auto_surface_stretch_mins;
                let prev_temp = self.snapshot.config.capsule.auto_surface_temp_states;
                let prev_privacy = self.view.privacy_mode;
                self.snapshot.config = cfg;
                self.view.theme_mode = self.snapshot.config.theme;
                self.view.privacy_mode = self.snapshot.config.privacy_mode;
                if prev_privacy != self.view.privacy_mode {
                    self.handle_privacy_mode_changed();
                }
                self.sync_dwm_frame();
                self.persist_config_and_sync();
                if self.snapshot.config.collector.daily_deep_goal_secs != prev_goal {
                    self.reload_date(self.current_date, true);
                    let hrs = (self.snapshot.config.collector.daily_deep_goal_secs / 3600).max(1);
                    self.show_toast(format!("已将每日深度目标调整为 {hrs} 小时"));
                } else if self.snapshot.config.capsule.visible != prev_cap_vis {
                    if self.snapshot.config.capsule.visible {
                        self.show_toast("已开启常驻桌面浮条");
                    } else {
                        self.show_toast("已切回仅托盘静默模式（计时与提醒时仍自动露头）");
                    }
                } else if self.snapshot.config.capsule.display_mode != prev_cap_mode {
                    self.show_toast(format!(
                        "常驻浮条已切换为「{}」视角",
                        self.snapshot.config.capsule.display_mode.label_zh()
                    ));
                } else if self.snapshot.config.capsule.auto_surface_distraction_mins != prev_distract {
                    let m = self.snapshot.config.capsule.auto_surface_distraction_mins;
                    if m == 0 {
                        self.show_toast("已关闭分心超时提醒");
                    } else {
                        self.show_toast(format!("分心连续超过 {m} 分钟时将自动露头提醒"));
                    }
                } else if self.snapshot.config.capsule.auto_surface_stretch_mins != prev_stretch {
                    let m = self.snapshot.config.capsule.auto_surface_stretch_mins;
                    if m == 0 {
                        self.show_toast("已关闭久坐用屏提醒");
                    } else {
                        self.show_toast(format!("连续用屏超过 {m} 分钟时将自动提醒休息"));
                    }
                } else if self.snapshot.config.capsule.auto_surface_temp_states != prev_temp {
                    if self.snapshot.config.capsule.auto_surface_temp_states {
                        self.show_toast("已开启暂停与脱敏状态自动露头");
                    } else {
                        self.show_toast("已关闭暂停与脱敏状态自动露头");
                    }
                } else if self.snapshot.config.collector.enable_browser_uia != prev_uia {
                    if self.snapshot.config.collector.enable_browser_uia {
                        self.show_toast("已开启浏览器地址栏域名读取（仅主机名，立即生效）");
                    } else {
                        self.show_toast("已关闭浏览器地址栏域名读取");
                    }
                } else if self.snapshot.config.collector.record_window_titles != prev_titles {
                    if self.snapshot.config.collector.record_window_titles {
                        self.show_toast("已开启窗口标题记录");
                    } else {
                        self.show_toast("已关闭原始窗口标题落盘（仍保留本地规则识别）");
                    }
                } else if self.snapshot.config.collector.idle_timeout_secs != prev_afk {
                    let mins = (self.snapshot.config.collector.idle_timeout_secs / 60).max(1);
                    self.show_toast(format!("已保存离开判定阈值（{mins} 分钟）"));
                } else if ui_set_toast {
                    self.arm_toast_timer();
                    self.invalidate();
                } else {
                    self.show_toast("配置已保存");
                }
            }
            PanelAction::StartFocusTimer(mins) => {
                if self.is_demo {
                    self.show_toast(format!("演示模式预览：正式运行时将唤出 {mins} 分钟专注浮条"));
                } else if send_daemon_focus_timer(mins, false) {
                    self.show_toast(format!("已开启 {mins} 分钟专注倒计时浮条"));
                } else {
                    self.show_toast("未检测到后台守护进程，请先运行 daydial.exe");
                }
            }
            PanelAction::SearchQuery { query, days } => {
                self.view.ui.search_query = query;
                self.view.ui.search_days = days;
                self.run_live_search();
                self.invalidate();
            }
            PanelAction::AddOfflineActivity {
                date,
                start_unix,
                end_unix,
                title,
                category,
                category_id,
                project,
            } => {
                if self.is_demo || self.self_test {
                    self.show_toast("演示模式：已预览离线活动补录（未写入磁盘）");
                } else if let Ok(d) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    let now_ts = Local::now().timestamp();
                    let ann = DayAnnotation::OfflineActivity {
                        v: 1,
                        id: format!("off-{now_ts}-{start_unix}"),
                        s: start_unix,
                        e: end_unix,
                        title,
                        category,
                        category_id,
                        project,
                        note: None,
                        created_at: now_ts,
                    };
                    if self.store.append_day_annotation(d, &ann).is_ok() {
                        let _ = notify_daemon_rules_changed();
                        self.reload_date(self.current_date, true);
                        self.show_toast("已补录离线活动（原采集日志保持只读）");
                    } else {
                        self.show_toast("保存离线补录失败，请检查数据目录权限");
                    }
                }
            }
            PanelAction::SaveSegmentOverride {
                date,
                start_unix,
                end_unix,
                category,
                category_id,
                note,
            } => {
                if self.is_demo || self.self_test {
                    self.show_toast("演示模式：已预览单段覆写/备注（未写入磁盘）");
                } else if let Ok(d) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    let now_ts = Local::now().timestamp();
                    let cleared_note = note.as_deref().is_some_and(|n| n.trim().is_empty());
                    let has_note = note.is_some();
                    let ann = DayAnnotation::SegmentOverride {
                        v: 1,
                        s: start_unix,
                        e: end_unix,
                        category,
                        category_id,
                        project: None,
                        note,
                        updated_at: now_ts,
                    };
                    if self.store.append_day_annotation(d, &ann).is_ok() {
                        let _ = notify_daemon_rules_changed();
                        self.reload_date(self.current_date, true);
                        if ui_set_toast && self.view.toast_text.is_some() {
                            self.arm_toast_timer();
                            self.invalidate();
                        } else if cleared_note {
                            self.show_toast("已清除该时段备注");
                        } else if has_note {
                            self.show_toast("已保存该时段备注");
                        } else {
                            self.show_toast("已更新该时段分类");
                        }
                    } else {
                        self.show_toast("保存时段覆写失败，请检查数据目录权限");
                    }
                }
            }
            PanelAction::ShowToast(msg) => {
                self.show_toast(msg);
            }
            PanelAction::SaveRules(rules) => {
                let prev_cats = self.snapshot.rules.categories.clone();
                let inferred_toast = if !ui_set_toast {
                    if rules.categories.len() > prev_cats.len() {
                        rules
                            .categories
                            .iter()
                            .find(|c| !prev_cats.iter().any(|p| p.id == c.id))
                            .map(|c| format!("已创建自定义分类「{}」并实时重算", c.name))
                            .unwrap_or_else(|| "已创建自定义分类并实时重算".to_string())
                    } else if rules.categories.len() < prev_cats.len() {
                        "已删除自定义分类并实时重算".to_string()
                    } else if rules.categories != prev_cats {
                        "已更新分类配置并实时重算".to_string()
                    } else {
                        "已保存规则并实时重算".to_string()
                    }
                } else {
                    String::new()
                };
                self.snapshot.rules = rules;
                let mut save_ok = true;
                if !self.is_demo && !self.self_test {
                    save_ok = self.store.save_rules(&self.snapshot.rules).is_ok();
                    if save_ok {
                        let _ = notify_daemon_rules_changed();
                    }
                }
                self.reload_date(self.current_date, true);
                let has_live_ui_toast = ui_set_toast
                    && self.view.toast_text.is_some()
                    && self
                        .view
                        .ui
                        .toast_until
                        .is_none_or(|u| u > Instant::now());
                if !save_ok {
                    self.show_toast("保存规则文件失败，请检查数据目录权限");
                } else if has_live_ui_toast {
                    self.arm_toast_timer();
                    self.invalidate();
                } else {
                    self.show_toast(inferred_toast);
                }
            }
            PanelAction::OpenDataDir => {
                let _ = self.store.ensure_dirs();
                open_folder_in_explorer(&self.store.dir().root);
            }
            PanelAction::OpenGithubRepo => {
                if !open_external_url(GITHUB_REPO_URL) {
                    self.show_toast("无法打开浏览器，请手动访问 github.com/Yanagi42/daydial");
                }
            }
            PanelAction::OpenGithubIssues => {
                if !open_external_url(GITHUB_ISSUES_URL) {
                    self.show_toast("无法打开浏览器，请手动访问 github.com/Yanagi42/daydial/issues");
                }
            }
            PanelAction::ToggleAutostart => {
                if self.is_demo || self.self_test {
                    let next = !self.snapshot.config.autostart;
                    self.snapshot.config.autostart = next;
                    self.show_toast(if next {
                        "演示模式：已切换自启预览（未写入注册表）"
                    } else {
                        "演示模式：已关闭自启预览（未写入注册表）"
                    });
                } else if is_packaged_msix() {
                    if open_external_url(WINDOWS_STARTUP_APPS_URI) {
                        self.show_toast("商店版请在 Windows「启动应用」中管理开机自启");
                    } else {
                        self.show_toast("请前往 Windows 设置 → 应用 → 启动 中开启 DayDial");
                    }
                } else {
                    let next = !is_autostart_enabled();
                    if set_autostart_enabled(next) {
                        self.snapshot.config.autostart = next;
                        self.persist_config_and_sync();
                        if next {
                            self.show_toast("已开启开机自启");
                        } else {
                            self.show_toast("已关闭开机自启");
                        }
                    } else {
                        self.show_toast("无法更新开机自启设置");
                    }
                }
            }
            PanelAction::SwitchToDemo | PanelAction::OpenDemo => {
                self.is_demo = true;
                self.snapshot.rules = Default::default();
                self.reload_date(default_demo_date(), true);
                self.show_toast("已载入 20 周演示数据（零写入）");
            }
            PanelAction::ExpandToFull(tab) => {
                self.transition_mode(PanelMode::Expanded, Some(tab));
                if self.view.ui.search_open && !self.view.ui.search_query.trim().is_empty() {
                    self.run_live_search();
                    self.invalidate();
                }
            }
            PanelAction::CollapseToPopover => {
                self.transition_mode(PanelMode::Popover, Some(DashboardTab::Today));
            }
            PanelAction::ClosePanel => unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    self.hwnd,
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            },
        }
        None
    }
}

fn centered_window_rect_for_work(work: RECT, dpi: f32) -> (i32, i32, i32, i32) {
    let scale = (dpi / 96.0).max(1.0);
    let avail_w = (work.right - work.left).max(640);
    let avail_h = (work.bottom - work.top).max(480);
    let ww = ((DEFAULT_W_DIP * scale).round() as i32).min((avail_w as f32 * 0.92) as i32);
    let wh = ((DEFAULT_H_DIP * scale).round() as i32).min((avail_h as f32 * 0.90) as i32);
    let wx = work.left + (avail_w - ww) / 2;
    let wy = work.top + (avail_h - wh) / 2;
    (wx, wy, ww, wh)
}

unsafe extern "system" fn panel_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETMINMAXINFO => {
            if lparam.0 != 0 {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                let scale = window_dpi_scale(hwnd).max(1.0);
                let is_popover = with_panel(|p| p.view.mode == PanelMode::Popover).unwrap_or(false);
                if is_popover {
                    mmi.ptMinTrackSize.x = (360.0 * scale).round() as i32;
                    mmi.ptMinTrackSize.y = (420.0 * scale).round() as i32;
                } else {
                    mmi.ptMinTrackSize.x = (MIN_W_DIP * scale).round() as i32;
                    mmi.ptMinTrackSize.y = (MIN_H_DIP * scale).round() as i32;
                }
            }
            LRESULT(0)
        }
        WM_SIZE => {
            with_panel(|p| p.invalidate());
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if lparam.0 != 0 {
                let suggested = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            with_panel(|p| p.invalidate());
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            if let Some((dpi, light)) = with_panel(|p| (p.dpi(), p.view.theme_mode.is_light())) {
                if let Some((bg, fg, brush)) = with_rule_edit(|ed| {
                    ed.ensure_style(dpi, light);
                    let (bg, fg) = RuleEditControl::colors(light);
                    (bg, fg, ed.bg_brush)
                }) {
                    let _ = SetTextColor(hdc, fg);
                    let _ = SetBkColor(hdc, bg);
                    return LRESULT(brush.0 as isize);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if id == IDC_RULE_EDIT && code == EN_CHANGE {
                let updated = with_rule_edit(|ed| {
                    if ed.suppress_change {
                        None
                    } else {
                        Some(ed.read_text())
                    }
                })
                .flatten();
                if let Some(text) = updated {
                    with_panel(|p| {
                        p.view.ui.set_active_inline_text(text);
                        if p.view.ui.search_open {
                            p.run_live_search();
                            p.invalidate();
                        }
                    });
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let sync_req = with_panel(|p| p.paint_now()).flatten();
            let _ = EndPaint(hwnd, &ps);
            if let Some(req) = sync_req {
                sync_native_edit_control(req);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) == 1 {
                // HTCLIENT: reflect interactive hover hit-test cleanly with IDC_HAND vs IDC_ARROW
                let cur = with_panel(|p| {
                    if p.view.cursor_is_hand() {
                        p.cursor_hand
                    } else {
                        p.cursor_arrow
                    }
                });
                if let Some(c) = cur {
                    if !c.0.is_null() {
                        let _ = SetCursor(c);
                        return LRESULT(1);
                    }
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            with_panel(|p| {
                if !p.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    p.tracking_mouse = true;
                }
                let scale = (p.dpi() / 96.0).max(1.0);
                if p.view.on_mouse_move(x_px / scale, y_px / scale, &p.snapshot) {
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_panel(|p| {
                p.tracking_mouse = false;
                if p.view.on_mouse_leave() {
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (captured, pending) = with_panel(|p| {
                let scale = (p.dpi() / 96.0).max(1.0);
                let x_dip = x_px / scale;
                let y_dip = y_px / scale;
                if p.view.on_mouse_down(x_dip, y_dip) {
                    p.ribbon_captured = true;
                    p.invalidate();
                    return (true, None);
                }
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_click(x_dip, y_dip, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                (false, p.handle_action(act, ui_set_toast))
            })
            .unwrap_or((false, None));
            if captured {
                let _ = SetCapture(hwnd);
            } else if let Some(dialog) = pending {
                run_pending_save_dialog(dialog);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let (was_captured, pending) = with_panel(|p| {
                if !p.ribbon_captured {
                    return (false, None);
                }
                p.ribbon_captured = false;
                let scale = (p.dpi() / 96.0).max(1.0);
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_mouse_up(x_px / scale, y_px / scale, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                (true, p.handle_action(act, ui_set_toast))
            })
            .unwrap_or((false, None));
            if was_captured {
                let _ = ReleaseCapture();
            }
            if let Some(dialog) = pending {
                run_pending_save_dialog(dialog);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_panel(|p| {
                if p.ribbon_captured || p.view.ui.timeline_dragging {
                    p.ribbon_captured = false;
                    p.view.ui.timeline_dragging = false;
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            with_panel(|p| {
                if p.view.on_wheel(delta) {
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let (pending, needs_edit_sync) = with_panel(|p| {
                let was_edit = p.view.ui.active_text_editor_open();
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_key_down(vk, ctrl, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                let dialog = p.handle_action(act, ui_set_toast);
                let now_edit = p.view.ui.active_text_editor_open();
                (dialog, was_edit != now_edit || p.view.ui.search_open)
            })
            .unwrap_or((None, false));
            if needs_edit_sync {
                // SAFETY: `hwnd` is the live panel window; invoked strictly outside `PANEL`
                // borrow so synchronous `WM_PAINT` -> `sync_native_edit_control` immediately
                // shows/focuses (e.g. Popover Ctrl+F -> Expanded) or hides the native `EDIT`.
                let _ = UpdateWindow(hwnd);
            }
            if let Some(dialog) = pending {
                run_pending_save_dialog(dialog);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active_state = (wparam.0 & 0xFFFF) as u16;
            if active_state != 0 {
                with_panel(|p| {
                    p.popover_activated_once = true;
                    if p.suppress_initial_activate {
                        p.suppress_initial_activate = false;
                    } else if !p.is_demo && !p.self_test && p.current_date == Local::now().date_naive() {
                        p.reload_date(p.current_date, false);
                    }
                });
            } else {
                let should_dismiss = with_panel(|p| {
                    p.view.mode == PanelMode::Popover
                        && p.popover_activated_once
                        && p.popover_opened_at.elapsed() >= Duration::from_millis(350)
                        && !p.self_test
                        && !p.suppress_deactivate_dismiss
                })
                .unwrap_or(false);
                if should_dismiss {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        hwnd,
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TOAST_CLEAR {
                let _ = KillTimer(hwnd, TIMER_TOAST_CLEAR);
                with_panel(|p| {
                    if p.toast_until.is_some_and(|t| Instant::now() >= t) {
                        p.toast_until = None;
                        p.view.toast_text = None;
                        p.invalidate();
                    }
                });
            } else if wparam.0 == TIMER_LIVE_REFRESH {
                with_panel(|p| {
                    if !p.is_demo && p.current_date == Local::now().date_naive() {
                        p.reload_date(p.current_date, false);
                    }
                });
            }
            LRESULT(0)
        }
        WM_APP_SYNC_CONFIG => {
            let (sync_req, privacy_changed) = with_panel(|p| {
                if !p.is_demo {
                    let prev_privacy = p.view.privacy_mode;
                    let mut cfg = p.store.load_config();
                    cfg.autostart = is_autostart_enabled();
                    p.view.theme_mode = cfg.theme;
                    p.view.privacy_mode = cfg.privacy_mode;
                    p.snapshot.config = cfg;
                    let changed = prev_privacy != p.view.privacy_mode;
                    if changed {
                        p.handle_privacy_mode_changed();
                    }
                    p.sync_dwm_frame();
                    p.invalidate();
                    let req = if changed {
                        p.build_rule_edit_sync_request(p.dpi())
                    } else {
                        None
                    };
                    return (req, changed);
                }
                (None, false)
            })
            .unwrap_or((None, false));
            if let Some(req) = sync_req {
                sync_native_edit_control(req);
            }
            if privacy_changed {
                // SAFETY: `hwnd` is the live panel window; called strictly outside `PANEL` borrow
                // so immediate `WM_PAINT` refreshes the redacted D2D frame and search hits.
                let _ = UpdateWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_DATA_UPDATED => {
            with_panel(|p| {
                if !p.is_demo && p.current_date == Local::now().date_naive() {
                    p.reload_date(p.current_date, false);
                }
            });
            LRESULT(0)
        }
        WM_APP_ACTIVATE_INSTANCE => {
            let tab = DashboardTab::from_u8(wparam.0 as u8);
            let force_expanded = lparam.0 != 0;
            with_panel(|p| {
                if force_expanded && p.view.mode == PanelMode::Popover {
                    p.transition_mode(PanelMode::Expanded, Some(tab));
                } else {
                    p.view.set_tab(tab);
                    p.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_APP_OPEN_OFFLINE_LOG => {
            let span = if wparam.0 != 0 && lparam.0 > (wparam.0 as isize) {
                Some((wparam.0 as i64, lparam.0 as i64))
            } else {
                None
            };
            with_panel(|p| {
                if p.view.mode == PanelMode::Popover {
                    p.transition_mode(PanelMode::Expanded, Some(DashboardTab::Today));
                } else {
                    p.view.set_tab(DashboardTab::Today);
                }
                p.view.ui.period_scope = PeriodScope::Day;
                let target_date = resolve_offline_log_target_date(
                    span,
                    p.is_demo,
                    default_demo_date(),
                    Local::now().date_naive(),
                );
                if p.current_date != target_date {
                    p.reload_date(target_date, false);
                }
                panel_today::open_offline_log_sheet(&p.snapshot, &mut p.view.ui, span);
                p.invalidate();
            });
            // SAFETY: `hwnd` is the live panel window; called strictly outside `PANEL` borrow
            // so `WM_PAINT` computes `offline_log_edit_rect` and shows/focuses the native `EDIT`.
            let _ = UpdateWindow(hwnd);
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            // Never block OS shutdown or Microsoft Store silent updates; panel edits are already
            // persisted immediately on commit and daemon owns activity buffering.
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                let is_self_test = with_panel(|p| p.self_test).unwrap_or(false);
                if !is_self_test {
                    let _ = notify_daemon_panel_state(false);
                }
                // SAFETY:
                // Operation: Win32 `DestroyWindow(hwnd)` inside `WM_ENDSESSION`.
                // Contract (Win32 `DestroyWindow`): `hwnd` must be a live window created on the
                // calling thread; `DestroyWindow` synchronously dispatches `WM_DESTROY`.
                // Premises: `hwnd` is the live panel window passed into `panel_wndproc` by Win32,
                // and no `PANEL` or `RULE_EDIT` `RefCell` borrow is active at this program point.
                // Still holds: `with_panel` above released its borrow before returning.
                // Postcondition: runs `WM_DESTROY` to stop timers and post `WM_QUIT`, letting the
                // `--panel` subprocess exit cleanly during shutdown or Store silent update.
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let is_self_test = with_panel(|p| p.self_test).unwrap_or(false);
            if !is_self_test {
                let _ = notify_daemon_panel_state(false);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_LIVE_REFRESH);
            let _ = KillTimer(hwnd, TIMER_TOAST_CLEAR);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_panel(opts: &AppOptions) -> i32 {
    run_panel_internal(opts, false)
}

/// Invoked as an out-of-process child by `--self-test` to measure honest cold/warm open latency,
/// render all 4 views × dual themes × privacy mode, report peak Private Bytes, and exit cleanly.
pub fn run_panel_self_test(opts: &AppOptions) -> i32 {
    run_panel_internal(opts, true)
}

fn run_panel_internal(opts: &AppOptions, self_test: bool) -> i32 {
    enable_dpi_awareness();

    let _guard = if !self_test {
        match acquire_panel_guard(opts.allow_multiple) {
            Ok(g) => g,
            Err(()) => {
                let _ = activate_existing_panel(opts.tab);
                return 0;
            }
        }
    } else {
        None
    };

    let dir = DataDir::resolve(opts.data_dir.clone(), opts.portable);
    let store_bg = DataStore::new(dir.clone());
    let demo = opts.demo;
    let opt_date = opts.date;
    let opt_theme = opts.theme;
    let opt_privacy = opts.privacy;
    let opt_offline_log = opts.offline_log;
    let opt_offline_span = opts.offline_span;

    // Overlapped cold start:
    // - Background thread: load snapshot (pure CPU/disk first to avoid loader-lock contention)
    //   then initialize agile DirectWrite (`DWRITE_FACTORY_TYPE_SHARED`) + prewarm `DashFonts`.
    // - UI thread: immediately create Win32 HWND + `ID2D1Factory` + software `WindowSurface`
    //   (~40 ms WARP setup), hiding both snapshot loading and DirectWrite/font init behind it.
    let load_thread = std::thread::spawn(move || {
        let read_only = demo || self_test;
        let autostart_now = if read_only { false } else { is_autostart_enabled() };
        let cfg = if read_only {
            store_bg.load_config()
        } else {
            store_bg.load_config_synced(autostart_now)
        };
        let theme = opt_theme.unwrap_or(cfg.theme);
        let privacy = opt_privacy.unwrap_or(cfg.privacy_mode);
        let date = opt_date.unwrap_or_else(|| {
            let today = Local::now().date_naive();
            if opt_offline_log {
                resolve_offline_log_target_date(opt_offline_span, demo, default_demo_date(), today)
            } else if demo {
                default_demo_date()
            } else {
                today
            }
        });
        let snap = if demo {
            build_demo_snapshot(date, theme, privacy)
        } else {
            let mut s = store_bg.load_dashboard_snapshot(date, true);
            s.config.theme = theme;
            s.config.privacy_mode = privacy;
            s.config.autostart = autostart_now;
            s
        };
        let dwrite_init = init_dwrite_and_fonts_bg();
        (date, snap, dwrite_init)
    });

    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    let initial_popover = opts.popover && !self_test && !opts.offline_log;
    let cursor_pos = get_cursor_pos();
    let (used_cursor, target_monitor, target_work) = if let Some((cx, cy)) = cursor_pos {
        let (m, w) = monitor_and_work_for_point(cx, cy);
        (true, m, w)
    } else {
        let w = get_work_area(0);
        (false, w, w)
    };
    let (twcx, twcy) = monitor_work_center(target_work);
    let target_dpi = dpi_for_point(twcx, twcy).max(96.0);
    let target_dpi_u32 = target_dpi.round() as u32;

    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            if com_ok {
                CoUninitialize();
            }
            return 1;
        };
        let big_w = GetSystemMetricsForDpi(SM_CXICON, target_dpi_u32).max(32);
        let big_h = GetSystemMetricsForDpi(SM_CYICON, target_dpi_u32).max(32);
        let sm_w = GetSystemMetricsForDpi(SM_CXSMICON, target_dpi_u32).max(16);
        let sm_h = GetSystemMetricsForDpi(SM_CYSMICON, target_dpi_u32).max(16);
        let icon_big = load_res_icon(RES_ICON_ACTIVE, big_w, big_h);
        let icon_sm = {
            let s = load_res_icon(RES_ICON_ACTIVE, sm_w, sm_h);
            if s.0.is_null() { icon_big } else { s }
        };
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let hand = LoadCursorW(None, IDC_HAND).unwrap_or(arrow);

        let cls = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(panel_wndproc),
            hInstance: hinst.into(),
            hIcon: icon_big,
            hIconSm: icon_sm,
            hCursor: arrow,
            lpszClassName: CLASS_PANEL,
            ..Default::default()
        };
        RegisterClassExW(&cls);

        let (wx, wy, ww, wh) = if initial_popover {
            popover_rect_near_tray(
                cursor_pos,
                target_work,
                target_monitor,
                target_dpi,
                POPOVER_W_DIP,
                POPOVER_H_DIP,
            )
        } else {
            centered_window_rect_for_work(target_work, target_dpi)
        };
        let (win_ex_style, win_style) = if initial_popover {
            (
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                WS_POPUP | WS_CLIPCHILDREN,
            )
        } else {
            (
                WINDOW_EX_STYLE::default(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            )
        };
        let title = if demo {
            w!("DayDial — Focus Chronometer (Demo)")
        } else {
            w!("DayDial")
        };
        let Ok(hwnd) = CreateWindowExW(
            win_ex_style,
            CLASS_PANEL,
            title,
            win_style,
            wx,
            wy,
            ww,
            wh,
            None,
            None,
            hinst,
            None,
        ) else {
            if !icon_big.0.is_null() {
                let _ = DestroyIcon(icon_big);
            }
            if !icon_sm.0.is_null() && icon_sm != icon_big {
                let _ = DestroyIcon(icon_sm);
            }
            if com_ok {
                CoUninitialize();
            }
            return 1;
        };

        let mut frame_theme_applied = None;
        if let Some(t) = opt_theme {
            let th = theme_for(t);
            if initial_popover {
                apply_win11_popover_frame(hwnd, th.is_dark);
            } else {
                apply_win11_frame(hwnd, th.is_dark, th.caption_colorref);
            }
            frame_theme_applied = Some(t);
        }

        // Kick off Direct2D + software render target creation immediately while `load_thread`
        // finishes snapshot loading & DirectWrite font initialization on another core.
        let Ok(d2d) = create_d2d_factory() else {
            let _ = DestroyWindow(hwnd);
            if !icon_big.0.is_null() {
                let _ = DestroyIcon(icon_big);
            }
            if !icon_sm.0.is_null() && icon_sm != icon_big {
                let _ = DestroyIcon(icon_sm);
            }
            if com_ok {
                CoUninitialize();
            }
            return 1;
        };

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        let init_dpi = (window_dpi_scale(hwnd) * 96.0).max(96.0);
        let mut surface = WindowSurface::new_from_d2d(&d2d, hwnd, cw, ch, init_dpi).ok();

        let (current_date, snapshot, dwrite_res) = load_thread.join().unwrap_or_else(|_| {
            let d = default_demo_date();
            (
                d,
                build_demo_snapshot(d, ThemeMode::Paper, false),
                init_dwrite_and_fonts_bg(),
            )
        });

        let Ok(dwrite_init) = dwrite_res else {
            surface.take();
            let _ = DestroyWindow(hwnd);
            if !icon_big.0.is_null() {
                let _ = DestroyIcon(icon_big);
            }
            if !icon_sm.0.is_null() && icon_sm != icon_big {
                let _ = DestroyIcon(icon_sm);
            }
            if com_ok {
                CoUninitialize();
            }
            return 1;
        };
        let (factories, fonts) = D2DFactories::from_d2d_and_dwrite_init(d2d, dwrite_init);

        // If cursor position was unavailable, honor saved monitor preference before showing.
        if !used_cursor && !initial_popover && snapshot.config.capsule.monitor_index != 0 {
            let mon_work = get_work_area(snapshot.config.capsule.monitor_index);
            let (mcx, mcy) = monitor_work_center(mon_work);
            let mdpi = dpi_for_point(mcx, mcy).max(96.0);
            let (mx, my, mw, mh) = centered_window_rect_for_work(mon_work, mdpi);
            let _ = SetWindowPos(hwnd, None, mx, my, mw, mh, SWP_NOZORDER | SWP_NOACTIVATE);
        }

        let init_theme = snapshot.config.theme;
        let init_privacy = snapshot.config.privacy_mode;
        if frame_theme_applied != Some(init_theme) {
            let th = theme_for(init_theme);
            if initial_popover {
                apply_win11_popover_frame(hwnd, th.is_dark);
            } else {
                apply_win11_frame(hwnd, th.is_dark, th.caption_colorref);
            }
        }

        let mut init_view = if initial_popover {
            PanelView::new_popover(init_theme, init_privacy)
        } else {
            PanelView::new(opts.tab, init_theme, init_privacy)
        };
        if opts.offline_log && !self_test {
            init_view.set_tab(DashboardTab::Today);
            panel_today::open_offline_log_sheet(&snapshot, &mut init_view.ui, opts.offline_span);
        }

        let state = PanelHostState {
            hwnd,
            factories,
            fonts,
            surface,
            view: init_view,
            snapshot,
            store: DataStore::new(dir),
            current_date,
            is_demo: demo,
            self_test,
            suppress_initial_activate: !self_test && !demo,
            popover_activated_once: false,
            popover_opened_at: Instant::now(),
            suppress_deactivate_dismiss: false,
            tracking_mouse: false,
            ribbon_captured: false,
            toast_until: None,
            icon_big,
            icon_sm,
            cursor_arrow: arrow,
            cursor_hand: hand,
        };
        PANEL.with(|cell| *cell.borrow_mut() = Some(state));

        let _ = ShowWindow(hwnd, if self_test { SW_SHOWNOACTIVATE } else { SW_SHOW });
        if !self_test {
            let _ = SetForegroundWindow(hwnd);
        }
        let _ = InvalidateRect(hwnd, None, false);
        let _ = UpdateWindow(hwnd);

        if self_test {
            let mut out = std::io::stdout();
            let _ = writeln!(out, "SELF_TEST_PANEL_READY");
            let _ = out.flush();

            let mut views_rendered = 1usize;
            if !opts.self_test_quick {
                with_panel(|p| {
                    for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
                        for privacy in [false, true] {
                            for tab in DashboardTab::ALL {
                                p.view.theme_mode = theme;
                                p.view.privacy_mode = privacy;
                                p.view.set_tab(tab);
                                let _ = p.paint_now();
                                views_rendered += 1;
                            }
                        }
                    }
                });
            }
            let panel_priv_mb = read_self_private_mb();
            let _ = writeln!(
                out,
                "SELF_TEST_PANEL_OK views_rendered={views_rendered} panel_priv_mb={panel_priv_mb:.1}"
            );
            let _ = out.flush();

            let _ = DestroyWindow(hwnd);
            PANEL.with(|cell| *cell.borrow_mut() = None);
            RULE_EDIT.with(|cell| *cell.borrow_mut() = RuleEditControl::default());
            if com_ok {
                CoUninitialize();
            }
            return 0;
        }

        let _ = notify_daemon_panel_state(true);
        if !demo {
            let _ = request_daemon_flush_live();
            let _ = SetTimer(hwnd, TIMER_LIVE_REFRESH, 5_000, None);
        }

        let mut msg = MSG::default();
        // `GetMessageW` returns > 0 for normal messages, 0 for WM_QUIT, and -1 on error.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_KEYDOWN {
                let is_rule_edit =
                    with_rule_edit(|ed| !ed.hwnd.0.is_null() && msg.hwnd == ed.hwnd)
                        .unwrap_or(false);
                if is_rule_edit {
                    let vk = msg.wParam.0 as u16;
                    let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    if ctrl && vk == b'F' as u16 {
                        let needs_paint = with_panel(|p| {
                            let act = p.view.on_key_down(vk, true, &p.snapshot);
                            let _ = p.handle_action(act, false);
                            p.view.ui.search_open
                        })
                        .unwrap_or(false);
                        if needs_paint {
                            let _ = UpdateWindow(hwnd);
                        }
                        continue;
                    }
                    if vk == VK_ESCAPE.0 {
                        with_panel(|p| {
                            p.view.ui.close_inline_editors();
                            let _ = SetFocus(p.hwnd);
                            p.invalidate();
                        });
                        continue;
                    }
                    if vk == VK_RETURN.0 {
                        let latest_text = with_rule_edit(|ed| ed.read_text());
                        let pending = with_panel(|p| {
                            if let Some(text) = latest_text {
                                p.view.ui.set_active_inline_text(text);
                            }
                            let prev_toast = p.view.toast_text.clone();
                            let prev_until = p.view.ui.toast_until;
                            let act = p.view.on_inline_edit_enter(&p.snapshot);
                            if !p.view.ui.active_text_editor_open() {
                                let _ = SetFocus(p.hwnd);
                            }
                            let ui_set_toast = p.view.toast_text.is_some()
                                && (p.view.toast_text != prev_toast
                                    || p.view.ui.toast_until != prev_until);
                            p.handle_action(act, ui_set_toast)
                        })
                        .flatten();
                        if let Some(dialog) = pending {
                            run_pending_save_dialog(dialog);
                        }
                        continue;
                    }
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        PANEL.with(|cell| *cell.borrow_mut() = None);
        RULE_EDIT.with(|cell| *cell.borrow_mut() = RuleEditControl::default());
        if com_ok {
            CoUninitialize();
        }
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use daydial_core::merger::local_day_start_unix;
    use daydial_core::model::SearchHit;
    use daydial_ui::d2d::rect_f;
    use daydial_ui::widgets::{CategoryPickerState, CategoryPickerTarget};

    #[test]
    fn offline_log_target_date_prefers_span_local_date_over_stale_panel_date() {
        let demo_today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let yesterday = NaiveDate::from_ymd_opt(2026, 12, 8).unwrap();

        // Valid today span -> resolves to today even if panel was viewing yesterday
        let s_today = local_day_start_unix(today) + 14 * 3600;
        let e_today = s_today + 1200;
        assert_eq!(
            resolve_offline_log_target_date(Some((s_today, e_today)), false, demo_today, today),
            today
        );

        // Valid span from yesterday (e.g. just after midnight return) -> resolves to yesterday
        let s_yest = local_day_start_unix(yesterday) + 23 * 3600 + 30 * 60;
        let e_yest = s_yest + 1200;
        assert_eq!(
            resolve_offline_log_target_date(Some((s_yest, e_yest)), false, demo_today, today),
            yesterday
        );

        // Missing or invalid (e <= s) span -> defaults to today
        assert_eq!(
            resolve_offline_log_target_date(None, false, demo_today, today),
            today
        );
        assert_eq!(
            resolve_offline_log_target_date(Some((s_today, s_today)), false, demo_today, today),
            today
        );

        // Demo mode always anchors on demo_today
        assert_eq!(
            resolve_offline_log_target_date(Some((s_today, e_today)), true, demo_today, today),
            demo_today
        );
    }

    #[test]
    fn privacy_transition_closes_and_wipes_sensitive_editors_while_keeping_search_open() {
        let dummy_rect = rect_f(10.0, 10.0, 190.0, 22.0);
        let mut ui = PanelUiState::default();
        ui.seg_note_open = true;
        ui.seg_note_label = "10:00–10:30 · Edge · secret.corp".into();
        ui.seg_note_text = "Confidential salary review".into();
        ui.seg_note_edit_rect = Some(dummy_rect);
        ui.seg_note_card_bounds = Some(dummy_rect);
        ui.rule_editor_open = true;
        ui.rule_editor_pattern = "internal.corp.dev".into();
        ui.rule_editor_edit_rect = Some(dummy_rect);
        ui.cat_editor_open = true;
        ui.cat_editor_id = Some("custom_1".into());
        ui.offline_log_open = true;
        ui.offline_log_title = "Board meeting".into();
        ui.offline_log_edit_rect = Some(dummy_rect);
        ui.offline_log_card_bounds = Some(dummy_rect);
        ui.cat_picker = Some(CategoryPickerState {
            target: CategoryPickerTarget::Project("secret-proj".into()),
            anchor: dummy_rect,
            current_cat_id: "engineering".into(),
        });
        ui.search_open = true;
        ui.search_query = "rust".into();
        ui.search_hits.push(SearchHit {
            date: "2026-12-09".into(),
            start_unix: 100,
            end_unix: 400,
            duration_secs: 300,
            app: "Code.exe".into(),
            display_name: "VS Code".into(),
            domain: None,
            project: Some("secret-proj".into()),
            title: "secret.rs".into(),
            note: Some("raw note".into()),
            is_manual: false,
        });

        apply_privacy_transition_to_ui(&mut ui, true);

        assert!(!ui.seg_note_open);
        assert!(ui.seg_note_text.is_empty());
        assert!(ui.seg_note_label.is_empty());
        assert!(ui.seg_note_edit_rect.is_none());
        assert!(!ui.rule_editor_open);
        assert!(ui.rule_editor_pattern.is_empty());
        assert!(ui.rule_editor_edit_rect.is_none());
        assert!(!ui.cat_editor_open);
        assert!(ui.cat_editor_id.is_none());
        assert!(!ui.offline_log_open);
        assert!(ui.offline_log_title.is_empty());
        assert!(ui.cat_picker.is_none());
        assert!(ui.search_open, "search overlay stays open so host re-runs redacted search");

        // When search is closed on privacy change, stale hits must also be cleared
        ui.search_open = false;
        apply_privacy_transition_to_ui(&mut ui, true);
        assert!(ui.search_hits.is_empty());
    }
}
