//! Pure CPU-SDF + 2×-supersampled GDI Focus Capsule renderer (`UpdateLayeredWindow`).
//!
//! Strictly ZERO Direct2D / DirectWrite / WIC / WARP imports so the resident daemon
//! stays at ~4–5 MB working set with zero GPU/WARP threadpools.

use std::f32::consts::PI;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::sync::OnceLock;

use daydial_core::model::{
    CapsuleConfig, CapsuleDisplayMode, CapsuleStatus, Category, DockAnchor, FocusTimerPhase,
    LanguageMode, LiveCapsuleState, ThemeMode,
};
use crate::widgets::tr;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, ExtTextOutW,
    GdiFlush, GetTextExtentPoint32W, GetTextFaceW, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    ETO_CLIPPED, ETO_OPAQUE, FF_DONTCARE, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT,
    HGDIOBJ, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, SetForegroundWindow, TrackPopupMenu,
    UpdateLayeredWindow, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, ULW_ALPHA,
};

use crate::platform::{snap_dragged_pill_pos, to_wide_null};
use crate::theme::{theme_for, ColorF, Theme};

pub const SHADOW_PAD_DIP: f32 = 10.0;
pub const PILL_H_STD_DIP: f32 = 32.0;
pub const PILL_H_MINI_DIP: f32 = 30.0;
pub const PILL_W_MIN_DIP: f32 = 168.0;
pub const PILL_W_MAX_DIP: f32 = 218.0;
pub const PEEK_W_DIP: f32 = 96.0;
pub const PEEK_H_DIP: f32 = 9.0;
pub const TOOLTIP_W_DIP: f32 = 246.0;
pub const TOOLTIP_H_DIP: f32 = 76.0;

// Menu command IDs
const CMD_OPEN_DASHBOARD: u32 = 2001;
const CMD_COPY_DAILY_MD: u32 = 2002;
const CMD_TOGGLE_PRIVACY: u32 = 2003;
const CMD_OFFLINE_LOG: u32 = 2004;
const CMD_DOCK_BASE: u32 = 2010; // 2010..2014
const CMD_TOGGLE_TOP_AUTO_HIDE: u32 = 2020;
const CMD_TOGGLE_COMPACT: u32 = 2021;
const CMD_TOGGLE_HIDE_FULLSCREEN: u32 = 2022;
const CMD_TOGGLE_THEME: u32 = 2023;
const CMD_TOGGLE_VISIBLE: u32 = 2024;
const CMD_TOGGLE_AUTOSTART: u32 = 2025;
const CMD_TOGGLE_PAUSE: u32 = 2026;
const CMD_OPEN_DATA_DIR: u32 = 2027;
const CMD_PAUSE_30M: u32 = 2028;
const CMD_PAUSE_60M: u32 = 2029;
const CMD_PAUSE_INDEFINITE: u32 = 2030;
const CMD_RESUME_TRACKING: u32 = 2031;
const CMD_FOCUS_25M: u32 = 2040;
const CMD_FOCUS_45M: u32 = 2041;
const CMD_FOCUS_60M: u32 = 2042;
const CMD_BREAK_5M: u32 = 2043;
const CMD_FOCUS_EXTEND_10M: u32 = 2044;
const CMD_FOCUS_STOP: u32 = 2045;
const CMD_SNOOZE_NUDGE: u32 = 2046;
const CMD_DISPLAY_GOAL: u32 = 2047;
const CMD_DISPLAY_ACTIVITY: u32 = 2048;
const CMD_OPEN_GITHUB: u32 = 2049;
const CMD_FOCUS_TOGGLE_PAUSE: u32 = 2050;
const CMD_FOCUS_EXTEND_5M: u32 = 2051;
const CMD_QUIT: u32 = 2099;

/// Actions returned from the capsule/tray right-click context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapsuleAction {
    OpenDashboard,
    OpenOfflineLog(Option<(i64, i64)>),
    CopyDailyMarkdown,
    TogglePrivacy,
    SetDock(DockAnchor),
    SetDisplayMode(CapsuleDisplayMode),
    ToggleTopAutoHide,
    ToggleCompact,
    ToggleHideFullscreen,
    ToggleTheme,
    ToggleCapsuleVisible,
    ToggleAutostart,
    TogglePause,
    PauseForMinutes(u32),
    PauseIndefinite,
    ResumeTracking,
    StartFocusTimer(u32),
    StartBreakTimer(u32),
    TogglePauseFocusTimer,
    ExtendFocusTimer(u32),
    StopFocusTimer,
    SnoozeNudge,
    OpenDataDir,
    OpenGithubRepo,
    Quit,
}

/// Dynamic runtime flags passed into the tray/capsule context menu builder.
#[derive(Debug, Clone, Copy, Default)]
pub struct ContextMenuState {
    pub theme_mode: ThemeMode,
    pub language: LanguageMode,
    pub privacy_mode: bool,
    pub autostart: bool,
    pub is_packaged_msix: bool,
    pub paused: bool,
    pub pause_remaining_secs: Option<u32>,
    pub timer_phase: FocusTimerPhase,
    pub timer_remaining_secs: u32,
    pub active_nudge: bool,
    pub recent_away_span: Option<(i64, i64)>,
}

/// Lightweight drag-vs-click state machine for the floating Focus Capsule window.
#[derive(Debug, Default, Clone, Copy)]
pub struct CapsuleDragTracker {
    pub active: bool,
    pub dragging: bool,
    start_cursor: (i32, i32),
    start_win_pos: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragReleaseOutcome {
    Clicked,
    Moved {
        snapped_anchor: Option<DockAnchor>,
        custom_pos: Option<(i32, i32)>,
    },
    None,
}

impl CapsuleDragTracker {
    pub fn begin(&mut self, cursor: (i32, i32), win_pos: (i32, i32)) {
        self.active = true;
        self.dragging = false;
        self.start_cursor = cursor;
        self.start_win_pos = win_pos;
    }

    /// Returns updated `(win_x, win_y)` once cursor moves past the 4px drag threshold.
    pub fn update(&mut self, cursor: (i32, i32)) -> Option<(i32, i32)> {
        if !self.active {
            return None;
        }
        let dx = cursor.0 - self.start_cursor.0;
        let dy = cursor.1 - self.start_cursor.1;
        if !self.dragging && (dx.abs() >= 4 || dy.abs() >= 4) {
            self.dragging = true;
        }
        if self.dragging {
            Some((self.start_win_pos.0 + dx, self.start_win_pos.1 + dy))
        } else {
            None
        }
    }

    pub fn finish(
        &mut self,
        work: RECT,
        current_pos: (i32, i32),
        px_w: i32,
        px_h: i32,
        shadow_px: i32,
        scale: f32,
    ) -> DragReleaseOutcome {
        if !self.active {
            return DragReleaseOutcome::None;
        }
        let was_dragging = self.dragging;
        self.active = false;
        self.dragging = false;
        if !was_dragging {
            DragReleaseOutcome::Clicked
        } else {
            let (snapped_anchor, custom_pos) =
                snap_dragged_pill_pos(work, current_pos, px_w, px_h, shadow_px, scale);
            DragReleaseOutcome::Moved {
                snapped_anchor,
                custom_pos,
            }
        }
    }

    pub fn cancel(&mut self) {
        self.active = false;
        self.dragging = false;
    }
}

// ============================================================================
// Pure-CPU Premultiplied BGRA SDF Surface + 2× Supersampled GDI Text
// ============================================================================

const UTF16_STACK: usize = 64;

#[inline]
fn with_utf16<R>(text: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    let mut stack = [0u16; UTF16_STACK];
    let mut len = 0usize;
    let mut overflow = false;
    for u in text.encode_utf16() {
        if len < UTF16_STACK {
            stack[len] = u;
            len += 1;
        } else {
            overflow = true;
            break;
        }
    }
    if !overflow {
        f(&stack[..len])
    } else {
        let heap: Vec<u16> = text.encode_utf16().collect();
        f(&heap)
    }
}

unsafe fn create_bgra_dib_with_bits(
    dc: HDC,
    width_px: i32,
    height_px: i32,
) -> Result<(HBITMAP, *mut u32)> {
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = width_px;
    bi.bmiHeader.biHeight = -height_px;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut core::ffi::c_void = ptr::null_mut();
    let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    if bits.is_null() {
        let _ = DeleteObject(bmp);
        return Err(windows::core::Error::from_win32());
    }
    Ok((bmp, bits as *mut u32))
}

static GDI_FONT_INDICES: OnceLock<(usize, usize)> = OnceLock::new();

fn ui_family_by_idx(idx: usize) -> PCWSTR {
    match idx {
        0 => w!("Segoe UI Variable Text"),
        1 => w!("Segoe UI"),
        _ => w!("Microsoft YaHei UI"),
    }
}

fn mono_family_by_idx(idx: usize) -> PCWSTR {
    match idx {
        0 => w!("Cascadia Mono"),
        1 => w!("Cascadia Code"),
        _ => w!("Consolas"),
    }
}

/// # Safety
/// `dc` must be a valid GDI memory device context handle.
unsafe fn pick_gdi_family_idx(dc: HDC, candidates: &[(&str, PCWSTR)], fallback_idx: usize) -> usize {
    let mut face_buf = [0u16; 64];
    for (idx, &(expected, wide)) in candidates.iter().enumerate() {
        let hf = CreateFontW(
            -16,
            0,
            0,
            0,
            FW_MEDIUM.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            ANTIALIASED_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            wide,
        );
        if !hf.0.is_null() {
            let prev = SelectObject(dc, hf);
            let n = GetTextFaceW(dc, Some(&mut face_buf));
            let _ = SelectObject(dc, prev);
            let _ = DeleteObject(hf);
            if n > 0 {
                let actual = String::from_utf16_lossy(&face_buf[..(n as usize).saturating_sub(1)]);
                if actual.eq_ignore_ascii_case(expected) {
                    return idx;
                }
            }
        }
    }
    fallback_idx
}

/// # Safety
/// `dc` must be a valid GDI memory device context handle.
unsafe fn resolved_gdi_families(dc: HDC) -> (PCWSTR, PCWSTR) {
    let &(ui_idx, mono_idx) = GDI_FONT_INDICES.get_or_init(|| {
        let ui = pick_gdi_family_idx(
            dc,
            &[
                ("Segoe UI Variable Text", w!("Segoe UI Variable Text")),
                ("Segoe UI", w!("Segoe UI")),
                ("Microsoft YaHei UI", w!("Microsoft YaHei UI")),
            ],
            2,
        );
        let mono = pick_gdi_family_idx(
            dc,
            &[
                ("Cascadia Mono", w!("Cascadia Mono")),
                ("Cascadia Code", w!("Cascadia Code")),
                ("Consolas", w!("Consolas")),
            ],
            2,
        );
        (ui, mono)
    });
    (ui_family_by_idx(ui_idx), mono_family_by_idx(mono_idx))
}

#[derive(Clone, Copy)]
enum CapsuleFontKind {
    UiLabel,
    UiSmall,
    MonoTimer,
}

struct CpuCapsuleSurface {
    dc: HDC,
    bmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u32,
    width_px: i32,
    height_px: i32,
    dpi: f32,

    text_dc: HDC,
    text_bmp: HBITMAP,
    text_old: HGDIOBJ,
    text_bits: *mut u32,
    text_w: i32,
    text_h: i32,

    ui_family: PCWSTR,
    mono_family: PCWSTR,
    font_ui_label_2x: HFONT,
    font_ui_small_2x: HFONT,
    font_mono_timer_2x: HFONT,
    font_dpi_i: i32,
}

impl CpuCapsuleSurface {
    /// Creates memory DCs and scaled GDI fonts without allocating any DIB bitmaps yet,
    /// allowing callers to measure text and compute exact pixel dimensions before the first DIB alloc.
    fn new_unallocated(dpi: f32) -> Result<Self> {
        // SAFETY: `CreateCompatibleDC(HDC::default())` creates an owned screen-compatible memory DC.
        // On partial failure we destroy `dc` before returning. `resolved_gdi_families` receives a
        // valid memory DC (`text_dc`). All bitmap/pointer fields start null until `resize`/`ensure_text_strip`.
        unsafe {
            let dc = CreateCompatibleDC(HDC::default());
            if dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let text_dc = CreateCompatibleDC(HDC::default());
            if text_dc.is_invalid() {
                let _ = DeleteDC(dc);
                return Err(windows::core::Error::from_win32());
            }
            SetBkMode(text_dc, TRANSPARENT);
            SetBkColor(text_dc, COLORREF(0x0000_0000));
            SetTextColor(text_dc, COLORREF(0x00FF_FFFF));

            let (ui_family, mono_family) = resolved_gdi_families(text_dc);

            let mut surf = Self {
                dc,
                bmp: HBITMAP::default(),
                old_obj: HGDIOBJ::default(),
                bits: ptr::null_mut(),
                width_px: 0,
                height_px: 0,
                dpi,
                text_dc,
                text_bmp: HBITMAP::default(),
                text_old: HGDIOBJ::default(),
                text_bits: ptr::null_mut(),
                text_w: 0,
                text_h: 0,
                ui_family,
                mono_family,
                font_ui_label_2x: HFONT::default(),
                font_ui_small_2x: HFONT::default(),
                font_mono_timer_2x: HFONT::default(),
                font_dpi_i: 0,
            };
            surf.ensure_fonts(dpi);
            Ok(surf)
        }
    }

    fn new(width_px: i32, height_px: i32, dpi: f32) -> Result<Self> {
        let mut surf = Self::new_unallocated(dpi)?;
        surf.resize(width_px, height_px, dpi)?;
        Ok(surf)
    }

    fn ensure_fonts(&mut self, dpi: f32) {
        let dpi_i = dpi.round().max(72.0) as i32;
        if self.font_dpi_i == dpi_i && !self.font_mono_timer_2x.0.is_null() {
            return;
        }
        let scale = dpi / 96.0;
        let make_font = |dip_h: f32, weight: i32, fam: PCWSTR| unsafe {
            let h2 = -((dip_h * scale * 2.0).round() as i32).max(14);
            CreateFontW(
                h2,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                ANTIALIASED_QUALITY.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                fam,
            )
        };
        unsafe {
            for hf in [
                self.font_ui_label_2x,
                self.font_ui_small_2x,
                self.font_mono_timer_2x,
            ] {
                if !hf.0.is_null() {
                    let _ = DeleteObject(hf);
                }
            }
            self.font_ui_label_2x = make_font(12.0, FW_MEDIUM.0 as i32, self.ui_family);
            self.font_ui_small_2x = make_font(10.5, FW_NORMAL.0 as i32, self.ui_family);
            self.font_mono_timer_2x = make_font(12.0, FW_SEMIBOLD.0 as i32, self.mono_family);
        }
        self.font_dpi_i = dpi_i;
    }

    fn resize(&mut self, width_px: i32, height_px: i32, dpi: f32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        self.dpi = dpi;
        self.ensure_fonts(dpi);
        if self.bmp.0.is_null() || self.width_px != w || self.height_px != h {
            // SAFETY: `self.dc` is an owned valid memory DC. `create_bgra_dib_with_bits` returns a
            // top-down 32bpp DIB with `w * h` valid `u32` pixels in `new_bits`. When replacing an
            // existing DIB, `SelectObject` returns the prior owned DIB which we immediately delete;
            // on first bind we preserve the DC's original stock object in `self.old_obj` for `Drop`.
            unsafe {
                let (new_bmp, new_bits) = create_bgra_dib_with_bits(self.dc, w, h)?;
                let prev = SelectObject(self.dc, new_bmp);
                if self.bmp.0.is_null() {
                    self.old_obj = prev;
                } else {
                    let _ = DeleteObject(prev);
                }
                self.bmp = new_bmp;
                self.bits = new_bits;
                self.width_px = w;
                self.height_px = h;
            }
        }
        Ok(())
    }

