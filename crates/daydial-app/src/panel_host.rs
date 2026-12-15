//! On-demand Direct2D/DirectWrite Dashboard Panel host (`daydial.exe --panel`).
//!
//! Overlaps background snapshot loading with Direct2D/DirectWrite initialization & font
//! prewarming, applies Win11 DWM frame styling, handles keyboard/mouse/IPC/export actions,
//! and exits the subprocess completely on close so Windows reclaims 100% of graphics memory.

use std::cell::RefCell;
use std::io::Write as _;
use std::time::{Duration, Instant};

use chrono::{Days, Local, NaiveDate};
use daydial_core::analytics::{analyze_day_with_overrides, effective_segments};
use daydial_core::backup::create_backup_zip;
use daydial_core::card_svg::render_focus_card_svg;
use daydial_core::demo::{
    build_demo_project_dossier_with_rules, build_demo_range_summary, build_demo_snapshot,
    build_demo_snapshot_with_rules, build_demo_today_segments, default_demo_date,
    search_demo_history,
};
use daydial_core::merger::{local_date_of_unix, local_day_start_unix};
use daydial_core::model::{
    ActivitySegment, Category, DaemonRuntimeState, DashboardSnapshot, DashboardTab, DayAnnotation,
    FocusTimerPhase, LanguageMode, PeriodScope, PurgePreview, ReportScope, ReportVerbosity,
    RulesConfig, SegmentState, ThemeMode, PANEL_BASE_SCALE, UI_SCALE_MAX_PCT, UI_SCALE_MIN_PCT,
};
use daydial_core::privacy::Redactor;
use daydial_core::report::{
    export_day_json, export_period_json, export_segments_csv_with_rules, generate_snapshot_report,
};
use daydial_core::rules::{merge_projects, upsert_project, RuleEngine};
use daydial_core::storage::{DataDir, DataStore};
use daydial_ui::d2d::{
    create_d2d_factory, init_dwrite_and_fonts_bg, init_dwrite_and_fonts_bg_for_lang, D2DFactories,
    Fonts, WindowSurface,
};
use daydial_ui::panel::popover::{POPOVER_H_DIP, POPOVER_W_DIP};
use daydial_ui::panel::{
    today as panel_today, PanelAction, PanelMode, PanelView, DEFAULT_H_DIP, DEFAULT_W_DIP,
    MIN_H_DIP, MIN_W_DIP,
};
use daydial_ui::platform::{
    apply_win11_frame, apply_win11_popover_frame, copy_text_to_clipboard, dpi_for_point,
    enable_dpi_awareness, get_cursor_pos, get_work_area, is_autostart_enabled, is_os_ui_english,
    is_packaged_msix, monitor_and_work_for_point, monitor_work_center, open_external_url,
    open_folder_in_explorer, outer_window_size_for_client_px, popover_rect_near_tray,
    probe_local_library_folders, prompt_pick_folder, prompt_save_file, read_self_private_mb,
    refresh_windows_text_scale_pct, set_autostart_enabled, to_wide_null, window_dpi_scale,
    windows_text_scale_pct, FocusTimerIpcCmd, GITHUB_ISSUES_URL, GITHUB_REPO_URL,
    WINDOWS_STARTUP_APPS_URI,
};
use daydial_ui::theme::theme_for;
use daydial_ui::widgets::{
    tr, FolderPickTarget, InlineEditKind, PanelUiState, SettingsSubpage,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect, SetBkColor,
    SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_MODERN, FF_SWISS, FW_NORMAL, HBRUSH, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT,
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
    GetMessageW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsZoomed, KillTimer,
    LoadCursorW, MoveWindow, PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, GWL_EXSTYLE, GWL_STYLE, HCURSOR,
    HICON, HMENU, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MINMAXINFO, MSG, SM_CXICON,
    SM_CXSMICON, SM_CYICON, SM_CYSMICON, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_SHOW, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CAPTURECHANGED,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_QUERYENDSESSION, WM_SETCURSOR, WM_SETFONT, WM_SETTINGCHANGE,
    WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_TABSTOP,
};

use crate::cli::AppOptions;
use crate::ipc::{
    acquire_panel_guard, activate_existing_panel, broadcast_config_sync, load_res_icon,
    notify_daemon_data_purged, notify_daemon_panel_state, notify_daemon_rules_changed,
    request_daemon_flush_live, send_daemon_focus_timer_cmd, CLASS_PANEL, RES_ICON_ACTIVE,
    WM_APP_ACTIVATE_INSTANCE, WM_APP_DATA_UPDATED, WM_APP_OPEN_OFFLINE_LOG, WM_APP_SYNC_CONFIG,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;
const EN_CHANGE: u16 = 0x0300;
const IDC_RULE_EDIT: usize = 5101;
const TIMER_LIVE_REFRESH: usize = 10;
const TIMER_TOAST_CLEAR: usize = 11;
const TIMER_SEARCH: usize = 12;
const TIMER_FOCUS_TICK: usize = 13;

#[derive(Default)]
struct RuleEditControl {
    hwnd: HWND,
    font: HFONT,
    font_dpi: i32,
    font_mono: bool,
    font_is_en: bool,
    bg_brush: HBRUSH,
    brush_light: bool,
    visible: bool,
    edit_kind: Option<InlineEditKind>,
    edit_is_en: bool,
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

    fn ensure_brush(&mut self, light: bool) {
        if self.bg_brush.0.is_null() || self.brush_light != light {
            unsafe {
                let old_brush = self.bg_brush;
                let (bg, _) = Self::colors(light);
                self.bg_brush = CreateSolidBrush(bg);
                self.brush_light = light;
                if !old_brush.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(old_brush.0));
                }
                if !self.hwnd.0.is_null() {
                    let _ = InvalidateRect(self.hwnd, None, true);
                }
            }
        }
    }

    fn ensure_style(&mut self, dpi: f32, light: bool, is_mono: bool, is_en: bool) {
        self.ensure_brush(light);
        let dpi_i = dpi.round() as i32;
        if self.font.0.is_null()
            || self.font_dpi != dpi_i
            || self.font_mono != is_mono
            || self.font_is_en != is_en
        {
            // SAFETY: Create the replacement HFONT and assign it to `self.hwnd` via `WM_SETFONT`
            // BEFORE deleting the previous `HFONT` so the EDIT control never holds a dangling handle.
            unsafe {
                let base_pt = if is_mono { 12.5 } else { 13.0 };
                let height = -((base_pt * dpi / 96.0).round() as i32).max(12);
                let (pitch_family, face) = if is_mono {
                    ((DEFAULT_PITCH.0 | FF_MODERN.0) as u32, w!("Consolas"))
                } else if is_en {
                    ((DEFAULT_PITCH.0 | FF_SWISS.0) as u32, w!("Segoe UI"))
                } else {
                    (
                        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                        w!("Microsoft YaHei UI"),
                    )
                };
                let new_font = CreateFontW(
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
                    pitch_family,
                    face,
                );
                if !self.hwnd.0.is_null() && !new_font.0.is_null() {
                    let _ = SendMessageW(self.hwnd, WM_SETFONT, WPARAM(new_font.0 as usize), LPARAM(1));
                }
                let old_font = self.font;
                self.font = new_font;
                if !old_font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(old_font.0));
                }
                self.font_dpi = dpi_i;
                self.font_mono = is_mono;
                self.font_is_en = is_en;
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
        mask: bool,
        is_en: bool,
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
        let is_mono = matches!(
            active_kind,
            InlineEditKind::Rule | InlineEditKind::FocusGroupSelector
        );
        self.ensure_style(dpi, light, is_mono, is_en);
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
        let cue_changed = kind_changed || self.edit_is_en != is_en;
        let ch = if mask { '●' as usize } else { 0 };
        // SAFETY:
        // - `self.hwnd` was checked non-null above and is a live child single-line `EDIT` control
        //   created on this UI thread (and cleared in `WM_DESTROY` when the parent tears down).
        // - `EM_GETPASSWORDCHAR` and `EM_SETPASSWORDCHAR` pass only scalar BMP UTF-16 code units
        //   (`0x25CF` / `0`) with `LPARAM(0)` (no pointers), and `panel_wndproc` guards all
        //   reentrant `PANEL`/`RULE_EDIT` borrows with `try_borrow_mut()`.
        // - `InvalidateRect(self.hwnd, None, true)` passes a null `RECT*` (`None`, meaning entire
        //   client area, no pointer lifetime requirement) to repaint after changing password char.
        unsafe {
            if SendMessageW(self.hwnd, windows::Win32::UI::Controls::EM_GETPASSWORDCHAR, WPARAM(0), LPARAM(0)).0 as usize != ch {
                let _ = SendMessageW(self.hwnd, windows::Win32::UI::Controls::EM_SETPASSWORDCHAR, WPARAM(ch), LPARAM(0));
                let _ = InvalidateRect(self.hwnd, None, true);
            }
        }
        if cue_changed {
            let cue = match active_kind {
                InlineEditKind::Category => to_wide_null(tr(
                    is_en,
                    "输入分类名称，如：学习、论文、摸鱼",
                    "Category name, e.g. Study, Research, Side Project",
                )),
                InlineEditKind::Rule => to_wide_null(tr(
                    is_en,
                    "进程 / 域名 / dir:目录 / 标题 / re:正则 / !排除",
                    "App.exe / domain / dir:folder / title / re: / !excl",
                )),
                InlineEditKind::RuleSearch => to_wide_null(tr(
                    is_en,
                    "筛选规则：进程名 / 域名 / 分类 / 项目…",
                    "Filter rules by app, domain, category, project…",
                )),
                InlineEditKind::Search => to_wide_null(tr(
                    is_en,
                    "搜索历史应用、标题、项目、域名或备注…",
                    "Search apps, window titles, projects, domains, or notes…",
                )),
                InlineEditKind::OfflineLog => to_wide_null(tr(
                    is_en,
                    "输入活动标题，如：客户评审会 / 读《DDIA》…",
                    "Activity title, e.g. Design Review / Read DDIA…",
                )),
                InlineEditKind::SegmentNote => to_wide_null(tr(
                    is_en,
                    "记录本段工作要点或说明（留空保存可清除）…",
                    "Add a note for this block (save empty to clear)…",
                )),
                InlineEditKind::ProjectEditorName => to_wide_null(tr(
                    is_en,
                    "例如：daydial-rs / 毕业论文",
                    "e.g. daydial-rs / Thesis",
                )),
                InlineEditKind::ProjectEditorAliases => to_wide_null(tr(
                    is_en,
                    "归并别名（逗号分隔），如：daydial, daydial-web",
                    "Comma-separated aliases, e.g. daydial, daydial-web",
                )),
                InlineEditKind::ProjectQuickNew => to_wide_null(tr(
                    is_en,
                    "输入新项目名称后按 Enter 确定…",
                    "Type new project name and press Enter…",
                )),
                InlineEditKind::FocusGroupName => to_wide_null(tr(
                    is_en,
                    "输入专注组合名称，如：论文写作 / 开发联调",
                    "Group name, e.g. Writing & Research / Dev & Debug",
                )),
                InlineEditKind::FocusGroupSelector => to_wide_null(tr(
                    is_en,
                    "如 app:@browser dom:arxiv.org 或 dir:\"D:\\Work\"",
                    "e.g. app:@browser dom:arxiv.org or dir:\"D:\\Work\"",
                )),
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
            self.edit_is_en = is_en;
        }
        let scale = (dpi / 96.0).max(0.75);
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
    Csv {
        owner: HWND,
        default_name: String,
        content: String,
    },
    BackupZip {
        owner: HWND,
        default_name: String,
    },
    PickFolder {
        target: FolderPickTarget,
        owner: HWND,
        editor_generation: u64,
    },
}

/// Builds a scope-aware default export filename stem (e.g. `daydial-report-week-2026-11-23_2026-11-29`
/// or `daydial-card-range-2026-11-18_2026-12-01`) so weekly/range exports clearly encode their span.
fn export_filename_stem(prefix: &str, scope: ReportScope, snapshot: &DashboardSnapshot) -> String {
    match scope {
        ReportScope::Daily => format!("{prefix}-{}", snapshot.date),
        ReportScope::Weekly => {
            if let Some(w) = snapshot
                .period_week
                .as_ref()
                .filter(|p| !p.start_date.is_empty() && !p.end_date.is_empty())
            {
                format!("{prefix}-week-{}_{}", w.start_date, w.end_date)
            } else {
                format!("{prefix}-week-{}", snapshot.date)
            }
        }
        ReportScope::Custom => {
            if let Some(c) = snapshot
                .period_custom
                .as_ref()
                .filter(|p| !p.start_date.is_empty() && !p.end_date.is_empty())
            {
                format!("{prefix}-range-{}_{}", c.start_date, c.end_date)
            } else {
                format!("{prefix}-range-{}", snapshot.date)
            }
        }
    }
}

/// Builds demo CSV export segments aligned with `cli.rs` across Daily, Weekly, and Custom scopes:
/// emits detailed segments on the detailed demo day and daily aggregate rows for active historical days.
fn build_demo_csv_segments(
    snapshot: &DashboardSnapshot,
    scope: ReportScope,
    current_date: NaiveDate,
    engine: &RuleEngine,
) -> Vec<ActivitySegment> {
    let period = match scope {
        ReportScope::Weekly => snapshot.period_week.as_ref(),
        ReportScope::Custom => snapshot.period_custom.as_ref(),
        ReportScope::Daily => None,
    };
    let Some(p) = period else {
        return effective_segments(
            current_date,
            &build_demo_today_segments(current_date),
            engine,
        );
    };
    let demo_day = if scope == ReportScope::Custom {
        default_demo_date()
    } else {
        current_date
    };
    let mut rows = Vec::new();
    for bar in p.daily_bars.iter().filter(|b| b.date <= p.end_date) {
        let Ok(date) = NaiveDate::parse_from_str(&bar.date, "%Y-%m-%d") else {
            continue;
        };
        if date != demo_day {
            if bar.active_secs > 0 {
                let s = local_day_start_unix(date) + 8 * 3600;
                rows.push(ActivitySegment {
                    v: 1,
                    s,
                    e: s + i64::from(bar.active_secs),
                    app: "demo".into(),
                    name: "Demo daily total".into(),
                    title: String::new(),
                    proj: None,
                    dom: None,
                    src: None,
                    cat: None,
                    cat_id: None,
                    note: None,
                    manual: false,
                    state: SegmentState::Active,
                    path_id: None,
                });
            }
        } else {
            rows.extend(effective_segments(
                date,
                &build_demo_today_segments(date),
                engine,
            ));
        }
    }
    rows
}

/// Upserts a project or migrates/renames an existing project (`orig_name != name`) in place so
/// historical segments and rules bound to `orig_name` follow the new name without leaving a `0m`
/// duplicate project behind. Returns `Ok(true)` when a rename migration occurred.
fn apply_project_upsert_or_rename(
    rules: &mut RulesConfig,
    orig_name: Option<&str>,
    name: &str,
    category: Category,
    category_id: Option<String>,
    sensitive: bool,
    aliases: Vec<String>,
) -> Result<bool, &'static str> {
    let clean_new = name.trim();
    if let Some(orig) = orig_name
        .map(str::trim)
        .filter(|o| !o.is_empty() && !o.eq_ignore_ascii_case(clean_new))
    {
        // Preserve any aliases that already belonged to `clean_new` if renaming into an existing project
        let mut pre_target_aliases: Vec<String> = rules
            .projects
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(clean_new))
            .map(|p| p.aliases.clone())
            .unwrap_or_default();
        for (k, vals) in &rules.project_aliases {
            if k.trim().eq_ignore_ascii_case(clean_new) {
                pre_target_aliases.extend(vals.iter().cloned());
            }
        }
        merge_projects(rules, orig, clean_new)?;
        let mut final_aliases = Vec::with_capacity(aliases.len() + pre_target_aliases.len() + 1);
        final_aliases.push(orig.to_string());
        final_aliases.extend(aliases);
        final_aliases.extend(pre_target_aliases);
        upsert_project(
            rules,
            clean_new,
            category,
            category_id,
            sensitive,
            final_aliases,
        )?;
        Ok(true)
    } else {
        upsert_project(rules, clean_new, category, category_id, sensitive, aliases)?;
        Ok(false)
    }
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
    mask: bool,
    is_en: bool,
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
    last_calendar_date: NaiveDate,
    is_demo: bool,
    demo_rules_edited: bool,
    probed_library_dirs: Option<Vec<String>>,
    applied_ui_scale: f32,
    pending_window_pos: Option<(i32, i32, i32, i32)>,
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
            req.mask,
            req.is_en,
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
        ui.close_sensitive_editors();
    }
    ui.search_query.clear();
    ui.search_hits.clear();
    ui.search_scroll = 0.0;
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
    let is_en = with_panel(|p| p.snapshot.config.language.is_en()).unwrap_or(false);
    let shown_path = |path: &std::path::Path| {
        with_panel(|p| {
            Redactor::new(p.view.privacy_mode, p.snapshot.config.language)
                .path(&path.to_string_lossy())
        })
        .unwrap_or_default()
    };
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
                if is_en {
                    format!("Saved report: {}", shown_path(&path))
                } else {
                    format!("已保存报告：{}", shown_path(&path))
                }
            } else {
                tr(is_en, "保存 Markdown 失败", "Failed to save Markdown").to_string()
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
                let en = p.snapshot.config.language.is_en();
                match PanelView::export_focus_card_png(
                    &p.factories,
                    &p.fonts,
                    &p.snapshot,
                    scope,
                    theme,
                    p.view.privacy_mode,
                    path.clone(),
                ) {
                    Ok(()) => {
                        let disp = Redactor::new(p.view.privacy_mode, p.snapshot.config.language)
                            .path(&path.to_string_lossy());
                        p.show_toast(if en {
                            format!("Saved HD Focus Card: {disp}")
                        } else {
                            format!("已保存高清卡片：{disp}")
                        });
                    }
                    Err(_) => p.show_toast(tr(en, "导出 PNG 分享卡失败", "Failed to export PNG Focus Card")),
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
                if is_en {
                    format!("Saved vector SVG: {}", shown_path(&path))
                } else {
                    format!("已保存矢量 SVG：{}", shown_path(&path))
                }
            } else {
                tr(is_en, "导出 SVG 失败", "Failed to export SVG").to_string()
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
                if is_en {
                    format!("Exported JSON: {}", shown_path(&path))
                } else {
                    format!("已导出 JSON：{}", shown_path(&path))
                }
            } else {
                tr(is_en, "导出 JSON 失败", "Failed to export JSON").to_string()
            };
            with_panel(|p| p.show_toast(msg));
        }
        PendingSaveDialog::Csv {
            owner,
            default_name,
            content,
        } => {
            let Some(path) = prompt_save_file(owner, &default_name, "CSV (*.csv)", "csv") else {
                return;
            };
            let msg = if std::fs::write(&path, &content).is_ok() {
                if is_en {
                    format!("Exported CSV: {}", shown_path(&path))
                } else {
                    format!("已导出 CSV：{}", shown_path(&path))
                }
            } else {
                tr(is_en, "导出 CSV 失败", "Failed to export CSV").to_string()
            };
            with_panel(|p| p.show_toast(msg));
        }
        PendingSaveDialog::BackupZip {
            owner,
            default_name,
        } => {
            let Some(path) =
                prompt_save_file(owner, &default_name, "ZIP Archive (*.zip)", "zip")
            else {
                return;
            };
            with_panel(|p| {
                let en = p.snapshot.config.language.is_en();
                match create_backup_zip(&p.store, &path) {
                    Ok(stats) => {
                        let kb = (stats.total_bytes as f64 / 1024.0).max(0.1);
                        p.show_toast(if en {
                            format!("✓ Local backup complete ({} files, {kb:.1} KB)", stats.file_count)
                        } else {
                            format!("✓ 本地备份已完成（{} 个文件，{kb:.1} KB）", stats.file_count)
                        });
                    }
                    Err(e) => p.show_toast(if en {
                        format!("ZIP backup failed: {e}")
                    } else {
                        format!("备份 ZIP 失败：{e}")
                    }),
                }
            });
        }
        PendingSaveDialog::PickFolder {
            target,
            owner,
            editor_generation,
        } => {
            let Some(folder_path) = prompt_pick_folder(owner) else {
                return;
            };
            let sync_req = with_panel(|p| {
                // Race & privacy guard: discard stale folder selection if Privacy Mode (`P`) turned
                // on or the user switched/closed the target inline editor while the modal was open.
                if p.view.privacy_mode || p.view.ui.editor_generation != editor_generation {
                    return None;
                }
                if target == FolderPickTarget::DirectFolderRule {
                    if let Some(next_rules) =
                        p.view.apply_picked_direct_folder(&folder_path, &p.snapshot)
                    {
                        let _ = p.handle_action(PanelAction::SaveRules(next_rules), true);
                    } else if p.view.toast_text.is_some() {
                        p.arm_toast_timer();
                        p.invalidate();
                    }
                    return p.build_rule_edit_sync_request(p.dpi());
                }
                if p.view.append_picked_folder(target, &folder_path) {
                    p.invalidate();
                    p.build_rule_edit_sync_request(p.dpi())
                } else {
                    None
                }
            })
            .flatten();
            if let Some(req) = sync_req {
                sync_native_edit_control(req);
            }
        }
    }
}

/// Executes a queued UI-scale window resize strictly OUTSIDE `PANEL`'s `RefCell` borrow so
/// synchronous `WM_GETMINMAXINFO` and `WM_SIZE` messages observe up-to-date `PANEL` state.
fn apply_pending_window_pos(hwnd: HWND, rect: Option<(i32, i32, i32, i32)>) {
    if let Some((wx, wy, ww, wh)) = rect {
        // SAFETY: `hwnd` is the live panel window and no `PANEL` `RefCell` borrow is active.
        unsafe {
            let _ = SetWindowPos(hwnd, None, wx, wy, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

impl PanelHostState {
    fn window_dpi(&self) -> f32 {
        (window_dpi_scale(self.hwnd) * 96.0).max(96.0)
    }

    fn dpi(&self) -> f32 {
        (self.window_dpi()
            * self
                .snapshot
                .config
                .effective_panel_scale(windows_text_scale_pct()))
        .max(72.0)
    }

    /// Single source of truth for physical-pixel <-> DIP coordinate conversion in `panel_host`.
    /// Must match `WindowSurface::begin_frame` (`rt.SetDpi(dpi, dpi)` -> `dpi / 96.0`), including
    /// sub-100% effective scales (e.g. 80%–85% manual zoom on a 96 DPI screen).
    #[inline]
    fn dpi_scale(&self) -> f32 {
        effective_dpi_to_scale(self.dpi())
    }

    fn queue_ui_scale_resize_if_needed(&mut self) {
        let new_scale = self
            .snapshot
            .config
            .effective_panel_scale(windows_text_scale_pct());
        let prev_scale = self.applied_ui_scale;
        if (new_scale - prev_scale).abs() < 0.001 || self.hwnd.0.is_null() {
            return;
        }
        self.applied_ui_scale = new_scale;
        self.factories.clear_measure_cache();
        let win_dpi = self.window_dpi();
        let new_eff_dpi = (win_dpi * new_scale).max(72.0);
        unsafe {
            let mut wrc = RECT::default();
            let got_wrc = GetWindowRect(self.hwnd, &mut wrc).is_ok();
            let (mon, work) = if got_wrc {
                monitor_and_work_for_point(
                    (wrc.left + wrc.right) / 2,
                    (wrc.top + wrc.bottom) / 2,
                )
            } else {
                let w = get_work_area(0);
                (w, w)
            };
            if self.view.mode == PanelMode::Popover {
                let (wx, wy, ww, wh) = popover_rect_near_tray(
                    None,
                    work,
                    mon,
                    new_eff_dpi,
                    POPOVER_W_DIP,
                    POPOVER_H_DIP,
                );
                self.pending_window_pos = Some((wx, wy, ww, wh));
            } else if !IsZoomed(self.hwnd).as_bool() {
                let mut crc = RECT::default();
                let _ = GetClientRect(self.hwnd, &mut crc);
                let old_eff_scale = ((win_dpi * prev_scale) / 96.0).max(0.75);
                let cur_w_dip = ((crc.right - crc.left).max(1) as f32 / old_eff_scale).max(MIN_W_DIP);
                let cur_h_dip = ((crc.bottom - crc.top).max(1) as f32 / old_eff_scale).max(MIN_H_DIP);
                let new_eff_scale = (new_eff_dpi / 96.0).max(0.75);
                let target_cw = (cur_w_dip * new_eff_scale).round() as i32;
                let target_ch = (cur_h_dip * new_eff_scale).round() as i32;
                let (outer_w, outer_h) = outer_window_size_for_client_px(
                    WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                    WINDOW_EX_STYLE::default(),
                    win_dpi,
                    target_cw,
                    target_ch,
                );
                let work_w = (work.right - work.left).max(640);
                let work_h = (work.bottom - work.top).max(480);
                let ww = outer_w.min((work_w as f32 * 0.96).round() as i32).max(640);
                let wh = outer_h.min((work_h as f32 * 0.94).round() as i32).max(480);
                let (cx, cy) = if got_wrc {
                    ((wrc.left + wrc.right) / 2, (wrc.top + wrc.bottom) / 2)
                } else {
                    monitor_work_center(work)
                };
                let wx = (cx - ww / 2).clamp(work.left, (work.right - ww).max(work.left));
                let wy = (cy - wh / 2).clamp(work.top, (work.bottom - wh).max(work.top));
                self.pending_window_pos = Some((wx, wy, ww, wh));
            }
        }
        self.invalidate();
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
        let preserved_subpage = self.view.ui.settings_subpage;
        let preserved_right_mode = self.view.ui.projects_right_mode;
        if let Some(tab) = target_tab {
            self.view.set_tab(tab);
        }
        if self.view.mode == next_mode {
            if preserve_search {
                self.view.ui.search_open = true;
            }
            if target_tab == Some(DashboardTab::Projects) {
                self.view.ui.settings_subpage = preserved_subpage;
                self.view.ui.projects_right_mode = preserved_right_mode;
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
        if target_tab == Some(DashboardTab::Projects) {
            self.view.ui.settings_subpage = preserved_subpage;
            self.view.ui.projects_right_mode = preserved_right_mode;
        }

        let cursor = get_cursor_pos();
        let (monitor, work) = if let Some((cx, cy)) = cursor {
            monitor_and_work_for_point(cx, cy)
        } else {
            let w = get_work_area(0);
            (w, w)
        };
        let (wcx, wcy) = monitor_work_center(work);
        let win_dpi = dpi_for_point(wcx, wcy).max(96.0);
        let ui_scale = self
            .snapshot
            .config
            .effective_panel_scale(windows_text_scale_pct());
        let eff_dpi = (win_dpi * ui_scale).max(72.0);

        let (style, ex_style, z_insert, (wx, wy, ww, wh)) = match next_mode {
            PanelMode::Popover => (
                (WS_POPUP | WS_CLIPCHILDREN).0 as i32,
                (WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0 as i32,
                HWND_TOPMOST,
                popover_rect_near_tray(cursor, work, monitor, eff_dpi, POPOVER_W_DIP, POPOVER_H_DIP),
            ),
            PanelMode::Expanded => (
                (WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN).0 as i32,
                WS_EX_APPWINDOW.0 as i32,
                HWND_NOTOPMOST,
                centered_window_rect_for_work(work, win_dpi, ui_scale),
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
        let engine = if snap.is_demo
            || (snap.app_path_dict.is_empty() && snap.app_paths.is_empty())
        {
            RuleEngine::from_config(snap.rules.clone())
        } else {
            let dict = daydial_core::model::AppPathDict {
                v: 1,
                epoch: 0,
                salt: [0, 0],
                entries: snap.app_path_dict.clone(),
            };
            let path_index =
                daydial_core::rules::PathIndex::from_dict_and_legacy(&dict, &snap.app_paths);
            let aliases = daydial_core::storage::resolve_rule_path_aliases(&snap.rules);
            RuleEngine::from_config_with_paths(snap.rules.clone(), path_index, aliases)
        };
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

    fn refresh_live_view(&mut self) {
        if self.is_demo || self.self_test {
            return;
        }
        let today = Local::now().date_naive();
        if self.current_date == self.last_calendar_date && today != self.last_calendar_date {
            // Never move an open edit or modal to tomorrow's journal at midnight.
            if self.view.ui.active_text_editor_open() || self.view.ui.has_blocking_modal() {
                return;
            }
            self.last_calendar_date = today;
            self.reload_date(today);
            return;
        }
        self.last_calendar_date = today;
        let today_label = today.to_string();
        let includes_today = |period: &daydial_core::model::PeriodSummary| {
            period.daily_bars.iter().any(|bar| bar.date == today_label)
        };
        if self.current_date == today
            || self.snapshot.period_week.as_ref().is_some_and(includes_today)
            || self.snapshot.period_month.as_ref().is_some_and(includes_today)
        {
            self.reload_date(self.current_date);
        }
    }

    fn refresh_recorded_apps(&mut self) {
        if self.is_demo {
            let mut apps: Vec<(String, String, u32)> = self
                .snapshot
                .period_month
                .as_ref()
                .map(|p| p.apps.as_slice())
                .filter(|a| !a.is_empty())
                .unwrap_or(&self.snapshot.day.apps)
                .iter()
                .map(|a| (a.app_exe.clone(), a.display_name.clone(), a.total_secs))
                .collect();
            apps.sort_by(|a, b| b.2.cmp(&a.2));
            apps.truncate(30);
            self.view.ui.recorded_apps = apps;
        } else {
            self.view.ui.recorded_apps = self.store.list_recorded_apps(30);
        }
    }

    fn tick_focus_runtime(&mut self) {
        if self.self_test {
            return;
        }
        if self.is_demo {
            let mut changed = false;
            if let Some(ref mut rt) = self.snapshot.daemon_runtime {
                if matches!(rt.timer_phase, FocusTimerPhase::Focusing | FocusTimerPhase::Breaking) {
                    if rt.timer_remaining_secs > 1 {
                        rt.timer_remaining_secs -= 1;
                    } else if rt.timer_phase == FocusTimerPhase::Focusing {
                        rt.timer_phase = FocusTimerPhase::FocusDone;
                        rt.timer_remaining_secs = 0;
                    } else {
                        rt.timer_phase = FocusTimerPhase::Idle;
                        rt.timer_remaining_secs = 0;
                    }
                    rt.updated_at = Local::now().timestamp();
                    changed = true;
                }
            }
            if changed {
                self.invalidate();
            }
            return;
        }
        let next_rt = if crate::ipc::is_daemon_running() {
            self.store.load_daemon_runtime()
        } else {
            None
        };
        let ticking = next_rt
            .as_ref()
            .is_some_and(|r| matches!(r.timer_phase, FocusTimerPhase::Focusing | FocusTimerPhase::Breaking));
        if next_rt != self.snapshot.daemon_runtime || ticking {
            self.snapshot.daemon_runtime = next_rt;
            self.invalidate();
        }
    }

    fn reload_custom_range_into_snapshot(&mut self) {
        let (Some(s_str), Some(e_str)) = (
            self.view.ui.custom_range_start.as_deref(),
            self.view.ui.custom_range_end.as_deref(),
        ) else {
            return;
        };
        let (Ok(s), Ok(e)) = (
            NaiveDate::parse_from_str(s_str, "%Y-%m-%d"),
            NaiveDate::parse_from_str(e_str, "%Y-%m-%d"),
        ) else {
            return;
        };
        let summary = if self.is_demo {
            build_demo_range_summary(s, e, &self.snapshot.rules)
        } else {
            let engine = self.store.build_rule_engine(self.snapshot.rules.clone());
            self.store
                .load_range_summary(s, e, &engine, &self.snapshot.config.collector)
        };
        self.snapshot.period_custom = Some(summary);
    }

    fn reload_open_dossier(&mut self) {
        if !self.view.ui.dossier_open || self.view.ui.dossier_project.is_empty() {
            return;
        }
        let project = self.view.ui.dossier_project.clone();
        let window_days = self.view.ui.dossier_window_days;
        let dossier = if self.is_demo {
            build_demo_project_dossier_with_rules(
                &project,
                self.current_date,
                window_days,
                &self.snapshot.rules,
            )
        } else {
            let engine = self.store.build_rule_engine(self.snapshot.rules.clone());
            self.store.load_project_dossier(
                &project,
                self.current_date,
                window_days,
                &engine,
                &self.snapshot.config.collector,
            )
        };
        self.view.ui.dossier_data = Some(dossier);
    }

    fn apply_autostart(&mut self, enable: bool) {
        let is_en = self.snapshot.config.language.is_en();
        if self.is_demo || self.self_test {
            self.snapshot.config.autostart = enable;
            self.show_toast(if enable {
                tr(
                    is_en,
                    "演示模式：已切换自启预览（未写入注册表）",
                    "Demo mode: previewed startup ON (registry unchanged)",
                )
            } else {
                tr(
                    is_en,
                    "演示模式：已关闭自启预览（未写入注册表）",
                    "Demo mode: previewed startup OFF (registry unchanged)",
                )
            });
        } else if is_packaged_msix() {
            if open_external_url(WINDOWS_STARTUP_APPS_URI) {
                self.show_toast(tr(
                    is_en,
                    "商店版请在 Windows「启动应用」中管理开机自启",
                    "Manage Store startup in Windows Startup Apps",
                ));
            } else {
                self.show_toast(tr(
                    is_en,
                    "请前往 Windows 设置 → 应用 → 启动 中开启 DayDial",
                    "Enable DayDial in Windows Settings → Apps → Startup",
                ));
            }
        } else if set_autostart_enabled(enable) {
            self.snapshot.config.autostart = enable;
            if !self.persist_config_and_sync() {
                return;
            }
            if enable {
                self.show_toast(tr(is_en, "已开启开机自启", "Launch at login enabled"));
            } else {
                self.show_toast(tr(is_en, "已关闭开机自启", "Launch at login disabled"));
            }
        } else {
            self.show_toast(tr(
                is_en,
                "无法更新开机自启设置",
                "Failed to update launch-at-login setting",
            ));
        }
    }

    fn reload_date(&mut self, date: NaiveDate) {
        let today = if self.is_demo {
            default_demo_date()
        } else {
            Local::now().date_naive()
        };
        let clamped = if date > today { today } else { date };
        if self.current_date != clamped {
            self.view.reset_day_filters();
        }
        self.current_date = clamped;
        let theme = self.view.theme_mode;
        let privacy = self.view.privacy_mode;
        if self.is_demo {
            let edited_rules = self.snapshot.rules.clone();
            let edited_collector = self.snapshot.config.collector.clone();
            let edited_capsule = self.snapshot.config.capsule.clone();
            let edited_hotkeys = self.snapshot.config.hotkeys.clone();
            let edited_autostart = self.snapshot.config.autostart;
            let edited_lang = self.snapshot.config.language;
            let edited_ui_scale_pct = self.snapshot.config.ui_scale_pct;
            let edited_rt = self.snapshot.daemon_runtime.clone();
            let edited_app_paths = self.snapshot.app_paths.clone();
            let edited_app_path_dict = self.snapshot.app_path_dict.clone();
            let mut snap = if self.demo_rules_edited
                || !edited_rules.rules.is_empty()
                || !edited_rules.projects.is_empty()
                || !edited_rules.focus_groups.is_empty()
            {
                build_demo_snapshot_with_rules(clamped, theme, privacy, edited_rules)
            } else {
                build_demo_snapshot(clamped, theme, privacy)
            };
            snap.config.collector = edited_collector;
            snap.config.capsule = edited_capsule;
            snap.config.hotkeys = edited_hotkeys;
            snap.config.autostart = edited_autostart;
            snap.config.language = edited_lang;
            snap.config.ui_scale_pct = edited_ui_scale_pct;
            snap.daemon_runtime = edited_rt;
            if !privacy {
                if !edited_app_paths.is_empty() {
                    snap.app_paths = edited_app_paths;
                }
                if !edited_app_path_dict.is_empty() {
                    snap.app_path_dict = edited_app_path_dict;
                }
            }
            Self::reclassify_live_segment_in_memory(&mut snap);
            self.snapshot = snap;
            self.view.ui.focus_group_today_baseline = None;
        } else {
            // All four views must describe the same date and live segment, including
            // refreshes triggered by timers, foreground activation and IPC.
            let mut snap = self.store.load_dashboard_snapshot(clamped, true);
            // A prior checkpoint is useful to totals even after the daemon has exited.
            let daemon_up = crate::ipc::is_daemon_running();
            if clamped != today || !daemon_up {
                snap.live = None;
            }
            if !daemon_up {
                snap.daemon_runtime = None;
            }
            snap.config.theme = theme;
            snap.config.privacy_mode = privacy;
            snap.config.autostart = is_autostart_enabled();
            if privacy {
                snap.app_paths.clear();
                snap.app_path_dict.clear();
                snap.detected_library_dirs.clear();
            } else {
                let probed = self
                    .probed_library_dirs
                    .get_or_insert_with(probe_local_library_folders)
                    .clone();
                snap.detected_library_dirs = probed;
            }
            if !self.self_test {
                snap.config.language = snap.config.language.resolve(is_os_ui_english());
            }
            Self::reclassify_live_segment_in_memory(&mut snap);
            if !snap.rules.focus_groups.is_empty() {
                let mut base_rules = snap.rules.clone();
                base_rules.focus_groups.clear();
                let base_engine = self.store.build_rule_engine(base_rules);
                let mut raw_segs = self.store.read_day_segments(clamped).unwrap_or_default();
                if let Some(ref live) = snap.live {
                    if let Some(ref cur) = live.current_segment {
                        if cur.e > cur.s {
                            raw_segs.push(cur.clone());
                        }
                    }
                }
                let anns = self.store.read_day_annotations(clamped).unwrap_or_default();
                let base_day = analyze_day_with_overrides(
                    clamped,
                    &raw_segs,
                    &anns,
                    &base_engine,
                    &snap.config.collector,
                );
                self.view.ui.focus_group_today_baseline = Some((
                    snap.date.clone(),
                    base_day.deep_focus_secs,
                    base_day.context_switches,
                ));
            } else {
                self.view.ui.focus_group_today_baseline = Some((
                    snap.date.clone(),
                    snap.day.deep_focus_secs,
                    snap.day.context_switches,
                ));
            }
            self.snapshot = snap;
        }
        self.view.is_en = self.snapshot.config.language.is_en();
        let _ = self.fonts.sync_language(&self.factories, self.view.is_en);
        self.reload_custom_range_into_snapshot();
        self.reload_open_dossier();
        self.refresh_recorded_apps();
        self.invalidate();
    }

    fn persist_config_and_sync(&mut self) -> bool {
        self.snapshot.config.theme = self.view.theme_mode;
        self.snapshot.config.privacy_mode = self.view.privacy_mode;
        if !self.is_demo && !self.self_test {
            self.snapshot.config.autostart = is_autostart_enabled();
            if let Err(e) = self.store.save_config(&self.snapshot.config) {
                let mut saved = self.store.load_config();
                saved.autostart = is_autostart_enabled();
                saved.language = saved.language.resolve(is_os_ui_english());
                // A failed save must never reveal an already masked panel.
                saved.privacy_mode |= self.view.privacy_mode;
                self.view.privacy_mode = saved.privacy_mode;
                self.view.theme_mode = saved.theme;
                self.view.is_en = saved.language.is_en();
                let is_en = self.view.is_en;
                self.snapshot.config = saved;
                let _ = self.fonts.sync_language(&self.factories, is_en);
                self.queue_ui_scale_resize_if_needed();
                self.handle_privacy_mode_changed();
                self.sync_dwm_frame();
                self.show_toast(if is_en {
                    format!("Settings not saved. Check data folder permissions or disk space ({e})")
                } else {
                    format!("设置未保存，请检查数据目录权限或可用空间（{e}）")
                });
                return false;
            }
            broadcast_config_sync(self.hwnd);
        }
        true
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
            Some((k, _)) if self.view.privacy_mode && k != InlineEditKind::Search => (None, None),
            Some((k, r)) => (Some(k), Some((r.left, r.top, r.right, r.bottom))),
            None => (None, None),
        };
        Some(RuleEditSyncRequest {
            parent: self.hwnd,
            dpi,
            light: self.view.theme_mode.is_light(),
            rect_dip: edit_rect,
            mask: self.view.privacy_mode && kind == Some(InlineEditKind::Search),
            is_en: self.snapshot.config.language.is_en(),
            text: if kind.is_some() {
                self.view.ui.active_inline_text().to_string()
            } else {
                String::new()
            },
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
            PanelAction::Redraw => {
                if ui_set_toast {
                    self.arm_toast_timer();
                }
                self.invalidate();
            }
            PanelAction::NavigatePrevDay => {
                if let Some(prev) = self.current_date.checked_sub_days(Days::new(1)) {
                    self.reload_date(prev);
                }
            }
            PanelAction::NavigateNextDay => {
                if let Some(next) = self.current_date.checked_add_days(Days::new(1)) {
                    self.reload_date(next);
                }
            }
            PanelAction::JumpToday => {
                let today = if self.is_demo {
                    default_demo_date()
                } else {
                    Local::now().date_naive()
                };
                self.reload_date(today);
            }
            PanelAction::JumpToDate(date_str) => {
                if let Ok(d) = NaiveDate::parse_from_str(&date_str, "%Y-%m-%d") {
                    self.view.set_tab(DashboardTab::Today);
                    self.view.reset_day_filters();
                    self.reload_date(d);
                }
            }
            PanelAction::ToggleTheme => {
                // `PanelView` already flipped `self.view.theme_mode` before returning this action.
                self.sync_dwm_frame();
                if !self.persist_config_and_sync() {
                    return None;
                }
                let is_en = self.snapshot.config.language.is_en();
                let name = if self.view.theme_mode.is_light() {
                    tr(is_en, "已切换至浅色纸感主题", "Switched to Light Paper theme")
                } else {
                    tr(is_en, "已切换至深色工作室主题", "Switched to Dark Obsidian theme")
                };
                self.show_toast(name);
            }
            PanelAction::TogglePrivacy => {
                // `PanelView::toggle_privacy_action()` already flipped `privacy_mode` & set styled toast.
                if !self.persist_config_and_sync() {
                    return None;
                }
                self.handle_privacy_mode_changed();
                self.arm_toast_timer();
                self.invalidate();
            }
            PanelAction::RefreshData => {
                if !self.is_demo && !self.self_test {
                    let _ = request_daemon_flush_live();
                }
                self.reload_date(self.current_date);
                let is_en = self.snapshot.config.language.is_en();
                self.show_toast(tr(is_en, "已刷新本地轨迹数据", "Local activity refreshed"));
            }
            PanelAction::CopyMarkdown(md) => {
                let is_en = self.snapshot.config.language.is_en();
                let payload = if md.is_empty() {
                    let mut r = Redactor::for_export(
                        self.view.privacy_mode,
                        self.snapshot.config.language,
                        &self.snapshot.rules,
                    );
                    generate_snapshot_report(
                        &self.snapshot,
                        ReportScope::Daily,
                        ReportVerbosity::Compact,
                        &mut r,
                        self.snapshot.config.language,
                    )
                } else {
                    md
                };
                if copy_text_to_clipboard(&payload) {
                    self.show_toast(tr(
                        is_en,
                        "✓ 已复制 Markdown 报告到剪贴板",
                        "✓ Copied Markdown report to clipboard",
                    ));
                } else {
                    self.show_toast(tr(
                        is_en,
                        "复制失败：无法访问系统剪贴板",
                        "Copy failed: could not access system clipboard",
                    ));
                }
            }
            PanelAction::SaveMarkdown(md) => {
                let stem = export_filename_stem("daydial-report", self.view.ui.report_scope, &self.snapshot);
                return Some(PendingSaveDialog::Markdown {
                    owner: self.hwnd,
                    default_name: format!("{stem}.md"),
                    content: md,
                });
            }
            PanelAction::ExportCardPng { scope, theme } => {
                let stem = export_filename_stem("daydial-card", scope, &self.snapshot);
                return Some(PendingSaveDialog::CardPng {
                    owner: self.hwnd,
                    default_name: format!("{stem}.png"),
                    scope,
                    theme,
                });
            }
            PanelAction::ExportCardSvg { scope, theme } => {
                let card = daydial_ui::widgets::build_focus_card_data(
                    &self.snapshot, scope, self.view.privacy_mode,
                );
                let svg = render_focus_card_svg(&card, theme);
                let stem = export_filename_stem("daydial-card", scope, &self.snapshot);
                return Some(PendingSaveDialog::CardSvg {
                    owner: self.hwnd,
                    default_name: format!("{stem}.svg"),
                    content: svg,
                });
            }
            PanelAction::ExportDayJson(scope) => {
                let mut r = Redactor::for_export(
                    self.view.privacy_mode,
                    self.snapshot.config.language,
                    &self.snapshot.rules,
                );
                let json = match scope {
                    ReportScope::Weekly => match self.snapshot.period_week.as_ref() {
                        Some(week) => export_period_json(week, &mut r),
                        None => export_day_json(&self.snapshot.day, &mut r),
                    },
                    ReportScope::Custom => match self.snapshot.period_custom.as_ref() {
                        Some(custom) => export_period_json(custom, &mut r),
                        None => export_day_json(&self.snapshot.day, &mut r),
                    },
                    ReportScope::Daily => export_day_json(&self.snapshot.day, &mut r),
                };
                let stem = export_filename_stem("daydial", scope, &self.snapshot);
                return Some(PendingSaveDialog::DayJson {
                    owner: self.hwnd,
                    default_name: format!("{stem}.json"),
                    content: json,
                });
            }
            PanelAction::ExportCsv(scope) => {
                let mut r = Redactor::for_export(
                    self.view.privacy_mode,
                    self.snapshot.config.language,
                    &self.snapshot.rules,
                );
                let engine = if self.is_demo {
                    RuleEngine::from_config(self.snapshot.rules.clone())
                } else {
                    self.store.build_rule_engine(self.snapshot.rules.clone())
                };
                let (start_d, end_d) = match scope {
                    ReportScope::Weekly => self
                        .snapshot
                        .period_week
                        .as_ref()
                        .and_then(|p| {
                            Some((
                                NaiveDate::parse_from_str(&p.start_date, "%Y-%m-%d").ok()?,
                                NaiveDate::parse_from_str(&p.end_date, "%Y-%m-%d").ok()?,
                            ))
                        })
                        .unwrap_or((self.current_date, self.current_date)),
                    ReportScope::Custom => self
                        .snapshot
                        .period_custom
                        .as_ref()
                        .and_then(|p| {
                            Some((
                                NaiveDate::parse_from_str(&p.start_date, "%Y-%m-%d").ok()?,
                                NaiveDate::parse_from_str(&p.end_date, "%Y-%m-%d").ok()?,
                            ))
                        })
                        .unwrap_or((self.current_date, self.current_date)),
                    ReportScope::Daily => (self.current_date, self.current_date),
                };
                let segments = if self.is_demo {
                    build_demo_csv_segments(&self.snapshot, scope, self.current_date, &engine)
                } else {
                    self.store.load_effective_range_segments(start_d, end_d)
                };
                let csv = export_segments_csv_with_rules(&segments, &engine, &mut r);
                let stem = export_filename_stem("daydial-segments", scope, &self.snapshot);
                return Some(PendingSaveDialog::Csv {
                    owner: self.hwnd,
                    default_name: format!("{stem}.csv"),
                    content: csv,
                });
            }
            PanelAction::SaveConfig(cfg) => {
                let prev_lang = self.snapshot.config.language;
                let prev_ui_scale_pct = self.snapshot.config.ui_scale_pct;
                let prev_uia = self.snapshot.config.collector.enable_browser_uia;
                let prev_afk = self.snapshot.config.collector.idle_timeout_secs;
                let prev_titles = self.snapshot.config.collector.record_window_titles;
                let prev_goal = self.snapshot.config.collector.daily_deep_goal_secs;
                let prev_deep_min = self.snapshot.config.collector.deep_focus_min_secs;
                let prev_deep_grace = self.snapshot.config.collector.deep_focus_grace_secs;
                let prev_retention = self.snapshot.config.collector.retention_days;
                let prev_cap_vis = self.snapshot.config.capsule.visible;
                let prev_cap_mode = self.snapshot.config.capsule.display_mode;
                let prev_distract = self.snapshot.config.capsule.auto_surface_distraction_mins;
                let prev_stretch = self.snapshot.config.capsule.auto_surface_stretch_mins;
                let prev_temp = self.snapshot.config.capsule.auto_surface_temp_states;
                let prev_hotkeys = self.snapshot.config.hotkeys.clone();
                let prev_privacy = self.view.privacy_mode;
                self.snapshot.config = cfg;
                self.view.theme_mode = self.snapshot.config.theme;
                self.view.privacy_mode = self.snapshot.config.privacy_mode;
                self.view.is_en = self.snapshot.config.language.is_en();
                if self.snapshot.config.language != prev_lang {
                    let _ = self.fonts.sync_language(&self.factories, self.view.is_en);
                }
                if prev_privacy != self.view.privacy_mode {
                    self.handle_privacy_mode_changed();
                }
                self.sync_dwm_frame();
                if !self.persist_config_and_sync() {
                    return None;
                }
                if self.snapshot.config.ui_scale_pct != prev_ui_scale_pct {
                    self.queue_ui_scale_resize_if_needed();
                }
                let is_en = self.snapshot.config.language.is_en();
                if self.snapshot.config.ui_scale_pct != prev_ui_scale_pct {
                    if self.snapshot.config.is_ui_scale_auto() {
                        let os_pct = windows_text_scale_pct();
                        self.show_toast(if os_pct > 100 {
                            if is_en {
                                format!("UI scale set to Auto ({os_pct}% OS text)")
                            } else {
                                format!("界面缩放已恢复自动（系统文本 {os_pct}%）")
                            }
                        } else {
                            tr(is_en, "界面缩放已恢复自动", "UI scale set to Auto").to_string()
                        });
                    } else {
                        let pct = self
                            .snapshot
                            .config
                            .ui_scale_pct
                            .clamp(UI_SCALE_MIN_PCT, UI_SCALE_MAX_PCT);
                        self.show_toast(if is_en {
                            format!("UI scale set to {pct}%")
                        } else {
                            format!("界面缩放已设为 {pct}%")
                        });
                    }
                } else if self.snapshot.config.language != prev_lang {
                    self.reload_date(self.current_date);
                    if ui_set_toast && self.view.toast_text.is_some() {
                        self.arm_toast_timer();
                        self.invalidate();
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "界面语言已切换为中文",
                            "Language switched to English",
                        ));
                    }
                } else if self.snapshot.config.collector.daily_deep_goal_secs != prev_goal {
                    self.reload_date(self.current_date);
                    let hrs = (self.snapshot.config.collector.daily_deep_goal_secs / 3600).max(1);
                    self.show_toast(if is_en {
                        format!("Daily deep focus goal set to {hrs}h")
                    } else {
                        format!("已将每日深度目标调整为 {hrs} 小时")
                    });
                } else if self.snapshot.config.collector.deep_focus_min_secs != prev_deep_min {
                    let mins = (self.snapshot.config.collector.deep_focus_min_secs / 60).max(1);
                    self.reload_date(self.current_date);
                    self.show_toast(if is_en {
                        format!("Deep focus threshold set to {mins}m (history recalculated)")
                    } else {
                        format!("深度专注门槛已设为 {mins} 分钟（历史记录已实时重算）")
                    });
                } else if self.snapshot.config.collector.deep_focus_grace_secs != prev_deep_grace {
                    let g = self.snapshot.config.collector.deep_focus_grace_secs;
                    let lbl = if g >= 60 && g % 60 == 0 {
                        if is_en { format!("{}m", g / 60) } else { format!("{} 分钟", g / 60) }
                    } else if is_en {
                        format!("{g}s")
                    } else {
                        format!("{g} 秒")
                    };
                    self.reload_date(self.current_date);
                    self.show_toast(if is_en {
                        format!("Context-switch grace set to {lbl} (history recalculated)")
                    } else {
                        format!("切屏宽限期已设为 {lbl}（历史记录已实时重算）")
                    });
                } else if self.snapshot.config.collector.retention_days != prev_retention {
                    let d = self.snapshot.config.collector.retention_days;
                    if d == 0 {
                        self.show_toast(tr(
                            is_en,
                            "已关闭自动清理，永久保留本地记录",
                            "Auto-purge off · keeping all local history",
                        ));
                    } else {
                        self.show_toast(if is_en {
                            format!("Auto-retention set to last {d} days")
                        } else {
                            format!("已设为自动保留近 {d} 天历史记录")
                        });
                    }
                } else if self.snapshot.config.hotkeys != prev_hotkeys {
                    if self.snapshot.config.hotkeys.enabled {
                        self.show_toast(if is_en {
                            format!(
                                "Global shortcuts updated (Privacy {} · Focus {})",
                                self.snapshot.config.hotkeys.toggle_privacy,
                                self.snapshot.config.hotkeys.quick_focus
                            )
                        } else {
                            format!(
                                "已更新全局快捷键（脱敏 {} · 专注 {}）",
                                self.snapshot.config.hotkeys.toggle_privacy,
                                self.snapshot.config.hotkeys.quick_focus
                            )
                        });
                    } else {
                        self.show_toast(tr(is_en, "已关闭全局快捷键", "Global shortcuts disabled"));
                    }
                } else if self.snapshot.config.capsule.visible != prev_cap_vis {
                    if self.snapshot.config.capsule.visible {
                        self.show_toast(tr(is_en, "已开启常驻桌面浮条", "Always-on desktop pill enabled"));
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "已切回仅托盘静默模式（计时与提醒时仍自动露头）",
                            "Switched to tray-only mode (still surfaces on timers & nudges)",
                        ));
                    }
                } else if self.snapshot.config.capsule.display_mode != prev_cap_mode {
                    let mode_lbl = self.snapshot.config.capsule.display_mode.label(is_en);
                    self.show_toast(if is_en {
                        format!("Desktop pill metric set to \"{mode_lbl}\"")
                    } else {
                        format!("常驻浮条已切换为「{mode_lbl}」视角")
                    });
                } else if self.snapshot.config.capsule.auto_surface_distraction_mins != prev_distract {
                    let m = self.snapshot.config.capsule.auto_surface_distraction_mins;
                    if m == 0 {
                        self.show_toast(tr(is_en, "已关闭分心超时提醒", "Distraction nudge disabled"));
                    } else {
                        self.show_toast(if is_en {
                            format!("Pill will nudge after {m}m of continuous distraction")
                        } else {
                            format!("分心连续超过 {m} 分钟时将自动露头提醒")
                        });
                    }
                } else if self.snapshot.config.capsule.auto_surface_stretch_mins != prev_stretch {
                    let m = self.snapshot.config.capsule.auto_surface_stretch_mins;
                    if m == 0 {
                        self.show_toast(tr(is_en, "已关闭久坐用屏提醒", "Stretch reminder disabled"));
                    } else {
                        self.show_toast(if is_en {
                            format!("Stretch reminder set to {m}m of continuous screen time")
                        } else {
                            format!("连续用屏超过 {m} 分钟时将自动提醒休息")
                        });
                    }
                } else if self.snapshot.config.capsule.auto_surface_temp_states != prev_temp {
                    if self.snapshot.config.capsule.auto_surface_temp_states {
                        self.show_toast(tr(
                            is_en,
                            "已开启暂停与脱敏状态自动露头",
                            "Auto-surface on Pause & Redaction enabled",
                        ));
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "已关闭暂停与脱敏状态自动露头",
                            "Auto-surface on Pause & Redaction disabled",
                        ));
                    }
                } else if self.snapshot.config.collector.enable_browser_uia != prev_uia {
                    if self.snapshot.config.collector.enable_browser_uia {
                        self.show_toast(tr(
                            is_en,
                            "已开启浏览器地址栏域名读取（仅主机名，立即生效）",
                            "Browser domain capture enabled (hostname only, active now)",
                        ));
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "已关闭浏览器地址栏域名读取",
                            "Browser domain capture disabled",
                        ));
                    }
                } else if self.snapshot.config.collector.record_window_titles != prev_titles {
                    if self.snapshot.config.collector.record_window_titles {
                        self.show_toast(tr(is_en, "已开启窗口标题记录", "Window title logging enabled"));
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "已关闭原始窗口标题落盘（仍保留本地规则识别）",
                            "Raw window title logging off (local rule matching stays active)",
                        ));
                    }
                } else if self.snapshot.config.collector.idle_timeout_secs != prev_afk {
                    let mins = (self.snapshot.config.collector.idle_timeout_secs / 60).max(1);
                    self.show_toast(if is_en {
                        format!("Idle timeout set to {mins}m")
                    } else {
                        format!("已保存离开判定阈值（{mins} 分钟）")
                    });
                } else if ui_set_toast {
                    self.arm_toast_timer();
                    self.invalidate();
                } else {
                    self.show_toast(tr(is_en, "配置已保存", "Settings saved"));
                }
            }
            PanelAction::FocusTimerCmd(cmd) => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo {
                    let now_ts = Local::now().timestamp();
                    match cmd {
                        FocusTimerIpcCmd::StartFocus(mins) => {
                            let secs = mins.clamp(1, 180) * 60;
                            self.snapshot.daemon_runtime = Some(DaemonRuntimeState {
                                timer_phase: FocusTimerPhase::Focusing,
                                timer_remaining_secs: secs,
                                timer_total_secs: secs,
                                timer_ends_at_unix: Some(now_ts + secs as i64),
                                updated_at: now_ts,
                                ..DaemonRuntimeState::default()
                            });
                            self.show_toast(if is_en {
                                format!("Demo preview: started {mins}m focus timer")
                            } else {
                                format!("演示模式预览：已启动 {mins} 分钟专注倒计时")
                            });
                        }
                        FocusTimerIpcCmd::StartBreak(mins) => {
                            let secs = mins.clamp(1, 60) * 60;
                            self.snapshot.daemon_runtime = Some(DaemonRuntimeState {
                                timer_phase: FocusTimerPhase::Breaking,
                                timer_remaining_secs: secs,
                                timer_total_secs: secs,
                                timer_ends_at_unix: Some(now_ts + secs as i64),
                                updated_at: now_ts,
                                ..DaemonRuntimeState::default()
                            });
                            self.show_toast(if is_en {
                                format!("Demo preview: started {mins}m break timer")
                            } else {
                                format!("演示模式预览：已启动 {mins} 分钟休息倒计时")
                            });
                        }
                        FocusTimerIpcCmd::TogglePause => {
                            if let Some(ref mut rt) = self.snapshot.daemon_runtime {
                                if rt.timer_phase == FocusTimerPhase::Focusing {
                                    rt.timer_phase = FocusTimerPhase::Paused;
                                    self.show_toast(tr(
                                        is_en,
                                        "演示模式：已暂停专注倒计时",
                                        "Demo mode: focus timer paused",
                                    ));
                                } else if rt.timer_phase == FocusTimerPhase::Paused {
                                    rt.timer_phase = FocusTimerPhase::Focusing;
                                    self.show_toast(tr(
                                        is_en,
                                        "演示模式：已继续专注倒计时",
                                        "Demo mode: focus timer resumed",
                                    ));
                                }
                            }
                        }
                        FocusTimerIpcCmd::ExtendFocus(mins) => {
                            if let Some(ref mut rt) = self.snapshot.daemon_runtime {
                                let add = mins.clamp(1, 60) * 60;
                                rt.timer_phase = FocusTimerPhase::Focusing;
                                rt.timer_remaining_secs = rt.timer_remaining_secs.saturating_add(add);
                                rt.timer_total_secs = rt.timer_total_secs.saturating_add(add);
                            }
                            self.show_toast(if is_en {
                                format!("Demo mode: extended by {mins}m")
                            } else {
                                format!("演示模式：已延长 {mins} 分钟")
                            });
                        }
                        FocusTimerIpcCmd::Stop => {
                            self.snapshot.daemon_runtime = None;
                            self.show_toast(tr(
                                is_en,
                                "演示模式：已结束倒计时",
                                "Demo mode: timer stopped",
                            ));
                        }
                    }
                } else if send_daemon_focus_timer_cmd(cmd) {
                    let msg = match cmd {
                        FocusTimerIpcCmd::StartFocus(m) => {
                            if is_en { format!("Started {m}m focus sprint") } else { format!("已开启 {m} 分钟专注倒计时") }
                        }
                        FocusTimerIpcCmd::StartBreak(m) => {
                            if is_en { format!("Started {m}m break timer") } else { format!("已开启 {m} 分钟休息倒计时") }
                        }
                        FocusTimerIpcCmd::TogglePause => {
                            tr(is_en, "已切换专注倒计时暂停/继续", "Toggled focus timer pause/resume").to_string()
                        }
                        FocusTimerIpcCmd::ExtendFocus(m) => {
                            if is_en { format!("Extended focus sprint by {m}m") } else { format!("已延长当前专注 {m} 分钟") }
                        }
                        FocusTimerIpcCmd::Stop => {
                            tr(is_en, "已结束当前倒计时", "Stopped active timer").to_string()
                        }
                    };
                    self.show_toast(msg);
                } else {
                    self.show_toast(tr(
                        is_en,
                        "未检测到后台守护进程，请先运行 daydial.exe",
                        "Background daemon not running · start daydial.exe first",
                    ));
                }
            }
            PanelAction::SearchQuery { query, days } => {
                self.view.ui.search_query = query;
                self.view.ui.search_days = days;
                self.run_live_search();
                self.invalidate();
            }
            PanelAction::UndoOffline { start, end } => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(is_en, "演示模式不会更改记录", "Demo mode does not modify logs"));
                } else if self.view.privacy_mode {
                    self.show_toast(tr(
                        is_en,
                        "请先关闭脱敏再撤销补录",
                        "Disable Redaction before undoing an offline entry",
                    ));
                } else if self.store.undo_offline(self.current_date, start, end).is_ok() {
                    let _ = notify_daemon_rules_changed();
                    self.view.reset_day_filters();
                    self.reload_date(self.current_date);
                    self.show_toast(tr(
                        is_en,
                        "已撤销本段补录，原时段已恢复",
                        "Offline entry undone · original timeline restored",
                    ));
                } else {
                    self.show_toast(tr(
                        is_en,
                        "撤销失败，请刷新后检查该时段和目录权限",
                        "Undo failed · refresh and check folder permissions",
                    ));
                }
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
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式：已预览离线活动补录（未写入磁盘）",
                        "Demo mode: previewed offline entry (disk unchanged)",
                    ));
                } else if let Ok(d) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    let now_ts = Local::now().timestamp();
                    let ann = DayAnnotation::OfflineActivity {
                        v: 1,
                        id: format!("off-{}-{start_unix}", Local::now().timestamp_micros()),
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
                        self.reload_date(self.current_date);
                        self.show_toast(tr(
                            is_en,
                            "已补录离线活动（原采集日志保持只读）",
                            "Logged offline activity (raw capture log untouched)",
                        ));
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "保存离线补录失败，请检查数据目录权限",
                            "Failed to save offline entry · check folder permissions",
                        ));
                    }
                }
            }
            PanelAction::EditOfflineActivity {
                date,
                orig_start,
                orig_end,
                start_unix,
                end_unix,
                title,
                category,
                category_id,
                project,
            } => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式：已预览编辑离线活动（未写入磁盘）",
                        "Demo mode: previewed offline edit (disk unchanged)",
                    ));
                } else if self.view.privacy_mode {
                    self.show_toast(tr(
                        is_en,
                        "请先关闭脱敏再编辑离线活动",
                        "Disable Redaction before editing an offline entry",
                    ));
                } else if let Ok(d) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    let now_ts = Local::now().timestamp();
                    let updated = DayAnnotation::OfflineActivity {
                        v: 1,
                        id: format!("off-{}-{start_unix}", Local::now().timestamp_micros()),
                        s: start_unix,
                        e: end_unix,
                        title,
                        category,
                        category_id,
                        project,
                        note: None,
                        created_at: now_ts,
                    };
                    match self.store.edit_offline(d, orig_start, orig_end, updated) {
                        Ok(true) => {
                            let _ = notify_daemon_rules_changed();
                            self.view.reset_day_filters();
                            self.reload_date(self.current_date);
                            self.show_toast(tr(is_en, "已更新该离线活动", "Updated offline activity"));
                        }
                        Ok(false) => {
                            self.show_toast(tr(
                                is_en,
                                "原离线补录段已变更，请刷新后重试",
                                "Offline entry changed · please refresh and retry",
                            ));
                        }
                        Err(_) => {
                            self.show_toast(tr(
                                is_en,
                                "保存离线活动修改失败，请检查数据目录权限",
                                "Failed to save offline edit · check folder permissions",
                            ));
                        }
                    }
                }
            }
            PanelAction::SaveSegmentOverride {
                date,
                start_unix,
                end_unix,
                category,
                category_id,
                project,
                note,
            } => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式：已预览单段覆写/备注（未写入磁盘）",
                        "Demo mode: previewed block override/note (disk unchanged)",
                    ));
                } else if let Ok(d) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                    let now_ts = Local::now().timestamp();
                    let cleared_note = note.as_deref().is_some_and(|n| n.trim().is_empty());
                    let has_note = note.is_some();
                    let cleared_proj = project.as_deref().is_some_and(|p| p.trim().is_empty());
                    let has_proj = project.is_some();
                    let ann = DayAnnotation::SegmentOverride {
                        v: 1,
                        s: start_unix,
                        e: end_unix,
                        category,
                        category_id,
                        project,
                        note,
                        updated_at: now_ts,
                    };
                    if self.store.append_day_annotation(d, &ann).is_ok() {
                        let _ = notify_daemon_rules_changed();
                        self.reload_date(self.current_date);
                        if ui_set_toast && self.view.toast_text.is_some() {
                            self.arm_toast_timer();
                            self.invalidate();
                        } else if cleared_note {
                            self.show_toast(tr(is_en, "已清除该时段备注", "Cleared block note"));
                        } else if has_note {
                            self.show_toast(tr(is_en, "已保存该时段备注", "Saved block note"));
                        } else if cleared_proj {
                            self.show_toast(tr(is_en, "已清除该时段归属项目", "Cleared block project"));
                        } else if has_proj {
                            self.show_toast(tr(is_en, "已更新该时段归属项目", "Updated block project"));
                        } else {
                            self.show_toast(tr(is_en, "已更新该时段分类", "Updated block category"));
                        }
                    } else {
                        self.show_toast(tr(
                            is_en,
                            "保存时段覆写失败，请检查数据目录权限",
                            "Failed to save block override · check folder permissions",
                        ));
                    }
                }
            }
            PanelAction::UpsertProject {
                orig_name,
                name,
                category,
                category_id,
                sensitive,
                aliases,
            } => {
                let is_en = self.snapshot.config.language.is_en();
                let mut next_rules = self.snapshot.rules.clone();
                match apply_project_upsert_or_rename(
                    &mut next_rules,
                    orig_name.as_deref(),
                    &name,
                    category,
                    category_id,
                    sensitive,
                    aliases,
                ) {
                    Ok(renamed) => {
                        if self.is_demo {
                            self.demo_rules_edited = true;
                        }
                        self.snapshot.rules = next_rules;
                        let mut save_ok = true;
                        if !self.is_demo && !self.self_test {
                            save_ok = self.store.save_rules(&self.snapshot.rules).is_ok();
                            if save_ok {
                                let _ = notify_daemon_rules_changed();
                            }
                        }
                        self.reload_date(self.current_date);
                        if save_ok {
                            if renamed {
                                let old = orig_name.as_deref().unwrap_or("");
                                self.show_toast(if is_en {
                                    format!("Renamed project \"{old}\" to \"{name}\" & recalculated")
                                } else {
                                    format!("已将项目「{old}」重命名为「{name}」并实时重算")
                                });
                            } else {
                                self.show_toast(if is_en {
                                    format!("Saved project \"{name}\" & recalculated")
                                } else {
                                    format!("已保存项目「{name}」并实时重算")
                                });
                            }
                        } else {
                            self.show_toast(tr(
                                is_en,
                                "保存项目元数据失败，请检查数据目录权限",
                                "Failed to save project metadata · check folder permissions",
                            ));
                        }
                    }
                    Err(msg) => self.show_toast(msg),
                }
            }
            PanelAction::MergeProjects { source, target } => {
                let is_en = self.snapshot.config.language.is_en();
                let mut next_rules = self.snapshot.rules.clone();
                match merge_projects(&mut next_rules, &source, &target) {
                    Ok(()) => {
                        if self.is_demo {
                            self.demo_rules_edited = true;
                        }
                        self.snapshot.rules = next_rules;
                        let mut save_ok = true;
                        if !self.is_demo && !self.self_test {
                            save_ok = self.store.save_rules(&self.snapshot.rules).is_ok();
                            if save_ok {
                                let _ = notify_daemon_rules_changed();
                            }
                        }
                        self.reload_date(self.current_date);
                        if save_ok {
                            self.show_toast(if is_en {
                                format!("Merged \"{source}\" into \"{target}\" & recalculated")
                            } else {
                                format!("已将「{source}」归并到「{target}」并实时重算")
                            });
                        } else {
                            self.show_toast(tr(
                                is_en,
                                "保存项目合并失败，请检查数据目录权限",
                                "Failed to save project merge · check folder permissions",
                            ));
                        }
                    }
                    Err(msg) => self.show_toast(msg),
                }
            }
            PanelAction::BackupLocalData => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式预览：正式运行时将打包本地数据为 .zip",
                        "Demo preview: exports local data folder as a .zip archive in live mode",
                    ));
                } else {
                    let default_name = format!(
                        "daydial-backup-{}.zip",
                        Local::now().format("%Y-%m-%d")
                    );
                    return Some(PendingSaveDialog::BackupZip {
                        owner: self.hwnd,
                        default_name,
                    });
                }
            }
            PanelAction::PreviewPurgeApp(exe) => {
                if self.is_demo || self.self_test {
                    let secs = self
                        .view
                        .ui
                        .recorded_apps
                        .iter()
                        .find(|(e, _, _)| e.eq_ignore_ascii_case(&exe))
                        .map(|(_, _, s)| *s)
                        .unwrap_or(0);
                    self.view.ui.purge_preview = Some(PurgePreview {
                        files: usize::from(secs > 0),
                        segments: usize::from(secs > 0) * 12,
                        total_secs: secs,
                    });
                } else {
                    self.view.ui.purge_preview = Some(self.store.preview_purge_app(&exe));
                }
                self.invalidate();
            }
            PanelAction::ConfirmPurgeApp(exe) => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式不会清理本地事件文件",
                        "Demo mode does not purge local event files",
                    ));
                } else if self.view.privacy_mode {
                    self.show_toast(tr(
                        is_en,
                        "请先关闭脱敏再清理数据",
                        "Disable Redaction before purging data",
                    ));
                } else {
                    match self.store.purge_app(&exe) {
                        Ok((files, segs)) => {
                            let _ = notify_daemon_data_purged();
                            self.reload_date(self.current_date);
                            self.show_toast(if is_en {
                                format!("Purged {segs} segments of \"{exe}\" across {files} files")
                            } else {
                                format!("已从 {files} 个文件中清理「{exe}」的 {segs} 条记录")
                            });
                        }
                        Err(e) => self.show_toast(if is_en {
                            format!("App purge failed: {e}")
                        } else {
                            format!("按应用清理失败：{e}")
                        }),
                    }
                }
            }
            PanelAction::PreviewPurgeRetention(days) => {
                if self.is_demo || self.self_test {
                    self.view.ui.purge_preview = Some(PurgePreview::default());
                } else {
                    self.view.ui.purge_preview = Some(self.store.preview_purge_before_days(days));
                }
                self.invalidate();
            }
            PanelAction::ConfirmPurgeRetention(days) => {
                let is_en = self.snapshot.config.language.is_en();
                if self.is_demo || self.self_test {
                    self.show_toast(tr(
                        is_en,
                        "演示模式不会清理本地事件文件",
                        "Demo mode does not purge local event files",
                    ));
                } else if self.view.privacy_mode {
                    self.show_toast(tr(
                        is_en,
                        "请先关闭脱敏再清理数据",
                        "Disable Redaction before purging data",
                    ));
                } else {
                    match self.store.purge_before_days(days) {
                        Ok(removed) => {
                            let _ = notify_daemon_data_purged();
                            self.reload_date(self.current_date);
                            self.show_toast(if is_en {
                                format!("Purged {removed} history files older than {days} days")
                            } else {
                                format!("已清理超过 {days} 天的 {removed} 个历史文件")
                            });
                        }
                        Err(e) => self.show_toast(if is_en {
                            format!("Retention purge failed: {e}")
                        } else {
                            format!("按保留期清理失败：{e}")
                        }),
                    }
                }
            }
            PanelAction::LoadCustomRange { start, end } => {
                self.view.ui.custom_range_start = Some(start);
                self.view.ui.custom_range_end = Some(end);
                self.reload_custom_range_into_snapshot();
                self.invalidate();
            }
            PanelAction::OpenProjectDossier {
                project,
                window_days,
            } => {
                self.view.ui.dossier_open = true;
                self.view.ui.dossier_project = project;
                self.view.ui.dossier_window_days = window_days.clamp(7, 365);
                self.view.ui.dossier_scroll = 0.0;
                self.reload_open_dossier();
                self.invalidate();
            }
            PanelAction::ShowToast(msg) => {
                self.show_toast(msg);
            }
            PanelAction::SaveRules(rules) => {
                let is_en = self.snapshot.config.language.is_en();
                let prev_cats = self.snapshot.rules.categories.clone();
                let prev_builtin_total = self.snapshot.rules.rules.iter().filter(|r| r.builtin).count();
                let prev_builtin_enabled = self
                    .snapshot
                    .rules
                    .rules
                    .iter()
                    .filter(|r| r.builtin && r.enabled)
                    .count();
                let next_builtin_total = rules.rules.iter().filter(|r| r.builtin).count();
                let next_builtin_enabled = rules
                    .rules
                    .iter()
                    .filter(|r| r.builtin && r.enabled)
                    .count();
                let inferred_toast = if !ui_set_toast {
                    let mut toast_redactor =
                        Redactor::new(self.view.privacy_mode, self.snapshot.config.language);
                    if prev_builtin_total > 1 && next_builtin_total == 0 {
                        tr(
                            is_en,
                            "已清空全部内置规则（保留自定义规则，底部可随时恢复）",
                            "Cleared all built-in rules (custom rules kept; restore anytime below)",
                        )
                        .to_string()
                    } else if next_builtin_total > prev_builtin_total + 1 {
                        tr(
                            is_en,
                            "已恢复内置默认规则并实时重算",
                            "Restored built-in default rules & recalculated",
                        )
                        .to_string()
                    } else if prev_builtin_total == next_builtin_total
                        && prev_builtin_enabled > 1
                        && next_builtin_enabled == 0
                    {
                        tr(
                            is_en,
                            "已全部停用内置规则并实时重算",
                            "Disabled all built-in rules & recalculated",
                        )
                        .to_string()
                    } else if prev_builtin_total == next_builtin_total
                        && prev_builtin_enabled == 0
                        && next_builtin_enabled > 1
                    {
                        tr(
                            is_en,
                            "已全部启用内置规则并实时重算",
                            "Enabled all built-in rules & recalculated",
                        )
                        .to_string()
                    } else if rules.categories.len() > prev_cats.len() {
                        rules
                            .categories
                            .iter()
                            .find(|c| !prev_cats.iter().any(|p| p.id == c.id))
                            .map(|c| {
                                let disp = toast_redactor.category_name(c);
                                if is_en {
                                    format!("Created category \"{disp}\" & recalculated")
                                } else {
                                    format!("已创建自定义分类「{disp}」并实时重算")
                                }
                            })
                            .unwrap_or_else(|| {
                                tr(is_en, "已创建自定义分类并实时重算", "Created category & recalculated")
                                    .to_string()
                            })
                    } else if rules.categories.len() < prev_cats.len() {
                        tr(is_en, "已删除自定义分类并实时重算", "Deleted custom category & recalculated")
                            .to_string()
                    } else if let Some(toggled) = rules.categories.iter().find(|c| {
                        prev_cats
                            .iter()
                            .find(|p| p.id == c.id)
                            .is_some_and(|p| p.hidden != c.hidden)
                    }) {
                        let disp = toast_redactor.category_name(toggled);
                        if toggled.hidden {
                            if is_en {
                                format!("Hid category \"{disp}\" (history preserved)")
                            } else {
                                format!("已隐藏内置分类「{disp}」（历史记录保留）")
                            }
                        } else if is_en {
                            format!("Restored category \"{disp}\"")
                        } else {
                            format!("已恢复显示分类「{disp}」")
                        }
                    } else if rules.categories != prev_cats {
                        tr(is_en, "已更新分类配置并实时重算", "Updated categories & recalculated")
                            .to_string()
                    } else if rules.focus_groups != self.snapshot.rules.focus_groups {
                        tr(is_en, "已更新专注组合并实时重算", "Updated Focus Groups & recalculated")
                            .to_string()
                    } else {
                        tr(is_en, "已保存规则并实时重算", "Saved rules & recalculated").to_string()
                    }
                } else {
                    String::new()
                };
                if self.view.mode == PanelMode::Popover
                    && self.view.active_tab == DashboardTab::Projects
                {
                    self.transition_mode(PanelMode::Expanded, Some(DashboardTab::Projects));
                }
                if self.is_demo {
                    self.demo_rules_edited = true;
                }
                self.snapshot.rules = rules;
                let mut save_ok = true;
                if !self.is_demo && !self.self_test {
                    save_ok = self.store.save_rules(&self.snapshot.rules).is_ok();
                    if save_ok {
                        let _ = notify_daemon_rules_changed();
                    }
                }
                self.reload_date(self.current_date);
                let has_live_ui_toast = ui_set_toast
                    && self.view.toast_text.is_some()
                    && self
                        .view
                        .ui
                        .toast_until
                        .is_none_or(|u| u > Instant::now());
                if !save_ok {
                    self.show_toast(tr(
                        is_en,
                        "保存规则文件失败，请检查数据目录权限",
                        "Failed to save rules.json · check folder permissions",
                    ));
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
                let is_en = self.snapshot.config.language.is_en();
                if !open_external_url(GITHUB_REPO_URL) {
                    self.show_toast(tr(
                        is_en,
                        "无法打开浏览器，请手动访问 github.com/Yanagi42/daydial",
                        "Could not open browser · visit github.com/Yanagi42/daydial",
                    ));
                }
            }
            PanelAction::OpenGithubIssues => {
                let is_en = self.snapshot.config.language.is_en();
                if !open_external_url(GITHUB_ISSUES_URL) {
                    self.show_toast(tr(
                        is_en,
                        "无法打开浏览器，请手动访问 github.com/Yanagi42/daydial/issues",
                        "Could not open browser · visit github.com/Yanagi42/daydial/issues",
                    ));
                }
            }
            PanelAction::ToggleAutostart => {
                let next = if self.is_demo || self.self_test {
                    !self.snapshot.config.autostart
                } else {
                    !is_autostart_enabled()
                };
                self.apply_autostart(next);
            }
            PanelAction::SetAutostart(enable) => {
                self.apply_autostart(enable);
            }
            PanelAction::OpenDemo => {
                let is_en = self.snapshot.config.language.is_en();
                self.is_demo = true;
                self.demo_rules_edited = false;
                self.snapshot.rules = Default::default();
                self.reload_date(default_demo_date());
                self.show_toast(tr(
                    is_en,
                    "已载入 20 周演示数据（零写入）",
                    "Loaded 20-week demo dataset (read-only)",
                ));
            }
            PanelAction::PickFolder(target) => {
                if self.view.privacy_mode {
                    let is_en = self.snapshot.config.language.is_en();
                    self.show_toast(tr(
                        is_en,
                        "隐私模式下不可浏览本地目录，请先按 P 解锁",
                        "Unlock Privacy Mode (P) before browsing local folders",
                    ));
                    return None;
                }
                return Some(PendingSaveDialog::PickFolder {
                    target,
                    owner: self.hwnd,
                    editor_generation: self.view.ui.editor_generation,
                });
            }
            PanelAction::OpenFolderRuleDraft {
                app_exe,
                category_id,
            } => {
                if self.view.mode == PanelMode::Popover {
                    self.transition_mode(PanelMode::Expanded, Some(DashboardTab::Projects));
                    self.view
                        .open_folder_rule_draft(&app_exe, &category_id, &self.snapshot);
                }
                if ui_set_toast || self.view.toast_text.is_some() {
                    self.arm_toast_timer();
                }
                self.invalidate();
            }
            PanelAction::OpenFocusGroupDraft {
                app_exe,
                domain,
                display_name,
            } => {
                if self.view.mode == PanelMode::Popover {
                    self.transition_mode(PanelMode::Expanded, Some(DashboardTab::Projects));
                    let _ = self.view.open_focus_group_draft(
                        &app_exe,
                        domain.as_deref(),
                        &display_name,
                        &self.snapshot,
                    );
                }
                if ui_set_toast || self.view.toast_text.is_some() {
                    self.arm_toast_timer();
                }
                self.invalidate();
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

#[inline]
fn effective_dpi_to_scale(dpi: f32) -> f32 {
    (dpi / 96.0).max(0.75)
}

fn centered_window_rect_for_work(
    work: RECT,
    window_dpi: f32,
    ui_scale: f32,
) -> (i32, i32, i32, i32) {
    let eff_dpi = (window_dpi * ui_scale.clamp(0.75, 2.5)).max(72.0);
    let scale = (eff_dpi / 96.0).max(0.75);
    let avail_w = (work.right - work.left).max(640);
    let avail_h = (work.bottom - work.top).max(480);
    let client_w = (DEFAULT_W_DIP * scale).round() as i32;
    let client_h = (DEFAULT_H_DIP * scale).round() as i32;
    let (outer_w, outer_h) = outer_window_size_for_client_px(
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        WINDOW_EX_STYLE::default(),
        window_dpi,
        client_w,
        client_h,
    );
    let ww = outer_w.min((avail_w as f32 * 0.94) as i32).max(640);
    let wh = outer_h.min((avail_h as f32 * 0.92) as i32).max(480);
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
                let (win_dpi, eff_scale, is_popover) = with_panel(|p| {
                    (
                        p.window_dpi(),
                        (p.dpi() / 96.0).max(0.75),
                        p.view.mode == PanelMode::Popover,
                    )
                })
                .unwrap_or_else(|| {
                    let d = (window_dpi_scale(hwnd) * 96.0 * PANEL_BASE_SCALE).max(72.0);
                    (d / PANEL_BASE_SCALE, (d / 96.0).max(0.75), false)
                });
                if is_popover {
                    mmi.ptMinTrackSize.x = (360.0 * eff_scale).round() as i32;
                    mmi.ptMinTrackSize.y = (420.0 * eff_scale).round() as i32;
                } else {
                    let min_cw = (MIN_W_DIP * eff_scale).round() as i32;
                    let min_ch = (MIN_H_DIP * eff_scale).round() as i32;
                    let (outer_w, outer_h) = outer_window_size_for_client_px(
                        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                        WINDOW_EX_STYLE::default(),
                        win_dpi,
                        min_cw,
                        min_ch,
                    );
                    let mut wrc = RECT::default();
                    let work = if GetWindowRect(hwnd, &mut wrc).is_ok() {
                        let (_, w) = monitor_and_work_for_point(
                            (wrc.left + wrc.right) / 2,
                            (wrc.top + wrc.bottom) / 2,
                        );
                        w
                    } else {
                        get_work_area(0)
                    };
                    let max_min_w = ((work.right - work.left) as f32 * 0.94).round() as i32;
                    let max_min_h = ((work.bottom - work.top) as f32 * 0.92).round() as i32;
                    mmi.ptMinTrackSize.x = outer_w.min(max_min_w.max(640));
                    mmi.ptMinTrackSize.y = outer_h.min(max_min_h.max(480));
                }
            }
            LRESULT(0)
        }
        WM_SIZE => {
            with_panel(|p| p.invalidate());
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let _ = refresh_windows_text_scale_pct();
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
        WM_SETTINGCHANGE => {
            let text_pct = refresh_windows_text_scale_pct();
            let (sync_req, resize_rect) = with_panel(|p| {
                let target_scale = p.snapshot.config.effective_panel_scale(text_pct);
                if (target_scale - p.applied_ui_scale).abs() >= 0.001 {
                    p.queue_ui_scale_resize_if_needed();
                    let req = p.build_rule_edit_sync_request(p.dpi());
                    (req, p.pending_window_pos.take())
                } else {
                    (None, None)
                }
            })
            .unwrap_or((None, None));
            apply_pending_window_pos(hwnd, resize_rect);
            if let Some(req) = sync_req {
                sync_native_edit_control(req);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut core::ffi::c_void);
            if let Some(light) = with_panel(|p| p.view.theme_mode.is_light()) {
                if let Some((bg, fg, brush)) = with_rule_edit(|ed| {
                    // Only ensure the background brush here; never send `WM_SETFONT` inside
                    // `WM_CTLCOLOREDIT` because `fRedraw=TRUE` can re-enter `WM_CTLCOLOREDIT`.
                    ed.ensure_brush(light);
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
                            p.view.ui.search_hits.clear();
                            if SetTimer(hwnd, TIMER_SEARCH, 180, None) == 0 {
                                p.run_live_search();
                            }
                            p.invalidate();
                        } else if p.view.ui.rule_search_open {
                            p.view.ui.rules_scroll = 0.0;
                            p.invalidate();
                        } else if p.view.ui.settings_subpage == SettingsSubpage::FocusGroups
                            && (p.view.ui.focus_group_selector_open
                                || p.view.ui.focus_group_name_open)
                        {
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
                let scale = p.dpi_scale();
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
            let (captured, pending, resize_rect) = with_panel(|p| {
                let scale = p.dpi_scale();
                let x_dip = x_px / scale;
                let y_dip = y_px / scale;
                if p.view.on_mouse_down(x_dip, y_dip) {
                    p.ribbon_captured = true;
                    p.invalidate();
                    return (true, None, None);
                }
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_click(x_dip, y_dip, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                let dialog = p.handle_action(act, ui_set_toast);
                (false, dialog, p.pending_window_pos.take())
            })
            .unwrap_or((false, None, None));
            apply_pending_window_pos(hwnd, resize_rect);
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
            let (was_captured, pending, resize_rect) = with_panel(|p| {
                if !p.ribbon_captured {
                    return (false, None, None);
                }
                p.ribbon_captured = false;
                let scale = p.dpi_scale();
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_mouse_up(x_px / scale, y_px / scale, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                let dialog = p.handle_action(act, ui_set_toast);
                (true, dialog, p.pending_window_pos.take())
            })
            .unwrap_or((false, None, None));
            if was_captured {
                let _ = ReleaseCapture();
            }
            apply_pending_window_pos(hwnd, resize_rect);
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
            let (pending, needs_edit_sync, resize_rect) = with_panel(|p| {
                let was_edit = p.view.ui.active_text_editor_open();
                let prev_toast = p.view.toast_text.clone();
                let prev_until = p.view.ui.toast_until;
                let act = p.view.on_key_down(vk, ctrl, &p.snapshot);
                let ui_set_toast = p.view.toast_text.is_some()
                    && (p.view.toast_text != prev_toast || p.view.ui.toast_until != prev_until);
                let dialog = p.handle_action(act, ui_set_toast);
                let now_edit = p.view.ui.active_text_editor_open();
                (
                    dialog,
                    was_edit != now_edit || p.view.ui.search_open,
                    p.pending_window_pos.take(),
                )
            })
            .unwrap_or((None, false, None));
            apply_pending_window_pos(hwnd, resize_rect);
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
                    } else {
                        p.refresh_live_view();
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
            } else if wparam.0 == TIMER_SEARCH {
                let _ = KillTimer(hwnd, TIMER_SEARCH);
                with_panel(|p| {
                    if p.view.ui.search_open {
                        p.run_live_search();
                        p.invalidate();
                    }
                });
            } else if wparam.0 == TIMER_LIVE_REFRESH {
                with_panel(PanelHostState::refresh_live_view);
            } else if wparam.0 == TIMER_FOCUS_TICK {
                with_panel(PanelHostState::tick_focus_runtime);
            }
            LRESULT(0)
        }
        WM_APP_SYNC_CONFIG => {
            let (sync_req, needs_immediate_paint, resize_rect) = with_panel(|p| {
                if !p.is_demo {
                    let prev_privacy = p.view.privacy_mode;
                    let prev_en = p.view.is_en;
                    let prev_ui_scale = p.applied_ui_scale;
                    let mut cfg = p.store.load_config();
                    cfg.autostart = is_autostart_enabled();
                    if !p.self_test {
                        cfg.language = cfg.language.resolve(is_os_ui_english());
                    }
                    p.view.theme_mode = cfg.theme;
                    p.view.privacy_mode = cfg.privacy_mode;
                    p.view.is_en = cfg.language.is_en();
                    p.snapshot.config = cfg;
                    let priv_changed = prev_privacy != p.view.privacy_mode;
                    let lang_changed = prev_en != p.view.is_en;
                    let scale_changed = (p
                        .snapshot
                        .config
                        .effective_panel_scale(windows_text_scale_pct())
                        - prev_ui_scale)
                        .abs()
                        >= 0.001;
                    if lang_changed {
                        let _ = p.fonts.sync_language(&p.factories, p.view.is_en);
                    }
                    if priv_changed {
                        p.handle_privacy_mode_changed();
                    }
                    if scale_changed {
                        p.queue_ui_scale_resize_if_needed();
                    }
                    p.sync_dwm_frame();
                    p.invalidate();
                    let req = if priv_changed || lang_changed || scale_changed {
                        p.build_rule_edit_sync_request(p.dpi())
                    } else {
                        None
                    };
                    return (
                        req,
                        priv_changed || lang_changed || scale_changed,
                        p.pending_window_pos.take(),
                    );
                }
                (None, false, None)
            })
            .unwrap_or((None, false, None));
            apply_pending_window_pos(hwnd, resize_rect);
            if let Some(req) = sync_req {
                sync_native_edit_control(req);
            }
            if needs_immediate_paint {
                // SAFETY: `hwnd` is the live panel window; called strictly outside `PANEL` borrow
                // so immediate `WM_PAINT` refreshes the redacted/localized D2D frame and search hits.
                let _ = UpdateWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_DATA_UPDATED => {
            with_panel(|p| {
                if !p.is_demo {
                    p.reload_date(p.current_date);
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
                    p.reload_date(target_date);
                }
                if p.view.privacy_mode {
                    let is_en = p.snapshot.config.language.is_en();
                    p.show_toast(tr(
                        is_en,
                        "请先关闭脱敏再补录",
                        "Disable Redaction before logging offline activity",
                    ));
                    return;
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
            let _ = KillTimer(hwnd, TIMER_SEARCH);
            let _ = KillTimer(hwnd, TIMER_FOCUS_TICK);
            RULE_EDIT.with(|cell| {
                if let Ok(mut edit) = cell.try_borrow_mut() {
                    edit.hwnd = HWND(std::ptr::null_mut());
                    edit.visible = false;
                    edit.edit_kind = None;
                }
            });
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
    let opt_lang = opts.lang;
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
        let resolved_lang = if self_test {
            opt_lang.unwrap_or(cfg.language)
        } else {
            opt_lang.unwrap_or(cfg.language).resolve(is_os_ui_english())
        };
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
            let mut s = build_demo_snapshot(date, theme, privacy);
            s.config.language = resolved_lang;
            s.config.ui_scale_pct = cfg.ui_scale_pct;
            s
        } else {
            let mut s = store_bg.load_dashboard_snapshot(date, true);
            if date != Local::now().date_naive() || !crate::ipc::is_daemon_running() {
                s.live = None;
            }
            s.config.theme = theme;
            s.config.privacy_mode = privacy;
            s.config.language = resolved_lang;
            s.config.autostart = autostart_now;
            if privacy {
                s.app_paths.clear();
                s.app_path_dict.clear();
                s.detected_library_dirs.clear();
            } else if !self_test {
                s.detected_library_dirs = probe_local_library_folders();
            }
            s
        };
        let dwrite_init = init_dwrite_and_fonts_bg_for_lang(resolved_lang.is_en());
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

        let init_text_pct = refresh_windows_text_scale_pct();
        let initial_boot_scale =
            PANEL_BASE_SCALE * (init_text_pct.clamp(100, UI_SCALE_MAX_PCT) as f32 / 100.0);
        let (wx, wy, ww, wh) = if initial_popover {
            popover_rect_near_tray(
                cursor_pos,
                target_work,
                target_monitor,
                (target_dpi * initial_boot_scale).max(72.0),
                POPOVER_W_DIP,
                POPOVER_H_DIP,
            )
        } else {
            centered_window_rect_for_work(target_work, target_dpi, initial_boot_scale)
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
        let init_dpi = (window_dpi_scale(hwnd) * 96.0 * initial_boot_scale).max(72.0);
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
        let init_ui_scale = snapshot.config.effective_panel_scale(init_text_pct);

        // Honor saved monitor preference (when cursor was unavailable) AND any manual scale override
        // before showing the window so Frame 1 opens at the exact scaled dimensions without flashing.
        if !used_cursor && !initial_popover && snapshot.config.capsule.monitor_index != 0 {
            let mon_work = get_work_area(snapshot.config.capsule.monitor_index);
            let (mcx, mcy) = monitor_work_center(mon_work);
            let mdpi = dpi_for_point(mcx, mcy).max(96.0);
            let (mx, my, mw, mh) = centered_window_rect_for_work(mon_work, mdpi, init_ui_scale);
            let _ = SetWindowPos(hwnd, None, mx, my, mw, mh, SWP_NOZORDER | SWP_NOACTIVATE);
        } else if (init_ui_scale - initial_boot_scale).abs() >= 0.001 {
            let (mx, my, mw, mh) = if initial_popover {
                popover_rect_near_tray(
                    cursor_pos,
                    target_work,
                    target_monitor,
                    (target_dpi * init_ui_scale).max(72.0),
                    POPOVER_W_DIP,
                    POPOVER_H_DIP,
                )
            } else {
                centered_window_rect_for_work(target_work, target_dpi, init_ui_scale)
            };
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
        init_view.is_en = snapshot.config.language.is_en();
        if opts.offline_log && !self_test && !init_privacy {
            init_view.set_tab(DashboardTab::Today);
            panel_today::open_offline_log_sheet(&snapshot, &mut init_view.ui, opts.offline_span);
        }

        let init_probed_libs = if demo || init_privacy || self_test {
            None
        } else {
            Some(snapshot.detected_library_dirs.clone())
        };

        let mut state = PanelHostState {
            hwnd,
            factories,
            fonts,
            surface,
            view: init_view,
            snapshot,
            store: DataStore::new(dir),
            current_date,
            last_calendar_date: Local::now().date_naive(),
            is_demo: demo,
            demo_rules_edited: false,
            probed_library_dirs: init_probed_libs,
            applied_ui_scale: init_ui_scale,
            pending_window_pos: None,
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
        if !demo && !crate::ipc::is_daemon_running() {
            state.snapshot.daemon_runtime = None;
        }
        state.refresh_recorded_apps();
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
                    for lang in [LanguageMode::Zh, LanguageMode::En] {
                        p.snapshot.config.language = lang;
                        p.view.is_en = lang.is_en();
                        let _ = p.fonts.sync_language(&p.factories, p.view.is_en);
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
        let _ = SetTimer(hwnd, TIMER_FOCUS_TICK, 1_000, None);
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
                            let act = p.view.on_key_down(VK_ESCAPE.0, false, &p.snapshot);
                            if !p.view.ui.active_text_editor_open() {
                                let _ = SetFocus(p.hwnd);
                            }
                            let _ = p.handle_action(act, false);
                        });
                        // Repaint immediately outside `PANEL` borrow so `sync_native_edit_control`
                        // either hides the native EDIT or re-mounts it onto the preserved parent form.
                        let _ = UpdateWindow(hwnd);
                        continue;
                    }
                    if vk == VK_RETURN.0 {
                        let latest_text = with_rule_edit(|ed| ed.read_text());
                        let (pending, resize_rect) = with_panel(|p| {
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
                            let dialog = p.handle_action(act, ui_set_toast);
                            (dialog, p.pending_window_pos.take())
                        })
                        .unwrap_or((None, None));
                        apply_pending_window_pos(hwnd, resize_rect);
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
        assert!(ui.search_open);
        assert!(ui.search_query.is_empty() && ui.search_hits.is_empty());

        // When search is closed on privacy change, stale hits must also be cleared
        ui.search_open = false;
        apply_privacy_transition_to_ui(&mut ui, true);
        assert!(ui.search_hits.is_empty());
    }

    #[test]
    fn export_filename_stem_encodes_daily_weekly_and_custom_date_ranges() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        snap.date = "2026-12-01".into();
        if let Some(ref mut w) = snap.period_week {
            w.start_date = "2026-11-30".into();
            w.end_date = "2026-12-06".into();
        }
        snap.period_custom = Some(daydial_core::model::PeriodSummary {
            scope: PeriodScope::Custom,
            start_date: "2026-11-18".into(),
            end_date: "2026-12-01".into(),
            ..Default::default()
        });

        assert_eq!(
            export_filename_stem("daydial-report", ReportScope::Daily, &snap),
            "daydial-report-2026-12-01"
        );
        assert_eq!(
            export_filename_stem("daydial-report", ReportScope::Weekly, &snap),
            "daydial-report-week-2026-11-30_2026-12-06"
        );
        assert_eq!(
            export_filename_stem("daydial-card", ReportScope::Custom, &snap),
            "daydial-card-range-2026-11-18_2026-12-01"
        );
    }

    #[test]
    fn project_rename_migrates_old_name_to_alias_without_spawning_duplicate_project() {
        let mut snap = build_demo_snapshot(default_demo_date(), ThemeMode::Paper, false);
        let orig_count = snap.rules.projects.len();
        assert!(snap.rules.projects.iter().any(|p| p.name == "daydial-rs"));

        let renamed = apply_project_upsert_or_rename(
            &mut snap.rules,
            Some("daydial-rs"),
            "DayDial-Desktop",
            Category::DesignWriting,
            Some("design_writing".into()),
            true,
            vec!["daydial-ui".into()],
        )
        .expect("rename succeeds");
        assert!(renamed);
        assert_eq!(
            snap.rules.projects.len(),
            orig_count,
            "renaming an existing project must not leave a duplicate row"
        );
        assert!(
            !snap.rules.projects.iter().any(|p| p.name.eq_ignore_ascii_case("daydial-rs")),
            "old project name must be removed from projects list"
        );
        let target = snap
            .rules
            .projects
            .iter()
            .find(|p| p.name == "DayDial-Desktop")
            .expect("new project name exists");
        assert!(target.sensitive);
        assert_eq!(target.category, Category::DesignWriting);
        assert!(
            target.aliases.iter().any(|a| a == "daydial-rs"),
            "old project name must become an alias of the renamed project"
        );
        assert!(target.aliases.iter().any(|a| a == "daydial-ui"));
        assert!(
            snap.rules
                .rules
                .iter()
                .all(|r| r.assign_project.as_deref() != Some("daydial-rs")),
            "rules targeting old project name must be rewritten to new name"
        );
    }

    #[test]
    fn demo_csv_segments_span_multiple_days_for_weekly_and_custom_scopes() {
        let anchor = default_demo_date();
        let mut snap = build_demo_snapshot(anchor, ThemeMode::Paper, false);
        snap.period_custom = Some(build_demo_range_summary(
            anchor - chrono::Duration::days(13),
            anchor,
            &snap.rules,
        ));
        let engine = RuleEngine::from_config(snap.rules.clone());

        let daily_segs = build_demo_csv_segments(&snap, ReportScope::Daily, anchor, &engine);
        let weekly_segs = build_demo_csv_segments(&snap, ReportScope::Weekly, anchor, &engine);
        let custom_segs = build_demo_csv_segments(&snap, ReportScope::Custom, anchor, &engine);

        assert!(!daily_segs.is_empty());
        assert!(
            weekly_segs.len() > daily_segs.len(),
            "weekly demo CSV must include prior active days in the week"
        );
        assert!(
            custom_segs.len() > weekly_segs.len(),
            "14-day custom demo CSV must include all active days across the 14-day range"
        );
    }

    #[test]
    fn sub_100_ui_scale_pointer_conversion_matches_d2d_dpi_without_drift() {
        let mut cfg = daydial_core::model::AppConfig::default();
        for pct in [80u16, 85u16, 95u16, 100u16, 125u16, 200u16] {
            cfg.ui_scale_pct = pct;
            let eff_dpi = (96.0_f32 * cfg.effective_panel_scale(100)).max(72.0);
            let render_scale = eff_dpi / 96.0;
            let pointer_scale = effective_dpi_to_scale(eff_dpi);
            assert!(
                (pointer_scale - render_scale).abs() < 1e-6,
                "pct={pct}: pointer scale {pointer_scale} drifted from D2D render scale {render_scale}"
            );
            // Round-trip a button at DIP (920, 40) through physical pixels back to DIP
            let px_x = 920.0 * render_scale;
            let px_y = 40.0 * render_scale;
            assert!(((px_x / pointer_scale) - 920.0).abs() < 1e-4);
            assert!(((px_y / pointer_scale) - 40.0).abs() < 1e-4);
        }
    }
}