    /// Lazily allocates (or resizes) a compact 2× text scratch DIB sized to a single drawn text
    /// strip rather than the entire `2w × 2h` window, cutting tooltip & contact-sheet RAM 4×–15×.
    fn ensure_text_strip(&mut self, need_w: i32, need_h: i32) -> bool {
        let req_w = need_w.max(2);
        let req_h = need_h.max(2);
        if !self.text_bmp.0.is_null()
            && self.text_w >= req_w
            && self.text_h >= req_h
            && self.text_w <= req_w + 256
            && self.text_h <= req_h + 128
        {
            return true;
        }
        // SAFETY: `self.text_dc` is an owned valid memory DC. On success, `nbits` points to
        // `req_w * req_h` valid `u32` pixels owned by `nb` and selected into `self.text_dc`.
        // Prior owned `text_bmp` is deselected and deleted; original stock bitmap stays in `text_old`.
        unsafe {
            let Ok((nb, nbits)) = create_bgra_dib_with_bits(self.text_dc, req_w, req_h) else {
                return false;
            };
            let prev_t = SelectObject(self.text_dc, nb);
            if self.text_bmp.0.is_null() {
                self.text_old = prev_t;
            } else {
                let _ = DeleteObject(prev_t);
            }
            self.text_bmp = nb;
            self.text_bits = nbits;
            self.text_w = req_w;
            self.text_h = req_h;
        }
        true
    }

    fn font_handle(&self, kind: CapsuleFontKind) -> HFONT {
        match kind {
            CapsuleFontKind::UiLabel => self.font_ui_label_2x,
            CapsuleFontKind::UiSmall => self.font_ui_small_2x,
            CapsuleFontKind::MonoTimer => self.font_mono_timer_2x,
        }
    }

    fn measure_text_dip(&self, text: &str, kind: CapsuleFontKind) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let scale = (self.dpi / 96.0).max(0.5);
        let hf = self.font_handle(kind);
        with_utf16(text, |wide| unsafe {
            let prev = SelectObject(self.text_dc, hf);
            let mut sz = SIZE::default();
            let ok = GetTextExtentPoint32W(self.text_dc, wide, &mut sz).as_bool();
            let _ = SelectObject(self.text_dc, prev);
            if ok && sz.cx > 0 {
                (sz.cx as f32 / (2.0 * scale)).ceil()
            } else {
                (text.chars().count() as f32 * 7.4).ceil()
            }
        })
    }

    fn truncate_to_width_dip(&self, text: &str, kind: CapsuleFontKind, max_w: f32) -> String {
        if self.measure_text_dip(text, kind) <= max_w {
            return text.to_string();
        }
        let ellipsis = "…";
        let ell_w = self.measure_text_dip(ellipsis, kind);
        let target = (max_w - ell_w).max(8.0);
        let mut out = String::new();
        for ch in text.chars() {
            out.push(ch);
            if self.measure_text_dip(&out, kind) > target {
                out.pop();
                break;
            }
        }
        out.push('…');
        out
    }

    fn clear_transparent(&mut self) {
        if self.bits.is_null() || self.width_px <= 0 || self.height_px <= 0 {
            return;
        }
        // SAFETY: `self.bits` was allocated by `create_bgra_dib_with_bits` with `width_px * height_px` `u32` elements.
        unsafe {
            std::slice::from_raw_parts_mut(self.bits, (self.width_px * self.height_px) as usize)
                .fill(0);
        }
    }

    fn fill_solid_bg(&mut self, col: ColorF) {
        if self.bits.is_null() || self.width_px <= 0 || self.height_px <= 0 {
            return;
        }
        let a = (col.a.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let r = ((col.r * col.a).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let g = ((col.g * col.a).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let b = ((col.b * col.a).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let px = (a << 24) | (r.min(a) << 16) | (g.min(a) << 8) | b.min(a);
        // SAFETY: `self.bits` was allocated by `create_bgra_dib_with_bits` with `width_px * height_px` `u32` elements.
        unsafe {
            std::slice::from_raw_parts_mut(self.bits, (self.width_px * self.height_px) as usize)
                .fill(px);
        }
    }

    fn fill_rect_dip(&mut self, x0: f32, y0: f32, w: f32, h: f32, col: ColorF) {
        let s = self.dpi / 96.0;
        let ix0 = (x0 * s).floor().max(0.0) as i32;
        let iy0 = (y0 * s).floor().max(0.0) as i32;
        let ix1 = ((x0 + w) * s).ceil().min(self.width_px as f32) as i32;
        let iy1 = ((y0 + h) * s).ceil().min(self.height_px as f32) as i32;
        for py in iy0..iy1 {
            for px in ix0..ix1 {
                self.blend_px(px, py, col, 1.0);
            }
        }
    }

    /// Nearly-invisible (`alpha = 1/255`) hit-test band for top-edge auto-hide expansion.
    fn fill_hit_band(&mut self, x0: f32, y0: f32, w: f32, h: f32) {
        let s = self.dpi / 96.0;
        let ix0 = (x0 * s).floor().max(0.0) as i32;
        let iy0 = (y0 * s).floor().max(0.0) as i32;
        let ix1 = ((x0 + w) * s).ceil().min(self.width_px as f32) as i32;
        let iy1 = ((y0 + h) * s).ceil().min(self.height_px as f32) as i32;
        unsafe {
            for py in iy0..iy1 {
                let row = self.bits.add((py * self.width_px) as usize);
                for px in ix0..ix1 {
                    let dst = row.add(px as usize);
                    if (*dst >> 24) == 0 {
                        *dst = 0x0100_0000;
                    }
                }
            }
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, col: ColorF, cov: f32) {
        if x < 0 || y < 0 || x >= self.width_px || y >= self.height_px {
            return;
        }
        let sa = (col.a * cov).clamp(0.0, 1.0);
        if sa <= 1.0 / 512.0 {
            return;
        }
        let idx = (y * self.width_px + x) as usize;
        let dst = unsafe { *self.bits.add(idx) };
        let da = ((dst >> 24) & 0xFF) as f32 * (1.0 / 255.0);
        let dr = ((dst >> 16) & 0xFF) as f32 * (1.0 / 255.0);
        let dg = ((dst >> 8) & 0xFF) as f32 * (1.0 / 255.0);
        let db = (dst & 0xFF) as f32 * (1.0 / 255.0);
        let inv = 1.0 - sa;
        let oa = (sa + da * inv).clamp(0.0, 1.0);
        let or = (col.r * sa + dr * inv).clamp(0.0, oa);
        let og = (col.g * sa + dg * inv).clamp(0.0, oa);
        let ob = (col.b * sa + db * inv).clamp(0.0, oa);
        let pa = (oa * 255.0 + 0.5) as u32;
        let pr = ((or * 255.0 + 0.5) as u32).min(pa);
        let pg = ((og * 255.0 + 0.5) as u32).min(pa);
        let pb = ((ob * 255.0 + 0.5) as u32).min(pa);
        unsafe {
            *self.bits.add(idx) = (pa << 24) | (pr << 16) | (pg << 8) | pb;
        }
    }

    #[inline]
    fn sdf_round_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, rad: f32) -> f32 {
        let r = rad.min(hx).min(hy).max(0.0);
        let qx = (px - cx).abs() - (hx - r);
        let qy = (py - cy).abs() - (hy - r);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_soft_shadow_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rad: f32,
        blur_dip: f32,
        col: ColorF,
    ) {
        let s = self.dpi / 96.0;
        let cx = (x + w * 0.5) * s;
        let cy = (y + h * 0.5) * s;
        let hx = (w * 0.5) * s;
        let hy = (h * 0.5) * s;
        let r = rad * s;
        let blur = (blur_dip * s).max(1.0);
        let x0 = ((x - blur_dip) * s).floor().max(0.0) as i32;
        let y0 = ((y - blur_dip) * s).floor().max(0.0) as i32;
        let x1 = ((x + w + blur_dip) * s).ceil().min(self.width_px as f32) as i32;
        let y1 = ((y + h + blur_dip) * s).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let d = Self::sdf_round_box(fx, fy, cx, cy, hx, hy, r);
                if d < blur {
                    let t = ((blur - d) / (blur + 1.0)).clamp(0.0, 1.0);
                    let smooth = t * t * (3.0 - 2.0 * t);
                    self.blend_px(px, py, col, smooth);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_round_rect_vgrad(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rad: f32,
        top: ColorF,
        bot: ColorF,
    ) {
        let s = self.dpi / 96.0;
        let cx = (x + w * 0.5) * s;
        let cy = (y + h * 0.5) * s;
        let hx = (w * 0.5) * s;
        let hy = (h * 0.5) * s;
        let r = rad * s;
        let y_top_px = y * s;
        let inv_h_px = 1.0 / (h * s).max(1.0);
        let x0 = (x * s - 1.5).floor().max(0.0) as i32;
        let y0 = (y * s - 1.5).floor().max(0.0) as i32;
        let x1 = ((x + w) * s + 1.5).ceil().min(self.width_px as f32) as i32;
        let y1 = ((y + h) * s + 1.5).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let t = ((fy - y_top_px) * inv_h_px).clamp(0.0, 1.0);
            let col = ColorF {
                r: top.r + (bot.r - top.r) * t,
                g: top.g + (bot.g - top.g) * t,
                b: top.b + (bot.b - top.b) * t,
                a: top.a + (bot.a - top.a) * t,
            };
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let d = Self::sdf_round_box(fx, fy, cx, cy, hx, hy, r);
                if d < 0.75 {
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rad: f32,
        col: ColorF,
        stroke_dip: f32,
    ) {
        let s = self.dpi / 96.0;
        let cx = (x + w * 0.5) * s;
        let cy = (y + h * 0.5) * s;
        let hx = (w * 0.5) * s;
        let hy = (h * 0.5) * s;
        let r = rad * s;
        let half_sw = (stroke_dip * s * 0.5).max(0.35);
        let pad = half_sw + 1.5;
        let x0 = (x * s - pad).floor().max(0.0) as i32;
        let y0 = (y * s - pad).floor().max(0.0) as i32;
        let x1 = ((x + w) * s + pad).ceil().min(self.width_px as f32) as i32;
        let y1 = ((y + h) * s + pad).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let d = Self::sdf_round_box(fx, fy, cx, cy, hx, hy, r).abs();
                if d < half_sw + 0.75 {
                    let cov = (half_sw + 0.5 - d).clamp(0.0, 1.0);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx_dip: f32, cy_dip: f32, r_dip: f32, col: ColorF) {
        let s = self.dpi / 96.0;
        let cx = cx_dip * s;
        let cy = cy_dip * s;
        let r = r_dip * s;
        let x0 = (cx - r - 1.5).floor().max(0.0) as i32;
        let y0 = (cy - r - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + r + 1.5).ceil().min(self.width_px as f32) as i32;
        let y1 = (cy + r + 1.5).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let d = dx.hypot(dy) - r;
                if d < 0.75 {
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx_dip: f32, cy_dip: f32, r_dip: f32, stroke_dip: f32, col: ColorF) {
        let s = self.dpi / 96.0;
        let cx = cx_dip * s;
        let cy = cy_dip * s;
        let r = r_dip * s;
        let half_sw = (stroke_dip * s * 0.5).max(0.4);
        let pad = r + half_sw + 1.5;
        let x0 = (cx - pad).floor().max(0.0) as i32;
        let y0 = (cy - pad).floor().max(0.0) as i32;
        let x1 = (cx + pad).ceil().min(self.width_px as f32) as i32;
        let y1 = (cy + pad).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let d = (dx.hypot(dy) - r).abs() - half_sw;
                if d < 0.75 {
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    fn draw_line_aa(
        &mut self,
        x0_dip: f32,
        y0_dip: f32,
        x1_dip: f32,
        y1_dip: f32,
        col: ColorF,
        width_dip: f32,
    ) {
        let s = self.dpi / 96.0;
        let ax = x0_dip * s;
        let ay = y0_dip * s;
        let bx = x1_dip * s;
        let by = y1_dip * s;
        let half_w = (width_dip * s * 0.5).max(0.4);
        let pad = half_w + 1.5;
        let min_x = (ax.min(bx) - pad).floor().max(0.0) as i32;
        let max_x = (ax.max(bx) + pad).ceil().min(self.width_px as f32) as i32;
        let min_y = (ay.min(by) - pad).floor().max(0.0) as i32;
        let max_y = (ay.max(by) + pad).ceil().min(self.height_px as f32) as i32;
        let abx = bx - ax;
        let aby = by - ay;
        let len2 = abx * abx + aby * aby;
        for py in min_y..max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..max_x {
                let fx = px as f32 + 0.5;
                let t = if len2 > 1e-6 {
                    (((fx - ax) * abx + (fy - ay) * aby) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dx = fx - (ax + abx * t);
                let dy = fy - (ay + aby * t);
                let d = dx.hypot(dy) - half_w;
                if d < 0.75 {
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    /// Crisp analytical SDF padlock icon (`7 × 8 DIP`) for Privacy Mode `P`.
    fn draw_lock_sdf(&mut self, cx: f32, cy: f32, col: ColorF) {
        // Upper shackle half-ring
        let s = self.dpi / 96.0;
        let scx = cx * s;
        let scy = (cy - 1.3) * s;
        let r = 2.0 * s;
        let half_sw = (1.15 * s * 0.5).max(0.45);
        let pad = r + half_sw + 1.5;
        let x0 = (scx - pad).floor().max(0.0) as i32;
        let y0 = (scy - pad).floor().max(0.0) as i32;
        let x1 = (scx + pad).ceil().min(self.width_px as f32) as i32;
        let y1 = (scy + 0.5).ceil().min(self.height_px as f32) as i32;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - scy;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - scx;
                let d = (dx.hypot(dy) - r).abs() - half_sw;
                if d < 0.75 {
                    self.blend_px(px, py, col, (0.5 - d).clamp(0.0, 1.0));
                }
            }
        }
        // Solid lock body
        self.fill_round_rect_vgrad(cx - 3.3, cy - 1.0, 6.6, 5.0, 1.2, col, col);
    }

    /// Crisp analytical SDF 2-bar pause glyph (`⏸`, `6.2 × 7.4 DIP`) for `CapsuleStatus::Paused`.
    /// Unmistakably distinct from `Idle`'s hollow circle (`○`) at a glance.
    fn draw_pause_sdf(&mut self, cx: f32, cy: f32, col: ColorF) {
        let bar_w = 2.1_f32;
        let bar_h = 7.4_f32;
        let gap = 2.0_f32;
        let y0 = cy - bar_h * 0.5;
        let x_left = cx - gap * 0.5 - bar_w;
        let x_right = cx + gap * 0.5;
        self.fill_round_rect_vgrad(x_left, y0, bar_w, bar_h, 0.75, col, col);
        self.fill_round_rect_vgrad(x_right, y0, bar_w, bar_h, 0.75, col, col);
    }

    /// Renders grayscale-AA text via 2× supersampled GDI `ExtTextOutW` + 2×2 box downsample
    /// using a compact lazily-allocated single-line scratch DIB strip.
    #[allow(clippy::too_many_arguments)]
    fn draw_text_2x(
        &mut self,
        text: &str,
        kind: CapsuleFontKind,
        x_dip: f32,
        y_dip: f32,
        w_dip: f32,
        h_dip: f32,
        col: ColorF,
        is_dark_bg: bool,
    ) {
        if text.is_empty()
            || w_dip <= 0.0
            || h_dip <= 0.0
            || self.bits.is_null()
            || self.width_px <= 0
            || self.height_px <= 0
        {
            return;
        }
        let s2 = (self.dpi / 96.0) * 2.0;
        let max_x2 = self.width_px * 2;
        let max_y2 = self.height_px * 2;
        let bx0 = ((x_dip * s2).floor() as i32).clamp(0, max_x2);
        let by0 = ((y_dip * s2).floor() as i32).clamp(0, max_y2);
        let bx1 = (((x_dip + w_dip) * s2).ceil() as i32).clamp(bx0, max_x2);
        let by1 = (((y_dip + h_dip) * s2).ceil() as i32).clamp(by0, max_y2);
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }

        // Align scratch origin to even 2× canvas coordinates so 2×2 downsample matches `(px, py)` exactly.
        let ox2 = bx0 & !1;
        let oy2 = by0 & !1;
        let rw = ((bx1 - ox2) + 1) & !1;
        let rh = ((by1 - oy2) + 1) & !1;
        if rw <= 0 || rh <= 0 || !self.ensure_text_strip(rw, rh) || self.text_bits.is_null() {
            return;
        }

        let lx0 = bx0 - ox2;
        let ly0 = by0 - oy2;
        let lx1 = bx1 - ox2;
        let ly1 = by1 - oy2;
        let tw = self.text_w as usize;

        // Zero any 1-px outer border inside `(0..rw, 0..rh)` outside `clip_rc` so odd `bx0`/`by0`/`bx1`/`by1`
        // never pick up stale pixels from a prior text draw.
        // SAFETY: `ensure_text_strip(rw, rh)` guarantees `self.text_bits` is non-null with
        // `self.text_w >= rw` and `self.text_h >= rh`, and `rw >= 2`, `rh >= 2`.
        unsafe {
            if ly0 > 0 {
                std::slice::from_raw_parts_mut(self.text_bits, rw as usize).fill(0);
            }
            if ly1 < rh {
                let last_row = self.text_bits.add((rh as usize - 1) * tw);
                std::slice::from_raw_parts_mut(last_row, rw as usize).fill(0);
            }
            if lx0 > 0 {
                for y in 0..rh as usize {
                    *self.text_bits.add(y * tw) = 0;
                }
            }
            if lx1 < rw {
                let col_x = rw as usize - 1;
                for y in 0..rh as usize {
                    *self.text_bits.add(y * tw + col_x) = 0;
                }
            }
        }

        let hf = self.font_handle(kind);
        let clip_rc = RECT {
            left: lx0,
            top: ly0,
            right: lx1,
            bottom: ly1,
        };
        with_utf16(text, |wide| unsafe {
            let prev = SelectObject(self.text_dc, hf);
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(self.text_dc, wide, &mut sz);
            let ty2 = (y_dip * s2 + ((h_dip * s2) - sz.cy as f32) * 0.5).round() as i32 - oy2;
            let tx2 = (x_dip * s2).round() as i32 - ox2;
            let _ = ExtTextOutW(
                self.text_dc,
                tx2,
                ty2,
                ETO_OPAQUE | ETO_CLIPPED,
                Some(&clip_rc),
                PCWSTR(wide.as_ptr()),
                wide.len() as u32,
                None,
            );
            let _ = SelectObject(self.text_dc, prev);
            let _ = GdiFlush();
        });

        let dx0 = (ox2 / 2).clamp(0, self.width_px);
        let dy0 = (oy2 / 2).clamp(0, self.height_px);
        let dx1 = ((bx1 + 1) / 2).clamp(dx0, self.width_px);
        let dy1 = ((by1 + 1) / 2).clamp(dy0, self.height_px);
        let gamma = if is_dark_bg { 0.86_f32 } else { 0.92_f32 };
        for py in dy0..dy1 {
            let sy0 = (py * 2 - oy2) as usize;
            let sy1 = sy0 + 1;
            let row0 = sy0 * tw;
            let row1 = sy1 * tw;
            for px in dx0..dx1 {
                let sx0 = (px * 2 - ox2) as usize;
                let sx1 = sx0 + 1;
                // SAFETY: `dy0 = oy2/2`, `dx0 = ox2/2`, `dy1 <= (by1+1)/2`, `dx1 <= (bx1+1)/2`,
                // and `rh = ((by1 - oy2) + 1) & !1 <= self.text_h`, `rw = ((bx1 - ox2) + 1) & !1 <= self.text_w`,
                // so `sy1 < rh <= text_h` and `sx1 < rw <= text_w`.
                let sum = unsafe {
                    ((*self.text_bits.add(row0 + sx0)) & 0xFF)
                        + ((*self.text_bits.add(row0 + sx1)) & 0xFF)
                        + ((*self.text_bits.add(row1 + sx0)) & 0xFF)
                        + ((*self.text_bits.add(row1 + sx1)) & 0xFF)
                };
                if sum > 0 {
                    let cov = (sum as f32 * (1.0 / 1020.0)).powf(gamma);
                    self.blend_px(px, py, col, cov);
                }
            }
        }
    }

    fn as_bgra_vec(&self) -> Vec<u8> {
        if self.bits.is_null() || self.width_px <= 0 || self.height_px <= 0 {
            return Vec::new();
        }
        let bytes = (self.width_px * self.height_px * 4) as usize;
        // SAFETY: `self.bits` points to `width_px * height_px * 4` valid initialized bytes.
        unsafe { std::slice::from_raw_parts(self.bits as *const u8, bytes).to_vec() }
    }

    fn present_to_layered(&self, hwnd: HWND, x: i32, y: i32) {
        if self.bmp.0.is_null() || self.width_px <= 0 || self.height_px <= 0 {
            return;
        }
        let dst_pt = POINT { x, y };
        let sz = SIZE {
            cx: self.width_px,
            cy: self.height_px,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                hwnd,
                HDC::default(),
                Some(&dst_pt),
                Some(&sz),
                self.dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for CpuCapsuleSurface {
    fn drop(&mut self) {
        // SAFETY: Every non-null `HFONT` / `HBITMAP` / `HDC` is exclusively owned by `self`.
        // Prior stock objects (`text_old` / `old_obj`) are restored before deleting owned bitmaps and DCs.
        unsafe {
            for hf in [
                self.font_ui_label_2x,
                self.font_ui_small_2x,
                self.font_mono_timer_2x,
            ] {
                if !hf.0.is_null() {
                    let _ = DeleteObject(hf);
                }
            }
            if !self.text_bmp.0.is_null() {
                if !self.text_old.0.is_null() {
                    let _ = SelectObject(self.text_dc, self.text_old);
                }
                let _ = DeleteObject(self.text_bmp);
            }
            if !self.text_dc.0.is_null() {
                let _ = DeleteDC(self.text_dc);
            }
            if !self.bmp.0.is_null() {
                if !self.old_obj.0.is_null() {
                    let _ = SelectObject(self.dc, self.old_obj);
                }
                let _ = DeleteObject(self.bmp);
            }
            if !self.dc.0.is_null() {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

// ============================================================================
// Capsule Geometry & State Painting Helpers
// ============================================================================

fn fmt_capsule_dur(secs: u32) -> String {
    if secs == 0 {
        "0m".to_string()
    } else if secs < 60 {
        "<1m".to_string()
    } else {
        let mins = (secs + 30) / 60;
        if mins < 60 {
            format!("{mins}m")
        } else {
            format!("{}h {:02}m", mins / 60, mins % 60)
        }
    }
}

fn fmt_countdown_mmss(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn fmt_goal_compact(secs: u32) -> String {
    let mins = secs.max(60) / 60;
    if mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else if mins >= 60 {
        format!("{}h{}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

fn effective_status(state: &LiveCapsuleState) -> CapsuleStatus {
    match state.timer_phase {
        FocusTimerPhase::Focusing | FocusTimerPhase::Paused => return CapsuleStatus::FocusTimer,
        FocusTimerPhase::FocusDone | FocusTimerPhase::Breaking => return CapsuleStatus::FocusBreak,
        FocusTimerPhase::Idle => {}
    }
    if matches!(
        state.status,
        CapsuleStatus::DistractionAlert | CapsuleStatus::StretchAlert
    ) {
        return state.status;
    }
    if state.privacy_mode {
        CapsuleStatus::PrivacyLocked
    } else if state.tracking_paused {
        CapsuleStatus::Paused
    } else {
        state.status
    }
}

fn capsule_display_label_for(state: &LiveCapsuleState, mode: CapsuleDisplayMode) -> String {
    let is_en = state.language.is_en();
    match effective_status(state) {
        CapsuleStatus::FocusTimer => match state.timer_phase {
            FocusTimerPhase::Paused => tr(is_en, "已暂停", "Paused").to_string(),
            _ => tr(is_en, "专注中", "Focusing").to_string(),
        },
        CapsuleStatus::FocusBreak => match state.timer_phase {
            FocusTimerPhase::FocusDone => tr(is_en, "专注完成", "Sprint Done").to_string(),
            _ => tr(is_en, "休息中", "Break").to_string(),
        },
        CapsuleStatus::DistractionAlert => tr(is_en, "分心提醒", "Distracted").to_string(),
        CapsuleStatus::StretchAlert => tr(is_en, "连续用屏", "Screen Time").to_string(),
        CapsuleStatus::Idle => tr(is_en, "待机", "Idle").to_string(),
        CapsuleStatus::Paused => {
            if !is_en && state.label.starts_with("已暂停") {
                state.label.clone()
            } else if is_en && state.label.starts_with("Paused") {
                state.label.clone()
            } else {
                tr(is_en, "已暂停", "Paused").to_string()
            }
        }
        CapsuleStatus::PrivacyLocked => {
            if mode == CapsuleDisplayMode::DailyGoal {
                if state.today_deep_secs > 0 {
                    tr(is_en, "今日深度", "Daily Deep").to_string()
                } else {
                    tr(is_en, "今日活跃", "Today Active").to_string()
                }
            } else if state.redacted && !state.label.is_empty() {
                state.label.clone()
            } else {
                tr(is_en, "项目 A", "Project Alpha").to_string()
            }
        }
        _ => {
            if mode == CapsuleDisplayMode::DailyGoal {
                if state.today_deep_secs > 0 {
                    tr(is_en, "今日深度", "Daily Deep").to_string()
                } else {
                    tr(is_en, "今日活跃", "Today Active").to_string()
                }
            } else if !state.label.is_empty() {
                state.label.clone()
            } else if !state.app_name.is_empty() {
                state.app_name.clone()
            } else {
                "DayDial".to_string()
            }
        }
    }
}

#[cfg(test)]
fn capsule_display_label(state: &LiveCapsuleState) -> String {
    capsule_display_label_for(state, CapsuleDisplayMode::CurrentActivity)
}

/// Right-hand tabular timer shown on the capsule pill.
fn capsule_timer_str_for(
    state: &LiveCapsuleState,
    mode: CapsuleDisplayMode,
    compact: bool,
) -> String {
    let is_en = state.language.is_en();
    match effective_status(state) {
        CapsuleStatus::FocusTimer => fmt_countdown_mmss(state.timer_remaining_secs),
        CapsuleStatus::FocusBreak => match state.timer_phase {
            FocusTimerPhase::FocusDone => {
                if state.timer_remaining_secs > 0 {
                    if is_en {
                        format!("{}s", state.timer_remaining_secs)
                    } else {
                        format!("{}s收起", state.timer_remaining_secs)
                    }
                } else {
                    tr(is_en, "歇5m", "Break 5m").to_string()
                }
            }
            _ => fmt_countdown_mmss(state.timer_remaining_secs),
        },
        CapsuleStatus::DistractionAlert => fmt_capsule_dur(state.distraction_streak_secs),
        CapsuleStatus::StretchAlert => fmt_capsule_dur(state.continuous_screen_secs),
        CapsuleStatus::Idle => fmt_capsule_dur(state.today_active_secs),
        CapsuleStatus::Paused => {
            if state.streak_secs > 0 {
                fmt_capsule_dur(state.streak_secs)
            } else {
                fmt_capsule_dur(state.today_active_secs)
            }
        }
        _ => {
            if mode == CapsuleDisplayMode::DailyGoal {
                let goal = if state.today_deep_goal_secs > 0 {
                    state.today_deep_goal_secs
                } else {
                    7_200
                };
                if state.today_deep_secs > 0 {
                    if compact {
                        fmt_capsule_dur(state.today_deep_secs)
                    } else {
                        format!(
                            "{}/{}",
                            fmt_capsule_dur(state.today_deep_secs),
                            fmt_goal_compact(goal)
                        )
                    }
                } else {
                    fmt_capsule_dur(state.today_active_secs)
                }
            } else {
                fmt_capsule_dur(state.streak_secs)
            }
        }
    }
}

#[cfg(test)]
fn capsule_timer_str(state: &LiveCapsuleState) -> String {
    capsule_timer_str_for(state, CapsuleDisplayMode::CurrentActivity, false)
}

#[allow(clippy::too_many_arguments)]
fn draw_capsule_at(
    surf: &mut CpuCapsuleSurface,
    ox: f32,
    oy: f32,
    pw: f32,
    ph: f32,
    state: &LiveCapsuleState,
    display_mode: CapsuleDisplayMode,
    compact: bool,
    theme: &Theme,
    hovered: bool,
    pulse_phase: f32,
) {
    let radius = ph * 0.5;
    let status = effective_status(state);

    // 1. Two-layer smoothstep ambient SDF shadow
    surf.fill_soft_shadow_round_rect(
        ox,
        oy + 2.2,
        pw,
        ph,
        radius,
        6.0,
        ColorF::rgba(0, 0, 0, 0.24 * theme.shadow_alpha),
    );
    surf.fill_soft_shadow_round_rect(
        ox,
        oy + 1.0,
        pw,
        ph,
        radius,
        2.6,
        ColorF::rgba(0, 0, 0, 0.16 * theme.shadow_alpha),
    );

    // 2. Capsule surface gradient fill
    let (bg_t, bg_b) = if hovered {
        (theme.pill_bg_hover_top, theme.pill_bg_hover_bot)
    } else {
        (theme.pill_bg_top, theme.pill_bg_bot)
    };
    surf.fill_round_rect_vgrad(ox, oy, pw, ph, radius, bg_t, bg_b);

    // 3. Hairline outer rim
    let rim = if status == CapsuleStatus::DistractionAlert {
        theme.danger.with_alpha(0.55)
    } else if status == CapsuleStatus::StretchAlert {
        theme.amber.with_alpha(0.55)
    } else if status == CapsuleStatus::FocusTimer {
        if state.timer_phase == FocusTimerPhase::Paused {
            theme.amber.with_alpha(0.55)
        } else {
            theme.accent.with_alpha(0.55)
        }
    } else if status == CapsuleStatus::FocusBreak {
        if state.timer_phase == FocusTimerPhase::FocusDone {
            theme.accent.with_alpha(0.65)
        } else {
            theme.cat_engineering.with_alpha(0.52)
        }
    } else if state.privacy_mode || status == CapsuleStatus::PrivacyLocked {
        theme.pill_rim_privacy
    } else if hovered || state.panel_open {
        theme.pill_rim_hover
    } else if status == CapsuleStatus::Paused {
        theme.amber.with_alpha(0.36)
    } else {
        theme.pill_rim
    };
    surf.stroke_round_rect(ox + 0.5, oy + 0.5, pw - 1.0, ph - 1.0, radius - 0.5, rim, 0.9);

    let cy = oy + ph * 0.5 - 0.8;
    let dot_x = ox + 14.0;

    // 4. Live status indicator
    let pulse_a = 0.20 + 0.08 * (pulse_phase * 2.0 * PI).sin().abs();
    match status {
        CapsuleStatus::FocusTimer => {
            if state.timer_phase == FocusTimerPhase::Paused {
                surf.draw_pause_sdf(dot_x, cy, theme.amber);
            } else {
                surf.fill_circle(dot_x, cy, 5.6, theme.accent.with_alpha(pulse_a + 0.06));
                surf.fill_circle(dot_x, cy, 3.0, theme.accent);
            }
        }
        CapsuleStatus::FocusBreak => {
            if state.timer_phase == FocusTimerPhase::FocusDone {
                surf.fill_circle(dot_x, cy, 5.6, theme.accent.with_alpha(0.28));
                surf.stroke_circle(dot_x, cy, 3.2, 1.4, theme.accent);
            } else {
                surf.fill_circle(dot_x, cy, 4.8, theme.cat_engineering.with_alpha(0.18));
                surf.stroke_circle(dot_x, cy, 3.1, 1.35, theme.cat_engineering);
            }
        }
        CapsuleStatus::DistractionAlert => {
            surf.fill_circle(dot_x, cy, 5.4, theme.danger.with_alpha(pulse_a + 0.06));
            surf.fill_circle(dot_x, cy, 2.9, theme.danger);
        }
        CapsuleStatus::StretchAlert => {
            surf.fill_circle(dot_x, cy, 5.4, theme.amber.with_alpha(pulse_a + 0.06));
            surf.fill_circle(dot_x, cy, 2.9, theme.amber);
        }
        CapsuleStatus::DeepFocus => {
            surf.fill_circle(dot_x, cy, 5.4, theme.accent.with_alpha(pulse_a));
            surf.fill_circle(dot_x, cy, 2.8, theme.accent);
        }
        CapsuleStatus::Shallow => {
            surf.fill_circle(dot_x, cy, 4.8, theme.amber.with_alpha(0.18));
            surf.fill_circle(dot_x, cy, 2.7, theme.amber);
        }
        CapsuleStatus::MeetingMedia => {
            surf.stroke_circle(dot_x, cy, 3.2, 1.35, theme.cat_engineering);
        }
        CapsuleStatus::Idle => {
            surf.stroke_circle(dot_x, cy, 2.7, 1.2, theme.muted);
        }
        CapsuleStatus::Paused => {
            surf.draw_pause_sdf(dot_x, cy, theme.amber.with_alpha(0.90));
        }
        CapsuleStatus::PrivacyLocked => {
            surf.draw_lock_sdf(dot_x, cy, theme.amber);
        }
    }

    // 5. Text segments
    let is_idle = matches!(status, CapsuleStatus::Idle | CapsuleStatus::Paused);
    let is_timed_pause = status == CapsuleStatus::Paused && state.streak_secs > 0;
    let timer_str = capsule_timer_str_for(state, display_mode, compact);
    let goal_secs = if state.today_deep_goal_secs > 0 {
        state.today_deep_goal_secs
    } else {
        7_200
    };
    let goal_met = state.today_deep_secs >= goal_secs;
    let timer_col = match status {
        CapsuleStatus::FocusTimer => {
            if state.timer_phase == FocusTimerPhase::Paused {
                theme.amber_text
            } else {
                theme.accent
            }
        }
        CapsuleStatus::FocusBreak => {
            if state.timer_phase == FocusTimerPhase::FocusDone {
                theme.accent
            } else {
                theme.cat_engineering
            }
        }
        CapsuleStatus::DistractionAlert => theme.danger,
        CapsuleStatus::StretchAlert => theme.amber_text,
        _ if is_timed_pause => theme.amber_text,
        _ if is_idle => theme.muted,
        CapsuleStatus::MeetingMedia => theme.sub,
        _ if display_mode == CapsuleDisplayMode::DailyGoal => {
            if goal_met {
                theme.accent
            } else {
                theme.text
            }
        }
        _ if status == CapsuleStatus::DeepFocus => theme.accent,
        _ => theme.text,
    };

    if compact {
        let tw = surf.measure_text_dip(&timer_str, CapsuleFontKind::MonoTimer);
        surf.draw_text_2x(
            &timer_str,
            CapsuleFontKind::MonoTimer,
            ox + 26.0,
            oy - 1.0,
            tw + 4.0,
            ph,
            timer_col,
            theme.is_dark,
        );
    } else {
        let timer_w = surf.measure_text_dip(&timer_str, CapsuleFontKind::MonoTimer);
        let right_pad = 14.0;
        let div_gap = 9.0;
        let div_x = ox + pw - right_pad - timer_w - div_gap;
        let max_label_w = (div_x - (ox + 26.0) - div_gap).clamp(40.0, 128.0);
        let raw_label = capsule_display_label_for(state, display_mode);
        let label = surf.truncate_to_width_dip(&raw_label, CapsuleFontKind::UiLabel, max_label_w);
        let label_col = if is_idle { theme.muted } else { theme.text };

        surf.draw_text_2x(
            &label,
            CapsuleFontKind::UiLabel,
            ox + 26.0,
            oy - 1.0,
            max_label_w,
            ph,
            label_col,
            theme.is_dark,
        );

        // Vertical hairline divider
        surf.draw_line_aa(div_x, oy + 8.5, div_x, oy + ph - 9.5, theme.border, 1.0);

        // Single tabular metric / countdown
        let tx = div_x + div_gap;
        surf.draw_text_2x(
            &timer_str,
            CapsuleFontKind::MonoTimer,
            tx,
            oy - 1.0,
            timer_w + 2.0,
            ph,
            timer_col,
            theme.is_dark,
        );
    }

    // 6. Bottom-inset 2.0 DIP progress track
    let bar_x = ox + 16.0;
    let bar_w = (pw - 32.0).max(24.0);
    let bar_y = oy + ph - 3.6;
    let bar_h = 2.0;
    surf.fill_round_rect_vgrad(bar_x, bar_y, bar_w, bar_h, 1.0, theme.grid, theme.grid);

    let mut show_25m_tick = false;
    let bar_fill: Option<(f32, ColorF)> = match status {
        CapsuleStatus::FocusTimer => {
            let total = state.timer_total_secs.max(1) as f32;
            let elapsed = state.timer_total_secs.saturating_sub(state.timer_remaining_secs) as f32;
            let bar_col = if state.timer_phase == FocusTimerPhase::Paused {
                theme.amber.with_alpha(0.80)
            } else {
                theme.accent
            };
            Some(((elapsed / total).clamp(0.05, 1.0), bar_col))
        }
        CapsuleStatus::FocusBreak => {
            if state.timer_phase == FocusTimerPhase::FocusDone {
                Some((1.0, theme.accent))
            } else {
                let total = state.timer_total_secs.max(1) as f32;
                let elapsed =
                    state.timer_total_secs.saturating_sub(state.timer_remaining_secs) as f32;
                Some(((elapsed / total).clamp(0.05, 1.0), theme.cat_engineering))
            }
        }
        CapsuleStatus::DistractionAlert => {
            let frac = (state.distraction_streak_secs as f32 / 1800.0).clamp(0.35, 1.0);
            Some((frac, theme.danger))
        }
        CapsuleStatus::StretchAlert => Some((1.0, theme.amber)),
        _ if is_idle => None,
        _ if display_mode == CapsuleDisplayMode::DailyGoal => {
            let frac = (state.today_deep_secs as f32 / goal_secs as f32).clamp(0.0, 1.0);
            if frac > 0.0 {
                let col = if goal_met {
                    theme.accent
                } else {
                    theme.cat_engineering
                };
                Some((frac.max(0.04), col))
            } else {
                None
            }
        }
        _ => {
            show_25m_tick = true;
            if state.streak_secs > 0 {
                let frac = (state.streak_secs as f32 / 5400.0).clamp(0.04, 1.0);
                let fill_col = if status == CapsuleStatus::MeetingMedia {
                    theme.cat_engineering
                } else if status == CapsuleStatus::DeepFocus {
                    theme.accent
                } else {
                    theme.amber
                };
                Some((frac, fill_col))
            } else {
                None
            }
        }
    };

    if let Some((frac, fill_col)) = bar_fill {
        let fw = (bar_w * frac).max(3.0);
        surf.fill_round_rect_vgrad(bar_x, bar_y, fw, bar_h, 1.0, fill_col, fill_col);
    }

    if show_25m_tick {
        // Subtle deep-focus milestone tick along the 90m track (honoring configured threshold)
        let deep_min = if state.deep_focus_min_secs > 0 {
            state.deep_focus_min_secs as f32
        } else {
            1500.0
        };
        let mark_x = bar_x + bar_w * (deep_min / 5400.0).clamp(0.05, 0.95);
        surf.draw_line_aa(
            mark_x,
            bar_y - 0.5,
            mark_x,
            bar_y + bar_h + 0.5,
            theme.muted.with_alpha(0.5),
            0.9,
        );
    }
}

fn draw_top_peek_at(
    surf: &mut CpuCapsuleSurface,
    ox: f32,
    oy: f32,
    w: f32,
    state: &LiveCapsuleState,
    theme: &Theme,
) {
    let bar_x = ox + 4.0;
    let bar_w = (w - 8.0).max(24.0);
    let bar_h = 4.4_f32;
    let radius = bar_h * 0.5;
    surf.fill_round_rect_vgrad(bar_x, oy, bar_w, bar_h, radius, theme.pill_bg_top, theme.pill_bg_bot);
    let rim = if state.privacy_mode {
        theme.pill_rim_privacy
    } else {
        theme.pill_rim_hover
    };
    surf.stroke_round_rect(
        bar_x + 0.4,
        oy + 0.2,
        bar_w - 0.8,
        bar_h - 0.5,
        (radius - 0.3).max(0.5),
        rim,
        0.75,
    );
    let ind_col = match effective_status(state) {
        CapsuleStatus::FocusTimer if state.timer_phase == FocusTimerPhase::Paused => theme.amber,
        CapsuleStatus::FocusTimer | CapsuleStatus::DeepFocus => theme.accent,
        CapsuleStatus::FocusBreak => theme.cat_engineering,
        CapsuleStatus::DistractionAlert => theme.danger,
        CapsuleStatus::StretchAlert | CapsuleStatus::PrivacyLocked | CapsuleStatus::Shallow => {
            theme.amber
        }
        CapsuleStatus::MeetingMedia => theme.cat_engineering,
        CapsuleStatus::Paused => theme.amber.with_alpha(0.75),
        CapsuleStatus::Idle => theme.muted,
    };
    let ind_w = (bar_w * 0.36).clamp(18.0, 36.0);
    let ind_x = bar_x + (bar_w - ind_w) * 0.5;
    surf.fill_round_rect_vgrad(ind_x, oy + 1.2, ind_w, 2.0, 1.0, ind_col, ind_col);
}

/// Builds the 3 pure-data lines for the delayed hover tooltip card (zero tutorial copy).
fn hover_tooltip_lines(state: &LiveCapsuleState) -> [String; 3] {
    let is_en = state.language.is_en();
    let status = effective_status(state);
    let line1 = match status {
        CapsuleStatus::FocusTimer => {
            let mins = state.timer_total_secs.div_ceil(60).max(1);
            if state.timer_phase == FocusTimerPhase::Paused {
                if is_en {
                    format!("Focus Paused · {mins}m Sprint")
                } else {
                    format!("专注已暂停 · {mins} 分钟冲刺")
                }
            } else if is_en {
                format!("Focus Timer · {mins}m Sprint")
            } else {
                format!("专注倒计时 · {mins} 分钟冲刺")
            }
        }
        CapsuleStatus::FocusBreak => match state.timer_phase {
            FocusTimerPhase::FocusDone => {
                let mins = state.timer_total_secs.div_ceil(60).max(1);
                if is_en {
                    format!("{mins}-min Focus Sprint Complete")
                } else {
                    format!("本轮 {mins} 分钟专注已达成")
                }
            }
            _ => tr(
                is_en,
                "休息倒计时 · 放松眼睛与肩颈",
                "Break Timer · Rest eyes & shoulders",
            )
            .to_string(),
        },
        CapsuleStatus::DistractionAlert => tr(
            is_en,
            "分心超时提醒 · 切回工作自动收起",
            "Distraction Nudge · Auto-hides on return",
        )
        .to_string(),
        CapsuleStatus::StretchAlert => tr(
            is_en,
            "久坐用屏提醒 · 离开电脑自动重置",
            "Stretch Nudge · Resets when away",
        )
        .to_string(),
        _ if state.privacy_mode => {
            capsule_display_label_for(state, CapsuleDisplayMode::CurrentActivity)
        }
        _ if !state.app_name.is_empty() && state.app_name != state.label => format!(
            "{} · {}",
            capsule_display_label_for(state, CapsuleDisplayMode::CurrentActivity),
            state.app_name
        ),
        _ => capsule_display_label_for(state, CapsuleDisplayMode::CurrentActivity),
    };
    let since = if state.streak_start_hhmm.is_empty() {
        tr(is_en, "刚刚", "just now")
    } else {
        &state.streak_start_hhmm
    };
    let line2 = match status {
        CapsuleStatus::FocusTimer => {
            if state.timer_phase == FocusTimerPhase::Paused {
                if is_en {
                    format!(
                        "Paused at {} · Right-click to resume",
                        fmt_countdown_mmss(state.timer_remaining_secs)
                    )
                } else {
                    format!(
                        "已暂停 {} · 右键可继续或结束",
                        fmt_countdown_mmss(state.timer_remaining_secs)
                    )
                }
            } else if is_en {
                format!(
                    "{} left · {} distractions",
                    fmt_countdown_mmss(state.timer_remaining_secs),
                    state.timer_distractions
                )
            } else {
                format!(
                    "剩余 {} · 本轮分心切换 {} 次",
                    fmt_countdown_mmss(state.timer_remaining_secs),
                    state.timer_distractions
                )
            }
        }
        CapsuleStatus::FocusBreak => match state.timer_phase {
            FocusTimerPhase::FocusDone => {
                if state.timer_remaining_secs > 0 {
                    if is_en {
                        format!(
                            "Hiding in {}s · Right-click for 5m break",
                            state.timer_remaining_secs
                        )
                    } else {
                        format!(
                            "{}s 后自动收回托盘 · 右键可歇 5m",
                            state.timer_remaining_secs
                        )
                    }
                } else if state.timer_distractions == 0 {
                    tr(
                        is_en,
                        "全程零分心 · 右键可开启 5 分钟休息",
                        "Zero distractions · Right-click for 5m break",
                    )
                    .to_string()
                } else if is_en {
                    format!(
                        "{} distractions · Right-click for 5m break",
                        state.timer_distractions
                    )
                } else {
                    format!("本轮分心 {} 次 · 右键可开启 5 分钟休息", state.timer_distractions)
                }
            }
            _ => {
                if is_en {
                    format!("Break left: {}", fmt_countdown_mmss(state.timer_remaining_secs))
                } else {
                    format!("休息剩余 {}", fmt_countdown_mmss(state.timer_remaining_secs))
                }
            }
        },
        CapsuleStatus::DistractionAlert => {
            if is_en {
                format!(
                    "Distracted: {} (right-click to snooze 20m)",
                    fmt_capsule_dur(state.distraction_streak_secs)
                )
            } else {
                format!(
                    "当前连续分心: {}（右键可暂缓 20m）",
                    fmt_capsule_dur(state.distraction_streak_secs)
                )
            }
        }
        CapsuleStatus::StretchAlert => {
            if is_en {
                format!(
                    "Continuous screen: {} (time to stretch)",
                    fmt_capsule_dur(state.continuous_screen_secs)
                )
            } else {
                format!(
                    "已连续用屏: {}（起身活动一下吧）",
                    fmt_capsule_dur(state.continuous_screen_secs)
                )
            }
        }
        CapsuleStatus::Idle => tr(is_en, "当前状态: 离开 / 待机", "Status: Away / Idle").to_string(),
        CapsuleStatus::Paused => {
            if state.streak_secs > 0 {
                if is_en {
                    format!(
                        "Status: Paused (auto-resumes in {})",
                        fmt_capsule_dur(state.streak_secs)
                    )
                } else {
                    format!(
                        "当前状态: 已暂停（剩余 {} 自动恢复）",
                        fmt_capsule_dur(state.streak_secs)
                    )
                }
            } else {
                tr(
                    is_en,
                    "当前状态: 已手动暂停记录",
                    "Status: Tracking paused manually",
                )
                .to_string()
            }
        }
        CapsuleStatus::MeetingMedia => {
            if is_en {
                format!(
                    "Media/Meeting guard: {} (since {})",
                    fmt_capsule_dur(state.streak_secs),
                    since
                )
            } else {
                format!(
                    "影音/会议保护: {} ({} 起)",
                    fmt_capsule_dur(state.streak_secs),
                    since
                )
            }
        }
        _ => {
            if is_en {
                format!(
                    "Current streak: {} (since {})",
                    fmt_capsule_dur(state.streak_secs),
                    since
                )
            } else {
                format!(
                    "当前连续专注: {} ({} 起)",
                    fmt_capsule_dur(state.streak_secs),
                    since
                )
            }
        }
    };
    let longest = if state.today_longest_deep_secs > 0 {
        fmt_capsule_dur(state.today_longest_deep_secs)
    } else {
        "—".to_string()
    };
    let line3 = if is_en {
        format!(
            "Today {} · Deep {} · Best {}",
            fmt_capsule_dur(state.today_active_secs),
            fmt_capsule_dur(state.today_deep_secs),
            longest
        )
    } else {
        format!(
            "今日活跃 {} · 深度 {} · 最长 {}",
            fmt_capsule_dur(state.today_active_secs),
            fmt_capsule_dur(state.today_deep_secs),
            longest
        )
    };
    [line1, line2, line3]
}

/// Draws the delayed 3-line pure-data hover summary tooltip card (`246 × 76 DIP` body).
fn draw_hover_tooltip_at(
    surf: &mut CpuCapsuleSurface,
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    state: &LiveCapsuleState,
    theme: &Theme,
) {
    surf.fill_soft_shadow_round_rect(
        ox,
        oy + 2.5,
        w,
        h,
        8.0,
        6.0,
        ColorF::rgba(0, 0, 0, 0.26 * theme.shadow_alpha),
    );
    surf.fill_round_rect_vgrad(ox, oy, w, h, 8.0, theme.tooltip_bg, theme.tooltip_bg);
    let rim = if state.privacy_mode {
        theme.pill_rim_privacy
    } else {
        theme.border
    };
    surf.stroke_round_rect(ox + 0.5, oy + 0.5, w - 1.0, h - 1.0, 7.5, rim, 1.0);

    let [raw1, raw2, raw3] = hover_tooltip_lines(state);
    let inner_w = (w - 24.0).max(40.0);
    let l1 = surf.truncate_to_width_dip(&raw1, CapsuleFontKind::UiLabel, inner_w);
    let l2 = surf.truncate_to_width_dip(&raw2, CapsuleFontKind::UiSmall, inner_w);
    let l3 = surf.truncate_to_width_dip(&raw3, CapsuleFontKind::UiSmall, inner_w);

    let l2_col = match effective_status(state) {
        CapsuleStatus::DistractionAlert => theme.danger,
        CapsuleStatus::StretchAlert => theme.amber_text,
        CapsuleStatus::FocusTimer if state.timer_phase == FocusTimerPhase::Paused => {
            theme.amber_text
        }
        CapsuleStatus::Idle | CapsuleStatus::Paused => theme.muted,
        CapsuleStatus::MeetingMedia | CapsuleStatus::FocusBreak => theme.cat_engineering,
        _ => theme.accent,
    };

    surf.draw_text_2x(&l1, CapsuleFontKind::UiLabel, ox + 12.0, oy + 10.0, inner_w, 18.0, theme.text, theme.is_dark);
    surf.draw_text_2x(&l2, CapsuleFontKind::UiSmall, ox + 12.0, oy + 31.0, inner_w, 16.0, l2_col, theme.is_dark);
    surf.draw_text_2x(&l3, CapsuleFontKind::UiSmall, ox + 12.0, oy + 50.0, inner_w, 16.0, theme.sub, theme.is_dark);
}

// ============================================================================
// Public `CapsuleRenderer`
// ============================================================================

pub struct CapsuleRenderer {
    surface: Option<CpuCapsuleSurface>,
    tooltip_surface: Option<CpuCapsuleSurface>,
    last_px_size: (i32, i32),
    pulse_tick: u32,
}

impl Default for CapsuleRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for CapsuleRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapsuleRenderer")
            .field("last_px_size", &self.last_px_size)
            .field("has_surface", &self.surface.is_some())
            .finish()
    }
}

impl CapsuleRenderer {
    pub fn new() -> Self {
        Self {
            surface: None,
            tooltip_surface: None,
            last_px_size: (0, 0),
            pulse_tick: 0,
        }
    }

    pub fn last_px_size(&self) -> (i32, i32) {
        self.last_px_size
    }

    pub fn release_surfaces(&mut self) {
        self.surface = None;
        self.tooltip_surface = None;
    }

    /// Releases only the hover tooltip's GDI DIB & font handles while keeping the pill surface alive.
    pub fn release_tooltip_surface(&mut self) {
        self.tooltip_surface = None;
    }

    pub fn has_surface(&self) -> bool {
        self.surface.is_some()
    }

    pub fn has_tooltip_surface(&self) -> bool {
        self.tooltip_surface.is_some()
    }

    fn compute_body_dip(
        surf: &CpuCapsuleSurface,
        state: &LiveCapsuleState,
        display_mode: CapsuleDisplayMode,
        compact: bool,
    ) -> (f32, f32) {
        let timer_str = capsule_timer_str_for(state, display_mode, compact);
        let timer_w = surf.measure_text_dip(&timer_str, CapsuleFontKind::MonoTimer);
        if compact {
            let pw = (26.0 + timer_w + 16.0).clamp(78.0, 112.0);
            return (pw, PILL_H_MINI_DIP);
        }
        let label = capsule_display_label_for(state, display_mode);
        let label_w = surf
            .measure_text_dip(&label, CapsuleFontKind::UiLabel)
            .clamp(44.0, 114.0);
        // 26 (left+dot) + label_w + 18 (divider margins) + timer_w + 14 (right pad)
        let pw = (26.0 + label_w + 18.0 + timer_w + 14.0).clamp(PILL_W_MIN_DIP, PILL_W_MAX_DIP);
        (pw, PILL_H_STD_DIP)
    }

    /// Renders directly into the owned GDI DIB surface with zero heap BGRA copy.
    #[allow(clippy::too_many_arguments)]
    fn render_into_surface(
        &mut self,
        state: &LiveCapsuleState,
        cfg: &CapsuleConfig,
        theme_mode: ThemeMode,
        dpi: f32,
        hovered: bool,
        top_peek_collapsed: bool,
    ) -> Option<(i32, i32)> {
        let dpi = dpi.max(72.0);
        let scale = dpi / 96.0;
        let theme = theme_for(theme_mode);
        self.pulse_tick = self.pulse_tick.wrapping_add(1);
        let pulse_phase = (self.pulse_tick % 8) as f32 / 8.0;

        if self.surface.is_none() {
            if let Ok(s) = CpuCapsuleSurface::new_unallocated(dpi) {
                self.surface = Some(s);
            }
        }
        let surf = self.surface.as_mut()?;
        surf.ensure_fonts(dpi);

        let (dip_w, dip_h, pw, ph) = if top_peek_collapsed {
            (PEEK_W_DIP, PEEK_H_DIP, PEEK_W_DIP, PEEK_H_DIP)
        } else {
            let (pw, ph) = Self::compute_body_dip(surf, state, cfg.display_mode, cfg.compact);
            (pw + SHADOW_PAD_DIP * 2.0, ph + SHADOW_PAD_DIP * 2.0, pw, ph)
        };
        let px_w = (dip_w * scale).round().max(16.0) as i32;
        let px_h = (dip_h * scale).round().max(8.0) as i32;
        if surf.resize(px_w, px_h, dpi).is_err() {
            return None;
        }
        surf.clear_transparent();

        if top_peek_collapsed {
            surf.fill_hit_band(0.0, 0.0, dip_w, (dip_h - 1.0).max(5.0));
            draw_top_peek_at(surf, 0.0, 0.0, dip_w, state, theme);
        } else {
            draw_capsule_at(
                surf,
                SHADOW_PAD_DIP,
                SHADOW_PAD_DIP,
                pw,
                ph,
                state,
                cfg.display_mode,
                cfg.compact,
                theme,
                hovered,
                pulse_phase,
            );
        }

        self.last_px_size = (px_w, px_h);
        Some((px_w, px_h))
    }

    /// Renders capsule directly into a premultiplied BGRA pixel buffer `(width_px, height_px, bgra)`.
    /// Used by headless `--capture` Shot 09 contact sheet and unit tests.
    pub fn render_to_bgra(
        &mut self,
        state: &LiveCapsuleState,
        cfg: &CapsuleConfig,
        theme_mode: ThemeMode,
        dpi: f32,
        hovered: bool,
        top_peek_collapsed: bool,
    ) -> (i32, i32, Vec<u8>) {
        if let Some((px_w, px_h)) =
            self.render_into_surface(state, cfg, theme_mode, dpi, hovered, top_peek_collapsed)
        {
            if let Some(surf) = &self.surface {
                return (px_w, px_h, surf.as_bgra_vec());
            }
        }
        let scale = dpi.max(72.0) / 96.0;
        let w = (240.0 * scale).round() as i32;
        let h = (52.0 * scale).round() as i32;
        self.last_px_size = (w, h);
        (w, h, vec![0u8; (w * h * 4) as usize])
    }

    #[allow(clippy::too_many_arguments)]
    pub fn present_to_hwnd(
        &mut self,
        hwnd: HWND,
        pos: (i32, i32),
        state: &LiveCapsuleState,
        cfg: &CapsuleConfig,
        theme_mode: ThemeMode,
        dpi: f32,
        hovered: bool,
        top_peek_collapsed: bool,
    ) -> Result<(i32, i32)> {
        let Some((px_w, px_h)) =
            self.render_into_surface(state, cfg, theme_mode, dpi, hovered, top_peek_collapsed)
        else {
            let scale = dpi.max(72.0) / 96.0;
            let w = (240.0 * scale).round() as i32;
            let h = (52.0 * scale).round() as i32;
            self.last_px_size = (w, h);
            return Ok((w, h));
        };
        if let Some(surf) = &self.surface {
            if !hwnd.0.is_null() {
                surf.present_to_layered(hwnd, pos.0, pos.1);
            }
        }
        Ok((px_w, px_h))
    }

    /// Renders the delayed hover tooltip card into a premultiplied BGRA buffer and presents it.
    pub fn present_tooltip_to_hwnd(
        &mut self,
        hwnd: HWND,
        pos: (i32, i32),
        state: &LiveCapsuleState,
        theme_mode: ThemeMode,
        dpi: f32,
    ) -> Result<(i32, i32)> {
        let dpi = dpi.max(72.0);
        let scale = dpi / 96.0;
        let body_w = TOOLTIP_W_DIP;
        let body_h = TOOLTIP_H_DIP;
        let px_w = ((body_w + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;
        let px_h = ((body_h + SHADOW_PAD_DIP * 2.0) * scale).round() as i32;
        if self.tooltip_surface.is_none() {
            self.tooltip_surface = Some(CpuCapsuleSurface::new(px_w, px_h, dpi)?);
        }
        let surf = self.tooltip_surface.as_mut().unwrap();
        surf.resize(px_w, px_h, dpi)?;
        surf.clear_transparent();
        draw_hover_tooltip_at(
            surf,
            SHADOW_PAD_DIP,
            SHADOW_PAD_DIP,
            body_w,
            body_h,
            state,
            theme_for(theme_mode),
        );
        if !hwnd.0.is_null() {
            surf.present_to_layered(hwnd, pos.0, pos.1);
        }
        Ok((px_w, px_h))
    }

    /// Pure-CPU exhibition contact sheet (`1200 × 760 px` @ 150% DPI) showing all 6 Focus Capsule
    /// states + Top-Edge Auto-Hide Peek Strip + Hover Tooltip Card on both Light (`Warm Paper`)
    /// and Dark (`Obsidian`) desktop swatches (premultiplied BGRA for `encode_bgra_png_wic`).
    pub fn render_contact_sheet_bgra(dpi: f32) -> (i32, i32, Vec<u8>) {
        let dpi = dpi.max(96.0);
        let scale = dpi / 96.0;
        let sheet_w_dip = 800.0_f32;
        let sheet_h_dip = 506.0_f32;
        let px_w = (sheet_w_dip * scale).round() as i32;
        let px_h = (sheet_h_dip * scale).round() as i32;

        let Ok(mut surf) = CpuCapsuleSurface::new(px_w, px_h, dpi) else {
            return (px_w, px_h, vec![0u8; (px_w * px_h * 4) as usize]);
        };

        let paper = theme_for(ThemeMode::Paper);
        let obsidian = theme_for(ThemeMode::Obsidian);

        // Left half: Warm Paper desktop swatch | Right half: Obsidian Studio swatch
        surf.fill_solid_bg(paper.bg);
        surf.fill_rect_dip(sheet_w_dip * 0.5, 0.0, sheet_w_dip * 0.5, sheet_h_dip, obsidian.bg);
        surf.draw_line_aa(
            sheet_w_dip * 0.5,
            0.0,
            sheet_w_dip * 0.5,
            sheet_h_dip,
            ColorF::rgba(128, 128, 134, 0.25),
            1.0,
        );

        let demo_states: [(&str, LiveCapsuleState, CapsuleDisplayMode, bool, bool); 6] = [
            (
                "1. Focus Countdown (25m Sprint) · Break (5m)",
                LiveCapsuleState {
                    status: CapsuleStatus::FocusTimer,
                    label: "daydial-rs".into(),
                    app_name: "VS Code".into(),
                    category: Category::Engineering,
                    streak_secs: 47 * 60,
                    streak_start_hhmm: "10:15".into(),
                    today_active_secs: 6 * 3600 + 42 * 60,
                    today_deep_secs: 4 * 3600 + 42 * 60,
                    today_deep_goal_secs: 7_200,
                    today_longest_deep_secs: 87 * 60,
                    today_switches: 21,
                    today_focus_score: 84,
                    timer_phase: FocusTimerPhase::Focusing,
                    timer_remaining_secs: 14 * 60 + 28,
                    timer_total_secs: 25 * 60,
                    timer_distractions: 0,
                    ..Default::default()
                },
                CapsuleDisplayMode::DailyGoal,
                false,
                false,
            ),
            (
                "2. Daily Deep Goal Progress (Quota View)",
                LiveCapsuleState {
                    status: CapsuleStatus::DeepFocus,
                    label: "daydial-rs".into(),
                    app_name: "VS Code".into(),
                    category: Category::Engineering,
                    streak_secs: 47 * 60,
                    streak_start_hhmm: "10:15".into(),
                    today_active_secs: 5 * 3600 + 18 * 60,
                    today_deep_secs: 1 * 3600 + 42 * 60,
                    today_deep_goal_secs: 7_200,
                    today_longest_deep_secs: 87 * 60,
                    ..Default::default()
                },
                CapsuleDisplayMode::DailyGoal,
                false,
                false,
            ),
            (
                "3. Auto-Surface Nudges: Distraction · Stretch",
                LiveCapsuleState {
                    status: CapsuleStatus::DistractionAlert,
                    distraction_streak_secs: 18 * 60,
                    today_active_secs: 4 * 3600 + 35 * 60,
                    today_deep_secs: 1 * 3600 + 20 * 60,
                    today_deep_goal_secs: 7_200,
                    ..Default::default()
                },
                CapsuleDisplayMode::DailyGoal,
                false,
                false,
            ),
            (
                "4. Temp State Auto-Surface: Privacy · Paused",
                LiveCapsuleState {
                    status: CapsuleStatus::PrivacyLocked,
                    label: "项目 A".into(),
                    app_name: "VS Code".into(),
                    streak_secs: 47 * 60,
                    today_active_secs: 6 * 3600 + 42 * 60,
                    today_deep_secs: 1 * 3600 + 42 * 60,
                    today_deep_goal_secs: 7_200,
                    privacy_mode: true,
                    redacted: true,
                    ..Default::default()
                },
                CapsuleDisplayMode::CurrentActivity,
                false,
                false,
            ),
            (
                "5. Classic Activity Streak (Optional View)",
                LiveCapsuleState {
                    status: CapsuleStatus::DeepFocus,
                    label: "daydial-rs".into(),
                    app_name: "VS Code".into(),
                    category: Category::Engineering,
                    streak_secs: 47 * 60,
                    streak_start_hhmm: "10:15".into(),
                    today_active_secs: 6 * 3600 + 42 * 60,
                    today_deep_secs: 4 * 3600 + 42 * 60,
                    today_deep_goal_secs: 7_200,
                    ..Default::default()
                },
                CapsuleDisplayMode::CurrentActivity,
                false,
                false,
            ),
            (
                "6. Minimal Pill & Top-Edge Auto-Hide Peek",
                LiveCapsuleState {
                    status: CapsuleStatus::FocusTimer,
                    timer_phase: FocusTimerPhase::Focusing,
                    timer_remaining_secs: 14 * 60 + 28,
                    timer_total_secs: 25 * 60,
                    today_active_secs: 6 * 3600 + 42 * 60,
                    today_deep_secs: 1 * 3600 + 42 * 60,
                    today_deep_goal_secs: 7_200,
                    ..Default::default()
                },
                CapsuleDisplayMode::DailyGoal,
                true,
                true,
            ),
        ];

        let break_demo = LiveCapsuleState {
            status: CapsuleStatus::FocusBreak,
            timer_phase: FocusTimerPhase::Breaking,
            timer_remaining_secs: 4 * 60 + 32,
            timer_total_secs: 5 * 60,
            today_active_secs: 6 * 3600 + 42 * 60,
            today_deep_secs: 4 * 3600 + 42 * 60,
            today_deep_goal_secs: 7_200,
            ..Default::default()
        };
        let stretch_demo = LiveCapsuleState {
            status: CapsuleStatus::StretchAlert,
            continuous_screen_secs: 64 * 60,
            today_active_secs: 4 * 3600 + 35 * 60,
            today_deep_secs: 1 * 3600 + 20 * 60,
            today_deep_goal_secs: 7_200,
            ..Default::default()
        };
        let paused_demo = LiveCapsuleState {
            status: CapsuleStatus::Paused,
            tracking_paused: true,
            streak_secs: 28 * 60,
            today_active_secs: 5 * 3600 + 12 * 60,
            ..Default::default()
        };

        for (col_idx, theme) in [paper, obsidian].iter().enumerate() {
            let col_x = col_idx as f32 * (sheet_w_dip * 0.5) + 24.0;
            let header = if theme.is_dark {
                "DAYDIAL ON-DEMAND PILL · OBSIDIAN DARK"
            } else {
                "DAYDIAL ON-DEMAND PILL · WARM PAPER LIGHT"
            };
            surf.draw_text_2x(
                header,
                CapsuleFontKind::MonoTimer,
                col_x,
                16.0,
                340.0,
                20.0,
                theme.sub,
                theme.is_dark,
            );

            for (row_idx, (caption, state, mode, compact, show_peek)) in
                demo_states.iter().enumerate()
            {
                let ry = 46.0 + row_idx as f32 * 56.0;
                surf.draw_text_2x(
                    caption,
                    CapsuleFontKind::UiSmall,
                    col_x,
                    ry,
                    348.0,
                    15.0,
                    theme.muted,
                    theme.is_dark,
                );
                let (pw, ph) = Self::compute_body_dip(&surf, state, *mode, *compact);
                draw_capsule_at(
                    &mut surf,
                    col_x,
                    ry + 17.0,
                    pw,
                    ph,
                    state,
                    *mode,
                    *compact,
                    theme,
                    row_idx == 0,
                    0.25,
                );
                let companion: Option<(&LiveCapsuleState, CapsuleDisplayMode)> = match row_idx {
                    0 => Some((&break_demo, CapsuleDisplayMode::DailyGoal)),
                    2 => Some((&stretch_demo, CapsuleDisplayMode::DailyGoal)),
                    3 => Some((&paused_demo, CapsuleDisplayMode::CurrentActivity)),
                    _ => None,
                };
                if let Some((comp_st, comp_mode)) = companion {
                    let (cpw, cph) = Self::compute_body_dip(&surf, comp_st, comp_mode, false);
                    draw_capsule_at(
                        &mut surf,
                        col_x + pw + 12.0,
                        ry + 17.0,
                        cpw,
                        cph,
                        comp_st,
                        comp_mode,
                        false,
                        theme,
                        false,
                        0.25,
                    );
                }
                if *show_peek {
                    draw_top_peek_at(&mut surf, col_x + pw + 24.0, ry + 30.0, PEEK_W_DIP, state, theme);
                }
            }

            // Bottom Hover Tooltip Card showcase (3 pure-data lines, 76 DIP)
            surf.draw_text_2x(
                "Hover Tooltip Card (450ms)",
                CapsuleFontKind::UiSmall,
                col_x,
                386.0,
                300.0,
                15.0,
                theme.muted,
                theme.is_dark,
            );
            draw_hover_tooltip_at(
                &mut surf,
                col_x,
                404.0,
                TOOLTIP_W_DIP,
                TOOLTIP_H_DIP,
                &demo_states[0].1,
                theme,
            );
        }

        (px_w, px_h, surf.as_bgra_vec())
    }

    /// Convenience RGBA8 variant of `render_contact_sheet_bgra` (swizzles B ↔ R).
    pub fn render_contact_sheet_rgba(dpi: f32) -> (i32, i32, Vec<u8>) {
        let (w, h, mut buf) = Self::render_contact_sheet_bgra(dpi);
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        (w, h, buf)
    }

    /// Shows the native Win32 popup context menu for the Focus Capsule (`docs/DESIGN.md` 3.4).
    /// Delegates to `show_context_menu_with_pause(..., None)` for backward compatibility.
    pub fn show_context_menu(
        hwnd: HWND,
        cfg: &CapsuleConfig,
        theme_mode: ThemeMode,
        privacy_mode: bool,
        autostart: bool,
        paused: bool,
    ) -> Option<CapsuleAction> {
        Self::show_context_menu_with_pause(
            hwnd,
            cfg,
            theme_mode,
            privacy_mode,
            autostart,
            paused,
            None,
        )
    }

    /// Shows the native Win32 popup context menu with timed pause submenu (`30m / 1h / 手动恢复`)
    /// or top-level resume item with remaining countdown when paused.
    pub fn show_context_menu_with_pause(
        hwnd: HWND,
        cfg: &CapsuleConfig,
        theme_mode: ThemeMode,
        privacy_mode: bool,
        autostart: bool,
        paused: bool,
        pause_remaining_secs: Option<u32>,
    ) -> Option<CapsuleAction> {
        Self::show_context_menu_full(
            hwnd,
            cfg,
            ContextMenuState {
                theme_mode,
                language: LanguageMode::Auto,
                privacy_mode,
                autostart,
                is_packaged_msix: false,
                paused,
                pause_remaining_secs,
                timer_phase: FocusTimerPhase::Idle,
                timer_remaining_secs: 0,
                active_nudge: false,
                recent_away_span: None,
            },
        )
    }

    /// Shows the tray / floating-pill Win32 context menu:
    /// - Focus timer controls (25m / 45m / 60m sprint, 5m break, extend / stop)
    /// - Contextual nudge snooze when a distraction/stretch reminder is active
    /// - Clean tray-first menu: collapses dock/capsule options when pinned capsule is hidden
    pub fn show_context_menu_full(
        hwnd: HWND,
        cfg: &CapsuleConfig,
        ms: ContextMenuState,
    ) -> Option<CapsuleAction> {
        let is_en = ms.language.is_en();
        // SAFETY: `CreatePopupMenu`, `AppendMenuW`, `GetCursorPos`, `SetForegroundWindow`,
        // `TrackPopupMenu`, and `DestroyMenu` are standard Win32 menu APIs. Every wide string
        // passed via `PCWSTR` is null-terminated by `to_wide_null` and lives for the duration
        // of its `AppendMenuW` call. Child popup menus attached with `MF_POPUP` transfer
        // ownership to `menu` and are destroyed recursively by `DestroyMenu(menu)`.
        unsafe {
            let menu = CreatePopupMenu().ok()?;

            let append_item = |m, flags, id: usize, text: &str| {
                let w = to_wide_null(text);
                let _ = AppendMenuW(m, flags, id, PCWSTR(w.as_ptr()));
            };

            append_item(
                menu,
                MF_STRING,
                CMD_OPEN_DASHBOARD as usize,
                tr(is_en, "打开 DayDial 仪表盘", "Open DayDial Dashboard"),
            );
            let offline_lbl = match ms.recent_away_span {
                Some((s, e)) if e > s => {
                    let dur = fmt_capsule_dur(e.saturating_sub(s).clamp(0, u32::MAX as i64) as u32);
                    if is_en {
                        format!("Log Recent Away ({dur})…")
                    } else {
                        format!("补录刚才离开时段 ({dur})…")
                    }
                }
                _ => tr(is_en, "补录离线活动…", "Log Offline Activity…").to_string(),
            };
            append_item(menu, MF_STRING, CMD_OFFLINE_LOG as usize, &offline_lbl);
            append_item(
                menu,
                MF_STRING,
                CMD_COPY_DAILY_MD as usize,
                tr(is_en, "复制今日 Markdown 日报", "Copy Today's Markdown"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            // Focus / Break Timer controls
            match ms.timer_phase {
                FocusTimerPhase::Idle => {
                    if let Ok(focus_sub) = CreatePopupMenu() {
                        append_item(
                            focus_sub,
                            MF_STRING,
                            CMD_FOCUS_25M as usize,
                            tr(is_en, "专注 25 分钟", "Focus 25 min"),
                        );
                        append_item(
                            focus_sub,
                            MF_STRING,
                            CMD_FOCUS_45M as usize,
                            tr(is_en, "专注 45 分钟", "Focus 45 min"),
                        );
                        append_item(
                            focus_sub,
                            MF_STRING,
                            CMD_FOCUS_60M as usize,
                            tr(is_en, "专注 60 分钟", "Focus 60 min"),
                        );
                        let _ = AppendMenuW(focus_sub, MF_SEPARATOR, 0, PCWSTR::null());
                        append_item(
                            focus_sub,
                            MF_STRING,
                            CMD_BREAK_5M as usize,
                            tr(is_en, "休息 5 分钟", "Break 5 min"),
                        );
                        let focus_lbl = to_wide_null(tr(is_en, "专注倒计时", "Focus Sprint"));
                        let _ = AppendMenuW(
                            menu,
                            MF_POPUP,
                            focus_sub.0 as usize,
                            PCWSTR(focus_lbl.as_ptr()),
                        );
                    }
                }
                FocusTimerPhase::Focusing => {
                    let rem = fmt_countdown_mmss(ms.timer_remaining_secs);
                    let pause_lbl = if is_en {
                        format!("Pause Focus ({rem} left)")
                    } else {
                        format!("暂停专注计时 (剩余 {rem})")
                    };
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_TOGGLE_PAUSE as usize,
                        &pause_lbl,
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_EXTEND_5M as usize,
                        tr(is_en, "专注加时 5 分钟", "Extend Focus +5 min"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_EXTEND_10M as usize,
                        tr(is_en, "专注加时 10 分钟", "Extend Focus +10 min"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_BREAK_5M as usize,
                        tr(is_en, "立即休息 5 分钟", "Take 5-min Break Now"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_STOP as usize,
                        tr(is_en, "结束专注计时", "Stop Focus Timer"),
                    );
                }
                FocusTimerPhase::Paused => {
                    let rem = fmt_countdown_mmss(ms.timer_remaining_secs);
                    let resume_lbl = if is_en {
                        format!("Resume Focus (paused {rem})")
                    } else {
                        format!("继续专注 (已暂停 {rem})")
                    };
                    append_item(
                        menu,
                        MF_STRING | MF_CHECKED,
                        CMD_FOCUS_TOGGLE_PAUSE as usize,
                        &resume_lbl,
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_EXTEND_5M as usize,
                        tr(is_en, "专注加时 5 分钟", "Extend Focus +5 min"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_STOP as usize,
                        tr(is_en, "结束专注计时", "Stop Focus Timer"),
                    );
                }
                FocusTimerPhase::FocusDone => {
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_BREAK_5M as usize,
                        tr(is_en, "开始 5 分钟休息", "Start 5-min Break"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_EXTEND_5M as usize,
                        tr(is_en, "继续专注 5 分钟", "Continue Focus +5 min"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_EXTEND_10M as usize,
                        tr(is_en, "继续专注 10 分钟", "Continue Focus +10 min"),
                    );
                    append_item(
                        menu,
                        MF_STRING,
                        CMD_FOCUS_STOP as usize,
                        tr(is_en, "立即收回托盘", "Dismiss to Tray"),
                    );
                }
                FocusTimerPhase::Breaking => {
                    let rem = fmt_countdown_mmss(ms.timer_remaining_secs);
                    let stop_lbl = if is_en {
                        format!("End Break ({rem} left)")
                    } else {
                        format!("结束休息 (剩余 {rem})")
                    };
                    append_item(
                        menu,
                        MF_STRING | MF_CHECKED,
                        CMD_FOCUS_STOP as usize,
                        &stop_lbl,
                    );
                }
            }

            if ms.active_nudge {
                append_item(
                    menu,
                    MF_STRING,
                    CMD_SNOOZE_NUDGE as usize,
                    tr(is_en, "暂缓提醒 20 分钟", "Snooze Nudge 20 min"),
                );
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let priv_flags = MF_STRING | if ms.privacy_mode { MF_CHECKED } else { MF_UNCHECKED };
            append_item(
                menu,
                priv_flags,
                CMD_TOGGLE_PRIVACY as usize,
                tr(is_en, "一键脱敏模式 (P)", "Redact Screen & Exports (P)"),
            );

            // Timed Pause submenu (when tracking) OR top-level Resume item (when paused)
            if ms.paused {
                let resume_lbl = match ms.pause_remaining_secs.filter(|&s| s > 0) {
                    Some(rem) => {
                        if is_en {
                            format!("Resume Tracking ({} left)", fmt_capsule_dur(rem))
                        } else {
                            format!("恢复自动记录 (剩余 {})", fmt_capsule_dur(rem))
                        }
                    }
                    None => tr(is_en, "恢复自动记录", "Resume Tracking").to_string(),
                };
                append_item(
                    menu,
                    MF_STRING | MF_CHECKED,
                    CMD_RESUME_TRACKING as usize,
                    &resume_lbl,
                );
            } else if let Ok(pause_sub) = CreatePopupMenu() {
                append_item(
                    pause_sub,
                    MF_STRING,
                    CMD_PAUSE_30M as usize,
                    tr(is_en, "暂停 30 分钟", "Pause 30 min"),
                );
                append_item(
                    pause_sub,
                    MF_STRING,
                    CMD_PAUSE_60M as usize,
                    tr(is_en, "暂停 1 小时", "Pause 1 hour"),
                );
                let _ = AppendMenuW(pause_sub, MF_SEPARATOR, 0, PCWSTR::null());
                append_item(
                    pause_sub,
                    MF_STRING,
                    CMD_PAUSE_INDEFINITE as usize,
                    tr(is_en, "暂停直到手动恢复", "Pause Until Resumed"),
                );
                let pause_lbl = to_wide_null(tr(is_en, "暂停记录", "Pause Tracking"));
                let _ = AppendMenuW(
                    menu,
                    MF_POPUP,
                    pause_sub.0 as usize,
                    PCWSTR(pause_lbl.as_ptr()),
                );
            } else {
                append_item(
                    menu,
                    MF_STRING,
                    CMD_TOGGLE_PAUSE as usize,
                    tr(is_en, "暂停自动记录", "Pause Tracking"),
                );
            }

            let theme_lbl = if ms.theme_mode.is_dark() {
                tr(
                    is_en,
                    "切换到浅色主题 (Warm Paper)",
                    "Switch to Light Theme (Warm Paper)",
                )
            } else {
                tr(
                    is_en,
                    "切换到深色主题 (Obsidian)",
                    "Switch to Dark Theme (Obsidian)",
                )
            };
            append_item(menu, MF_STRING, CMD_TOGGLE_THEME as usize, theme_lbl);

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            // Only show dock/view submenu when pinned capsule is visible OR a pill is actively surfaced
            let show_pill_opts = cfg.visible || ms.timer_phase.is_active() || ms.active_nudge;
            if show_pill_opts {
                if let Ok(dock_sub) = CreatePopupMenu() {
                    append_item(
                        dock_sub,
                        MF_STRING
                            | if cfg.display_mode == CapsuleDisplayMode::DailyGoal {
                                MF_CHECKED
                            } else {
                                MF_UNCHECKED
                            },
                        CMD_DISPLAY_GOAL as usize,
                        tr(is_en, "显示今日深度目标进度", "Show Daily Deep Goal"),
                    );
                    append_item(
                        dock_sub,
                        MF_STRING
                            | if cfg.display_mode == CapsuleDisplayMode::CurrentActivity {
                                MF_CHECKED
                            } else {
                                MF_UNCHECKED
                            },
                        CMD_DISPLAY_ACTIVITY as usize,
                        tr(is_en, "显示当前专注应用", "Show Current App / Project"),
                    );
                    let _ = AppendMenuW(dock_sub, MF_SEPARATOR, 0, PCWSTR::null());
                    for (idx, anchor) in DockAnchor::ALL.iter().enumerate() {
                        let checked = cfg.custom_pos.is_none() && cfg.dock_anchor == *anchor;
                        let f = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
                        append_item(
                            dock_sub,
                            f,
                            (CMD_DOCK_BASE + idx as u32) as usize,
                            anchor.menu_label(is_en),
                        );
                    }
                    let _ = AppendMenuW(dock_sub, MF_SEPARATOR, 0, PCWSTR::null());
                    append_item(
                        dock_sub,
                        MF_STRING | if cfg.top_auto_hide { MF_CHECKED } else { MF_UNCHECKED },
                        CMD_TOGGLE_TOP_AUTO_HIDE as usize,
                        tr(is_en, "顶边自动隐藏", "Top-Edge Auto-Hide"),
                    );
                    append_item(
                        dock_sub,
                        MF_STRING | if cfg.compact { MF_CHECKED } else { MF_UNCHECKED },
                        CMD_TOGGLE_COMPACT as usize,
                        tr(is_en, "极简模式", "Compact Pill"),
                    );
                    append_item(
                        dock_sub,
                        MF_STRING | if cfg.hide_on_fullscreen { MF_CHECKED } else { MF_UNCHECKED },
                        CMD_TOGGLE_HIDE_FULLSCREEN as usize,
                        tr(is_en, "全屏时自动隐藏", "Hide in Fullscreen"),
                    );
                    let dock_lbl = to_wide_null(tr(is_en, "桌面浮条设置", "Floating Pill Options"));
                    let _ = AppendMenuW(
                        menu,
                        MF_POPUP,
                        dock_sub.0 as usize,
                        PCWSTR(dock_lbl.as_ptr()),
                    );
                }
            }

            append_item(
                menu,
                MF_STRING | if cfg.visible { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_VISIBLE as usize,
                if cfg.visible {
                    tr(
                        is_en,
                        "常驻桌面浮条（点击退回仅托盘）",
                        "Keep Floating Pill Visible",
                    )
                } else {
                    tr(is_en, "常驻桌面浮条", "Show Floating Focus Pill")
                },
            );
            if ms.is_packaged_msix {
                append_item(
                    menu,
                    MF_STRING,
                    CMD_TOGGLE_AUTOSTART as usize,
                    tr(
                        is_en,
                        "开机自启（Windows 启动设置）",
                        "Launch at Sign-in (Windows Settings)",
                    ),
                );
            } else {
                append_item(
                    menu,
                    MF_STRING | if ms.autostart { MF_CHECKED } else { MF_UNCHECKED },
                    CMD_TOGGLE_AUTOSTART as usize,
                    tr(is_en, "开机静默自启", "Launch at Sign-in"),
                );
            }
            append_item(
                menu,
                MF_STRING,
                CMD_OPEN_DATA_DIR as usize,
                tr(is_en, "打开本地数据目录", "Open Local Data Folder"),
            );
            append_item(
                menu,
                MF_STRING,
                CMD_OPEN_GITHUB as usize,
                tr(is_en, "开源主页 (GitHub) ★", "Star on GitHub ★"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append_item(
                menu,
                MF_STRING,
                CMD_QUIT as usize,
                tr(is_en, "退出 DayDial", "Quit DayDial"),
            );

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            )
            .0 as u32;
            let _ = DestroyMenu(menu);

            match cmd {
                CMD_OPEN_DASHBOARD => Some(CapsuleAction::OpenDashboard),
                CMD_OFFLINE_LOG => Some(CapsuleAction::OpenOfflineLog(ms.recent_away_span)),
                CMD_COPY_DAILY_MD => Some(CapsuleAction::CopyDailyMarkdown),
                CMD_TOGGLE_PRIVACY => Some(CapsuleAction::TogglePrivacy),
                CMD_TOGGLE_TOP_AUTO_HIDE => Some(CapsuleAction::ToggleTopAutoHide),
                CMD_TOGGLE_COMPACT => Some(CapsuleAction::ToggleCompact),
                CMD_TOGGLE_HIDE_FULLSCREEN => Some(CapsuleAction::ToggleHideFullscreen),
                CMD_TOGGLE_THEME => Some(CapsuleAction::ToggleTheme),
                CMD_TOGGLE_VISIBLE => Some(CapsuleAction::ToggleCapsuleVisible),
                CMD_TOGGLE_AUTOSTART => Some(CapsuleAction::ToggleAutostart),
                CMD_TOGGLE_PAUSE => Some(CapsuleAction::TogglePause),
                CMD_PAUSE_30M => Some(CapsuleAction::PauseForMinutes(30)),
                CMD_PAUSE_60M => Some(CapsuleAction::PauseForMinutes(60)),
                CMD_PAUSE_INDEFINITE => Some(CapsuleAction::PauseIndefinite),
                CMD_RESUME_TRACKING => Some(CapsuleAction::ResumeTracking),
                CMD_FOCUS_25M => Some(CapsuleAction::StartFocusTimer(25)),
                CMD_FOCUS_45M => Some(CapsuleAction::StartFocusTimer(45)),
                CMD_FOCUS_60M => Some(CapsuleAction::StartFocusTimer(60)),
                CMD_BREAK_5M => Some(CapsuleAction::StartBreakTimer(5)),
                CMD_FOCUS_TOGGLE_PAUSE => Some(CapsuleAction::TogglePauseFocusTimer),
                CMD_FOCUS_EXTEND_5M => Some(CapsuleAction::ExtendFocusTimer(5)),
                CMD_FOCUS_EXTEND_10M => Some(CapsuleAction::ExtendFocusTimer(10)),
                CMD_FOCUS_STOP => Some(CapsuleAction::StopFocusTimer),
                CMD_SNOOZE_NUDGE => Some(CapsuleAction::SnoozeNudge),
                CMD_DISPLAY_GOAL => Some(CapsuleAction::SetDisplayMode(CapsuleDisplayMode::DailyGoal)),
                CMD_DISPLAY_ACTIVITY => {
                    Some(CapsuleAction::SetDisplayMode(CapsuleDisplayMode::CurrentActivity))
                }
                CMD_OPEN_DATA_DIR => Some(CapsuleAction::OpenDataDir),
                CMD_OPEN_GITHUB => Some(CapsuleAction::OpenGithubRepo),
                CMD_QUIT => Some(CapsuleAction::Quit),
                x if (CMD_DOCK_BASE..CMD_DOCK_BASE + DockAnchor::ALL.len() as u32).contains(&x) => {
                    Some(CapsuleAction::SetDock(DockAnchor::ALL[(x - CMD_DOCK_BASE) as usize]))
                }
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_premultiplied_bgra_valid(w: i32, h: i32, buf: &[u8]) {
        assert!(w > 0 && h > 0);
        assert_eq!(buf.len(), (w * h * 4) as usize);
        let mut opaque_or_visible = 0usize;
        for px in buf.chunks_exact(4) {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            assert!(
                r <= a && g <= a && b <= a,
                "premultiplied alpha invariant violated: bgra=({b},{g},{r},{a})"
            );
            if a > 128 {
                opaque_or_visible += 1;
            }
        }
        assert!(opaque_or_visible > 100, "rendered capsule buffer appears empty");
    }

    #[test]
    fn capsule_renders_all_6_states_and_peek_strip_cleanly() {
        let mut renderer = CapsuleRenderer::new();
        let states = [
            LiveCapsuleState {
                status: CapsuleStatus::DeepFocus,
                label: "daydial-rs".into(),
                streak_secs: 47 * 60,
                today_active_secs: 6 * 3600 + 42 * 60,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::Shallow,
                label: "Figma".into(),
                streak_secs: 12 * 60,
                today_active_secs: 3 * 3600,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::MeetingMedia,
                label: "腾讯会议".into(),
                streak_secs: 32 * 60,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::Idle,
                today_active_secs: 5 * 3600 + 12 * 60,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::PrivacyLocked,
                label: "daydial-rs".into(),
                streak_secs: 47 * 60,
                privacy_mode: true,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::Paused,
                today_active_secs: 2 * 3600,
                tracking_paused: true,
                ..Default::default()
            },
        ];

        for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
            for st in &states {
                let cfg = CapsuleConfig::default();
                let (w, h, buf) = renderer.render_to_bgra(st, &cfg, theme, 144.0, false, false);
                assert_premultiplied_bgra_valid(w, h, &buf);

                let mini = CapsuleConfig {
                    compact: true,
                    ..Default::default()
                };
                let (mw, mh, mbuf) = renderer.render_to_bgra(st, &mini, theme, 144.0, true, false);
                assert_premultiplied_bgra_valid(mw, mh, &mbuf);
                assert!(mw < w, "minimal capsule should be narrower than standard");
            }
            // Top-edge auto-hide peek strip
            let (pw, ph, pbuf) = renderer.render_to_bgra(
                &states[0],
                &CapsuleConfig::default(),
                theme,
                144.0,
                false,
                true,
            );
            assert_premultiplied_bgra_valid(pw, ph, &pbuf);
        }
    }

    #[test]
    fn contact_sheet_renders_both_themes_with_non_empty_pixels() {
        let (w, h, bgra) = CapsuleRenderer::render_contact_sheet_bgra(144.0);
        assert_eq!(w, 1200);
        assert_eq!(h, 759);
        assert_premultiplied_bgra_valid(w, h, &bgra);

        let (rw, rh, rgba) = CapsuleRenderer::render_contact_sheet_rgba(96.0);
        assert_eq!((rw, rh), (800, 506));
        assert_eq!(rgba.len(), (rw * rh * 4) as usize);
    }

    #[test]
    fn drag_tracker_distinguishes_click_from_drag_and_snaps() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let mut t = CapsuleDragTracker::default();
        t.begin((500, 500), (400, 400));
        assert_eq!(t.update((502, 501)), None);
        assert_eq!(
            t.finish(work, (400, 400), 260, 52, 10, 1.0),
            DragReleaseOutcome::Clicked
        );

        t.begin((500, 500), (400, 400));
        let moved = t.update((960, 10)).expect("drag beyond threshold");
        assert_eq!(moved, (860, -90));
        let out = t.finish(work, (830, -4), 260, 52, 10, 1.0);
        assert_eq!(
            out,
            DragReleaseOutcome::Moved {
                snapped_anchor: Some(DockAnchor::TopCenter),
                custom_pos: None,
            }
        );
    }

    #[test]
    fn privacy_mode_never_shows_raw_project_label_in_capsule() {
        let st = LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "secret-company-repo".into(),
            app_name: "VS Code".into(),
            privacy_mode: true,
            ..Default::default()
        };
        let shown = capsule_display_label(&st);
        assert!(!shown.contains("secret"));
        assert_eq!(shown, "项目 A");

        let lines = hover_tooltip_lines(&st);
        assert_eq!(lines[0], "项目 A");
        assert!(!lines.iter().any(|l| l.contains("secret")));

        // Real project literally starting with "项目 " must never pass through unredacted
        let sneaky = LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "项目 客户A".into(),
            app_name: "VS Code".into(),
            privacy_mode: true,
            redacted: false,
            ..Default::default()
        };
        assert_eq!(capsule_display_label(&sneaky), "项目 A");
        assert!(!hover_tooltip_lines(&sneaky).iter().any(|l| l.contains("客户A")));

        // Properly redacted capsule via Redactor preserves its language-matched alias
        let mut en_red = daydial_core::privacy::Redactor::new(true, daydial_core::model::LanguageMode::En);
        let red_en = en_red.redact_capsule_state(&sneaky);
        assert!(red_en.redacted);
        assert_eq!(capsule_display_label(&red_en), "Project Alpha");
    }

    #[test]
    fn lighter_standard_pill_and_three_line_pure_data_tooltip_fit_cleanly() {
        let surf = CpuCapsuleSurface::new(32, 32, 96.0).expect("cpu surface");
        let st = LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "daydial-rs".into(),
            app_name: "VS Code".into(),
            streak_secs: 47 * 60,
            streak_start_hhmm: "10:15".into(),
            today_active_secs: 6 * 3600 + 42 * 60,
            today_deep_secs: 4 * 3600 + 42 * 60,
            today_longest_deep_secs: 87 * 60,
            today_switches: 21,
            ..Default::default()
        };
        let (pw, ph) =
            CapsuleRenderer::compute_body_dip(&surf, &st, CapsuleDisplayMode::CurrentActivity, false);
        assert!(
            (PILL_W_MIN_DIP..=PILL_W_MAX_DIP).contains(&pw),
            "expected slimmer pill in 168..=218 DIP, got {pw}"
        );
        assert_eq!(ph, PILL_H_STD_DIP);

        let lines = hover_tooltip_lines(&st);
        assert_eq!(lines[0], "daydial-rs · VS Code");
        assert_eq!(lines[1], "当前连续专注: 47m (10:15 起)");
        assert_eq!(lines[2], "今日活跃 6h 42m · 深度 4h 42m · 最长 1h 27m");
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("左键打开面板") || l.contains("右键菜单")),
            "tutorial copy must not appear in hover tooltip"
        );
        let l3_w = surf.measure_text_dip(&lines[2], CapsuleFontKind::UiSmall);
        assert!(
            l3_w <= TOOLTIP_W_DIP - 24.0,
            "tooltip line 3 ({l3_w} DIP) must fit cleanly inside {} DIP without truncation",
            TOOLTIP_W_DIP - 24.0
        );
    }

    #[test]
    fn focus_timer_daily_goal_and_soft_nudges_render_cleanly_without_privacy_leaks() {
        let mut renderer = CapsuleRenderer::new();
        let surf = CpuCapsuleSurface::new(32, 32, 96.0).expect("cpu surface");

        let focus_st = LiveCapsuleState {
            status: CapsuleStatus::FocusTimer,
            label: "secret-repo".into(),
            app_name: "VS Code".into(),
            timer_phase: FocusTimerPhase::Focusing,
            timer_remaining_secs: 14 * 60 + 28,
            timer_total_secs: 25 * 60,
            timer_distractions: 1,
            today_active_secs: 3 * 3600,
            today_deep_secs: 1 * 3600 + 42 * 60,
            today_deep_goal_secs: 7_200,
            privacy_mode: true,
            ..Default::default()
        };
        assert_eq!(
            capsule_display_label_for(&focus_st, CapsuleDisplayMode::DailyGoal),
            "专注中"
        );
        assert_eq!(
            capsule_timer_str_for(&focus_st, CapsuleDisplayMode::DailyGoal, false),
            "14:28"
        );
        assert!(
            !hover_tooltip_lines(&focus_st)
                .iter()
                .any(|l| l.contains("secret")),
            "focus timer tooltip must never leak project name in privacy mode"
        );

        let goal_st = LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "secret-repo".into(),
            today_active_secs: 4 * 3600,
            today_deep_secs: 1 * 3600 + 42 * 60,
            today_deep_goal_secs: 7_200,
            privacy_mode: true,
            ..Default::default()
        };
        assert_eq!(
            capsule_display_label_for(&goal_st, CapsuleDisplayMode::DailyGoal),
            "今日深度"
        );
        assert_eq!(
            capsule_timer_str_for(&goal_st, CapsuleDisplayMode::DailyGoal, false),
            "1h 42m/2h"
        );
        let (gw, _) =
            CapsuleRenderer::compute_body_dip(&surf, &goal_st, CapsuleDisplayMode::DailyGoal, false);
        assert!((PILL_W_MIN_DIP..=PILL_W_MAX_DIP).contains(&gw));

        let distract_st = LiveCapsuleState {
            status: CapsuleStatus::DistractionAlert,
            label: "secret-site.com".into(),
            distraction_streak_secs: 18 * 60,
            privacy_mode: true,
            ..Default::default()
        };
        let stretch_st = LiveCapsuleState {
            status: CapsuleStatus::StretchAlert,
            continuous_screen_secs: 64 * 60,
            ..Default::default()
        };
        assert_eq!(
            capsule_display_label_for(&distract_st, CapsuleDisplayMode::DailyGoal),
            "分心提醒"
        );
        assert_eq!(
            capsule_timer_str_for(&distract_st, CapsuleDisplayMode::DailyGoal, false),
            "18m"
        );
        assert_eq!(
            capsule_display_label_for(&stretch_st, CapsuleDisplayMode::DailyGoal),
            "连续用屏"
        );
        assert_eq!(
            capsule_timer_str_for(&stretch_st, CapsuleDisplayMode::DailyGoal, false),
            "1h 04m"
        );
        assert!(!hover_tooltip_lines(&distract_st)
            .iter()
            .any(|l| l.contains("secret")));

        for st in [&focus_st, &goal_st, &distract_st, &stretch_st] {
            for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
                let (w, h, buf) = renderer.render_to_bgra(
                    st,
                    &CapsuleConfig::default(),
                    theme,
                    144.0,
                    false,
                    false,
                );
                assert_premultiplied_bgra_valid(w, h, &buf);
            }
        }
    }

    #[test]
    fn paused_sdf_glyph_and_timed_countdown_render_distinct_from_idle() {
        let mut renderer = CapsuleRenderer::new();
        let cfg = CapsuleConfig::default();

        let idle_st = LiveCapsuleState {
            status: CapsuleStatus::Idle,
            today_active_secs: 5 * 3600 + 12 * 60,
            ..Default::default()
        };
        let paused_indef = LiveCapsuleState {
            status: CapsuleStatus::Paused,
            tracking_paused: true,
            streak_secs: 0,
            today_active_secs: 5 * 3600 + 12 * 60,
            ..Default::default()
        };
        let paused_timed = LiveCapsuleState {
            status: CapsuleStatus::Paused,
            tracking_paused: true,
            streak_secs: 28 * 60,
            today_active_secs: 5 * 3600 + 12 * 60,
            ..Default::default()
        };

        assert_eq!(capsule_timer_str(&paused_indef), "5h 12m");
        assert_eq!(capsule_timer_str(&paused_timed), "28m");
        assert_eq!(
            hover_tooltip_lines(&paused_timed)[1],
            "当前状态: 已暂停（剩余 28m 自动恢复）"
        );
        assert_eq!(
            hover_tooltip_lines(&paused_indef)[1],
            "当前状态: 已手动暂停记录"
        );

        for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
            let (iw, ih, ibuf) = renderer.render_to_bgra(&idle_st, &cfg, theme, 144.0, false, false);
            let (pw, ph, pbuf) = renderer.render_to_bgra(&paused_timed, &cfg, theme, 144.0, false, false);
            let (uw, uh, ubuf) = renderer.render_to_bgra(&paused_indef, &cfg, theme, 144.0, false, false);
            assert_premultiplied_bgra_valid(iw, ih, &ibuf);
            assert_premultiplied_bgra_valid(pw, ph, &pbuf);
            assert_premultiplied_bgra_valid(uw, uh, &ubuf);
            assert_ne!(ibuf, ubuf, "Paused SDF glyph must render visually distinct from Idle");
            assert_ne!(pbuf, ubuf, "Timed pause countdown must render distinct from indefinite pause");
        }
    }

    #[test]
    fn capsule_renderer_is_zero_alloc_when_hidden_and_releases_surfaces_cleanly() {
        let mut renderer = CapsuleRenderer::new();
        assert!(!renderer.has_surface());
        assert!(!renderer.has_tooltip_surface());

        let st = LiveCapsuleState {
            status: CapsuleStatus::DeepFocus,
            label: "daydial-rs".into(),
            app_name: "VS Code".into(),
            streak_secs: 32 * 60,
            today_active_secs: 3 * 3600,
            today_deep_secs: 2 * 3600,
            ..Default::default()
        };
        let cfg = CapsuleConfig::default();

        // Presenting with null HWND renders into surface with zero BGRA Vec copy
        let (pw, ph) = renderer
            .present_to_hwnd(HWND::default(), (0, 0), &st, &cfg, ThemeMode::Paper, 144.0, false, false)
            .expect("present pill");
        assert!(pw > 0 && ph > 0);
        assert!(renderer.has_surface());
        assert!(!renderer.has_tooltip_surface());

        // Tooltip surface allocates lazily and keeps its 2x text strip strictly smaller than full 2w*2h
        let (tw, th) = renderer
            .present_tooltip_to_hwnd(HWND::default(), (0, 0), &st, ThemeMode::Paper, 144.0)
            .expect("present tooltip");
        assert!(tw > 0 && th > 0);
        assert!(renderer.has_tooltip_surface());
        if let Some(tsurf) = &renderer.tooltip_surface {
            assert!(
                tsurf.text_h < th * 2,
                "tooltip text strip ({}px) should stay compact vs full 2x height ({}px)",
                tsurf.text_h,
                th * 2
            );
        }

        // Releasing tooltip frees tooltip surface while keeping pill surface
        renderer.release_tooltip_surface();
        assert!(renderer.has_surface());
        assert!(!renderer.has_tooltip_surface());

        // Releasing all surfaces returns to zero GDI DIBs / HFONTs, and re-rendering works cleanly
        renderer.release_surfaces();
        assert!(!renderer.has_surface());
        assert!(!renderer.has_tooltip_surface());
        let (w2, h2, buf2) = renderer.render_to_bgra(&st, &cfg, ThemeMode::Obsidian, 144.0, false, false);
        assert_premultiplied_bgra_valid(w2, h2, &buf2);
        renderer.release_surfaces();
        assert!(!renderer.has_surface());
    }

    #[test]
    fn focus_timer_paused_and_done_countdown_render_cleanly_without_privacy_leaks() {
        let mut renderer = CapsuleRenderer::new();
        let cfg = CapsuleConfig::default();

        let focusing_st = LiveCapsuleState {
            status: CapsuleStatus::FocusTimer,
            label: "secret-repo".into(),
            timer_phase: FocusTimerPhase::Focusing,
            timer_remaining_secs: 14 * 60 + 28,
            timer_total_secs: 25 * 60,
            privacy_mode: true,
            ..Default::default()
        };
        let paused_st = LiveCapsuleState {
            timer_phase: FocusTimerPhase::Paused,
            ..focusing_st.clone()
        };
        let done_st = LiveCapsuleState {
            status: CapsuleStatus::FocusBreak,
            label: "secret-repo".into(),
            timer_phase: FocusTimerPhase::FocusDone,
            timer_remaining_secs: 18,
            timer_total_secs: 25 * 60,
            privacy_mode: true,
            ..Default::default()
        };

        assert_eq!(
            capsule_display_label_for(&paused_st, CapsuleDisplayMode::DailyGoal),
            "已暂停"
        );
        assert_eq!(
            capsule_timer_str_for(&paused_st, CapsuleDisplayMode::DailyGoal, false),
            "14:28"
        );
        let paused_lines = hover_tooltip_lines(&paused_st);
        assert!(paused_lines[0].contains("专注已暂停"));
        assert!(paused_lines[1].contains("已暂停 14:28"));
        assert!(!paused_lines.iter().any(|l| l.contains("secret")));

        assert_eq!(
            capsule_display_label_for(&done_st, CapsuleDisplayMode::DailyGoal),
            "专注完成"
        );
        assert_eq!(
            capsule_timer_str_for(&done_st, CapsuleDisplayMode::DailyGoal, false),
            "18s收起"
        );
        let done_lines = hover_tooltip_lines(&done_st);
        assert!(done_lines[1].contains("18s 后自动收回托盘"));
        assert!(!done_lines.iter().any(|l| l.contains("secret")));

        for theme in [ThemeMode::Paper, ThemeMode::Obsidian] {
            let (fw, fh, fbuf) = renderer.render_to_bgra(&focusing_st, &cfg, theme, 144.0, false, false);
            let (pw, ph, pbuf) = renderer.render_to_bgra(&paused_st, &cfg, theme, 144.0, false, false);
            let (dw, dh, dbuf) = renderer.render_to_bgra(&done_st, &cfg, theme, 144.0, false, false);
            assert_premultiplied_bgra_valid(fw, fh, &fbuf);
            assert_premultiplied_bgra_valid(pw, ph, &pbuf);
            assert_premultiplied_bgra_valid(dw, dh, &dbuf);
            assert_ne!(fbuf, pbuf, "Paused focus pill must render visually distinct from Focusing");
        }
    }

    #[test]
    fn english_capsule_and_hover_tooltip_render_all_states_with_privacy_zero_leak() {
        let mut renderer = CapsuleRenderer::new();
        let cfg = CapsuleConfig::default();

        let states = [
            LiveCapsuleState {
                status: CapsuleStatus::DeepFocus,
                language: LanguageMode::En,
                label: "daydial-rs".into(),
                app_name: "VS Code".into(),
                category: Category::Engineering,
                streak_secs: 47 * 60,
                today_active_secs: 18_420,
                today_deep_secs: 11_700,
                today_longest_deep_secs: 5_220,
                today_deep_goal_secs: 7_200,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::PrivacyLocked,
                language: LanguageMode::En,
                privacy_mode: true,
                label: "secret-acq-2026".into(),
                app_name: "Chrome · secret.internal.corp".into(),
                category: Category::ResearchWeb,
                streak_secs: 1_200,
                today_active_secs: 18_420,
                today_deep_secs: 11_700,
                today_longest_deep_secs: 5_220,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::Paused,
                language: LanguageMode::En,
                tracking_paused: true,
                streak_secs: 1_500,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::FocusTimer,
                language: LanguageMode::En,
                timer_phase: FocusTimerPhase::Focusing,
                timer_remaining_secs: 24 * 60 + 15,
                timer_total_secs: 25 * 60,
                label: "daydial-rs".into(),
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::FocusBreak,
                language: LanguageMode::En,
                timer_phase: FocusTimerPhase::FocusDone,
                timer_remaining_secs: 22,
                timer_total_secs: 25 * 60,
                ..Default::default()
            },
            LiveCapsuleState {
                status: CapsuleStatus::DistractionAlert,
                language: LanguageMode::En,
                distraction_streak_secs: 18 * 60,
                today_active_secs: 9_000,
                today_deep_secs: 3_600,
                today_longest_deep_secs: 2_400,
                ..Default::default()
            },
        ];

        assert_eq!(
            capsule_display_label_for(&states[1], CapsuleDisplayMode::DailyGoal),
            "Daily Deep"
        );
        assert_eq!(
            capsule_display_label_for(&states[1], CapsuleDisplayMode::CurrentActivity),
            "Project Alpha"
        );
        assert_eq!(
            capsule_display_label_for(&states[2], CapsuleDisplayMode::DailyGoal),
            "Paused"
        );
        assert_eq!(
            capsule_display_label_for(&states[3], CapsuleDisplayMode::DailyGoal),
            "Focusing"
        );
        assert_eq!(
            capsule_display_label_for(&states[4], CapsuleDisplayMode::DailyGoal),
            "Sprint Done"
        );

        let priv_lines = hover_tooltip_lines(&states[1]);
        assert_eq!(priv_lines[0], "Project Alpha");
        assert!(priv_lines[1].starts_with("Current streak: "));
        assert!(priv_lines[2].starts_with("Today "));
        assert!(
            !priv_lines.iter().any(|l| l.contains("secret")),
            "English capsule tooltip must never leak raw project/domain under Privacy Mode"
        );

        for st in &states {
            let lines = hover_tooltip_lines(st);
            assert!(lines[2].starts_with("Today "));
            let (w, h, buf) = renderer.render_to_bgra(st, &cfg, ThemeMode::Paper, 144.0, false, false);
            assert_premultiplied_bgra_valid(w, h, &buf);
            let (tw, th) = renderer
                .present_tooltip_to_hwnd(HWND::default(), (0, 0), st, ThemeMode::Obsidian, 144.0)
                .expect("render English tooltip surface");
            assert!(tw > 0 && th > 0);
        }

        // Verify English Line 3 fits inside TOOLTIP_W_DIP - 24.0 DIP
        if let Some(tsurf) = renderer.tooltip_surface.as_mut() {
            let l3_w = tsurf.measure_text_dip(&priv_lines[2], CapsuleFontKind::UiSmall);
            assert!(
                l3_w <= TOOLTIP_W_DIP - 24.0,
                "English tooltip line 3 ({l3_w:.1} DIP) must fit inside {:.1} DIP",
                TOOLTIP_W_DIP - 24.0
            );
        }
    }
}
