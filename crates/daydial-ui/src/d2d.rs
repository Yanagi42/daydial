//! Panel-only Direct2D (`ID2D1HwndRenderTarget` software WARP), DirectWrite (`DashFonts`),
//! and WIC offscreen `IWICBitmap` PNG encoder.
//!
//! CRITICAL ISOLATION GUARANTEE:
//! `D2D1CreateFactory` and `DWriteCreateFactory` are loaded dynamically via `LoadLibraryExW`
//! (`LOAD_LIBRARY_SEARCH_SYSTEM32`) + `GetProcAddress` so `d2d1.dll`, `dwrite.dll`,
//! `d3d10warp.dll`, and `windowscodecs.dll` NEVER appear in `daydial.exe`'s static IAT,
//! are NEVER loaded inside the 4–5 MB resident daemon, and cannot be hijacked via DLL search order!

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::{size_of, transmute, zeroed};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use windows::core::{s, w, Error, Interface, Result, GUID, HRESULT, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{FreeLibrary, BOOL, GENERIC_WRITE, HANDLE, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1DeviceContext, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1PathGeometry, ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_OPTIONS,
    D2D1_FACTORY_TYPE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_LINE_JOIN_ROUND, D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat, DWRITE_FACTORY_TYPE,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmap, IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON};

use crate::theme::{ColorF, Theme};

const UTF16_STACK_CAP: usize = 128;
const MEASURE_CACHE_MAX: usize = 256;
const APP_ICON_CACHE_MAX: usize = 96;
const ICON_EXTRACT_PX: i32 = 32;

/// Direct2D `D2DERR_RECREATE_TARGET` HRESULT (`0x8899000C`).
pub fn is_recreate_target_err(err: &Error) -> bool {
    err.code().0 as u32 == 0x8899_000C
}

// ============================================================================
// Dynamic Factory Loaders (zero static d2d1.dll / dwrite.dll IAT imports!)
// ============================================================================

type D2D1CreateFactoryFn = unsafe extern "system" fn(
    factory_type: D2D1_FACTORY_TYPE,
    riid: *const GUID,
    factory_options: *const D2D1_FACTORY_OPTIONS,
    factory: *mut *mut c_void,
) -> HRESULT;

type DWriteCreateFactoryFn = unsafe extern "system" fn(
    factory_type: DWRITE_FACTORY_TYPE,
    iid: *const GUID,
    factory: *mut *mut c_void,
) -> HRESULT;

static D2D1_CREATE_FACTORY_FN: OnceLock<std::result::Result<usize, i32>> = OnceLock::new();
static DWRITE_CREATE_FACTORY_FN: OnceLock<std::result::Result<usize, i32>> = OnceLock::new();

fn resolve_d2d1_create_factory() -> Result<D2D1CreateFactoryFn> {
    let cached = *D2D1_CREATE_FACTORY_FN.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW(w!("d2d1.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)`.
        // Contract (Win32 `LoadLibraryExW`): `lpLibFileName` must be a valid NUL-terminated UTF-16
        // string; `hFile` must be reserved/null (`HANDLE::default()`); `LOAD_LIBRARY_SEARCH_SYSTEM32`
        // restricts lookup strictly to `%SystemRoot%\System32` (preventing DLL search-order hijacking).
        // Premises: `w!("d2d1.dll")` is a `'static` NUL-terminated UTF-16 literal (type-system fact);
        // `HANDLE::default()` is null.
        // Still holds: arguments are passed directly with no intervening mutation.
        // Postcondition: on `Ok(module)`, this `OnceLock` initializer owns a single process-wide
        // +1 refcount on `d2d1.dll` (released on lookup miss or kept pinned for process lifetime).
        let module = match unsafe {
            LoadLibraryExW(w!("d2d1.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        } {
            Ok(m) => m,
            Err(e) => return Err(e.code().0),
        };

        // SAFETY:
        // Operation: `GetProcAddress(module, s!("D2D1CreateFactory"))`.
        // Contract (Win32 `GetProcAddress`): `hModule` must be a valid loaded module handle and
        // `lpProcName` must be a valid NUL-terminated ANSI string.
        // Premises: `module` was returned by `LoadLibraryExW` above (postcondition);
        // `s!("D2D1CreateFactory")` is a `'static` NUL-terminated ASCII literal (type-system fact).
        // Still holds: no `FreeLibrary` or unload occurs between `LoadLibraryExW` and this call.
        // Postcondition: on `Some(proc)`, `proc` is a non-null code address inside system `d2d1.dll`.
        let Some(proc) = (unsafe { GetProcAddress(module, s!("D2D1CreateFactory")) }) else {
            let err = Error::from_win32();
            // SAFETY:
            // Operation: `FreeLibrary(module)`.
            // Contract (Win32 `FreeLibrary`): `hLibModule` must be a valid handle obtained from
            // `LoadLibrary*` with a matching refcount owned by this call.
            // Premises: `module` came from `LoadLibraryExW` above and has not been freed yet.
            // Still holds: reached only on immediate lookup failure before storing any pointer.
            // Postcondition: balances the +1 module refcount acquired above; `module` is never used again.
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(err.code().0);
        };

        Ok(proc as usize)
    });

    let addr = cached.map_err(|hr| Error::from_hresult(HRESULT(hr)))?;
    // SAFETY:
    // Operation: `transmute::<usize, D2D1CreateFactoryFn>(addr)`.
    // Contract (Rust Reference `mem::transmute`): `usize` and non-null function pointer have identical
    // size/alignment, and `addr` must be a valid non-null entry point matching `D2D1CreateFactoryFn`.
    // Premises: `D2D1_CREATE_FACTORY_FN` stores only a non-null `FARPROC` from `%SystemRoot%\System32\d2d1.dll`
    // export `"D2D1CreateFactory"`, whose Win32 SDK (`d2d1.h`) signature is `HRESULT WINAPI
    // D2D1CreateFactory(D2D1_FACTORY_TYPE, REFIID, CONST D2D1_FACTORY_OPTIONS*, void**)`;
    // the module refcount is never released on `Ok`.
    // Still holds: `OnceLock` is immutable after initialization and `d2d1.dll` remains mapped.
    // Postcondition: returns a valid callable function pointer for `D2D1CreateFactory`.
    Ok(unsafe { transmute::<usize, D2D1CreateFactoryFn>(addr) })
}

fn create_d2d_factory_dynamic() -> Result<ID2D1Factory> {
    let func = resolve_d2d1_create_factory()?;
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY:
    // Operation: indirect FFI call `func(...)` (`D2D1CreateFactory`).
    // Contract (Win32 `D2D1CreateFactory`): `riid` must point to a valid `GUID`, `pFactoryOptions`
    // may be null (using defaults), and `ppIFactory` must be a valid writable pointer to `*mut c_void`.
    // Premises: `func` was proved valid by `resolve_d2d1_create_factory`; `&ID2D1Factory::IID` is a
    // valid static `GUID` reference; `&mut raw` is a valid aligned stack slot exclusively borrowed
    // for this call; `d2d1.dll` stays pinned for process lifetime.
    // Still holds: no intervening state change before the call.
    // Postcondition: if `hr.is_ok()` and `!raw.is_null()`, `raw` holds a newly AddRef'd (+1)
    // `ID2D1Factory` COM interface pointer owned by the caller.
    let hr = unsafe {
        func(
            D2D1_FACTORY_TYPE_SINGLE_THREADED,
            &ID2D1Factory::IID,
            ptr::null(),
            &mut raw,
        )
    };
    hr.ok()?;
    if raw.is_null() {
        return Err(Error::from_hresult(HRESULT(0x8000_4003u32 as i32))); // E_POINTER
    }

    // SAFETY:
    // Operation: `ID2D1Factory::from_raw(raw)`.
    // Contract (`windows::core::Interface::from_raw`): `raw` must be a non-null, properly aligned
    // COM interface pointer implementing `ID2D1Factory` with an owned +1 reference count.
    // Premises: `D2D1CreateFactory` returned `SUCCEEDED(hr)` with `&ID2D1Factory::IID` (Win32 SDK
    // contract); the `raw.is_null()` runtime check rejected null; `d2d1.dll` remains mapped for
    // process lifetime via `D2D1_CREATE_FACTORY_FN`.
    // Still holds: `raw` has not been aliased or released since `func` wrote it.
    // Postcondition: ownership of the +1 COM reference count transfers to the returned `ID2D1Factory`,
    // which will call `IUnknown::Release` on `Drop`.
    Ok(unsafe { ID2D1Factory::from_raw(raw) })
}

fn resolve_dwrite_create_factory() -> Result<DWriteCreateFactoryFn> {
    let cached = *DWRITE_CREATE_FACTORY_FN.get_or_init(|| {
        // SAFETY:
        // Operation: `LoadLibraryExW(w!("dwrite.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)`.
        // Contract (Win32 `LoadLibraryExW`): `lpLibFileName` must be a valid NUL-terminated UTF-16
        // string; `hFile` must be null; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts lookup strictly to
        // `%SystemRoot%\System32` (preventing DLL search-order hijacking).
        // Premises: `w!("dwrite.dll")` is a `'static` NUL-terminated UTF-16 literal (type-system fact);
        // `HANDLE::default()` is null.
        // Still holds: arguments are passed directly with no intervening mutation.
        // Postcondition: on `Ok(module)`, this `OnceLock` initializer owns a single process-wide
        // +1 refcount on `dwrite.dll` (released on lookup miss or kept pinned for process lifetime).
        let module = match unsafe {
            LoadLibraryExW(w!("dwrite.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        } {
            Ok(m) => m,
            Err(e) => return Err(e.code().0),
        };

        // SAFETY:
        // Operation: `GetProcAddress(module, s!("DWriteCreateFactory"))`.
        // Contract (Win32 `GetProcAddress`): `hModule` must be a valid loaded module handle and
        // `lpProcName` must be a valid NUL-terminated ANSI string.
        // Premises: `module` was returned by `LoadLibraryExW` above (postcondition);
        // `s!("DWriteCreateFactory")` is a `'static` NUL-terminated ASCII literal (type-system fact).
        // Still holds: no unload occurs between `LoadLibraryExW` and this call.
        // Postcondition: on `Some(proc)`, `proc` is a non-null code address inside system `dwrite.dll`.
        let Some(proc) = (unsafe { GetProcAddress(module, s!("DWriteCreateFactory")) }) else {
            let err = Error::from_win32();
            // SAFETY:
            // Operation: `FreeLibrary(module)`.
            // Contract (Win32 `FreeLibrary`): `hLibModule` must be a valid handle obtained from
            // `LoadLibrary*` with a matching refcount owned by this call.
            // Premises: `module` came from `LoadLibraryExW` above and has not been freed yet.
            // Still holds: reached only on immediate lookup failure before storing any pointer.
            // Postcondition: balances the +1 module refcount acquired above; `module` is never used again.
            unsafe {
                let _ = FreeLibrary(module);
            }
            return Err(err.code().0);
        };

        Ok(proc as usize)
    });

    let addr = cached.map_err(|hr| Error::from_hresult(HRESULT(hr)))?;
    // SAFETY:
    // Operation: `transmute::<usize, DWriteCreateFactoryFn>(addr)`.
    // Contract (Rust Reference `mem::transmute`): identical size/alignment and exact match with
    // the target symbol's C signature.
    // Premises: `DWRITE_CREATE_FACTORY_FN` stores only a non-null `FARPROC` from
    // `%SystemRoot%\System32\dwrite.dll` export `"DWriteCreateFactory"`, whose Win32 SDK (`dwrite.h`)
    // signature is `HRESULT WINAPI DWriteCreateFactory(DWRITE_FACTORY_TYPE, REFIID, IUnknown**)`;
    // the module refcount is never released on `Ok`.
    // Still holds: `OnceLock` is immutable after initialization and `dwrite.dll` remains mapped.
    // Postcondition: returns a valid callable function pointer for `DWriteCreateFactory`.
    Ok(unsafe { transmute::<usize, DWriteCreateFactoryFn>(addr) })
}

fn create_dwrite_factory_dynamic() -> Result<IDWriteFactory> {
    let func = resolve_dwrite_create_factory()?;
    let mut raw: *mut c_void = ptr::null_mut();
    // SAFETY:
    // Operation: indirect FFI call `func(...)` (`DWriteCreateFactory`).
    // Contract (Win32 `DWriteCreateFactory`): `iid` must point to a valid `GUID` and `factory`
    // must be a valid writable pointer to `*mut c_void`.
    // Premises: `func` was proved valid by `resolve_dwrite_create_factory`; `&IDWriteFactory::IID`
    // is a valid static `GUID`; `&mut raw` is a valid aligned stack slot exclusively borrowed for
    // this call; `dwrite.dll` stays pinned for process lifetime.
    // Still holds: no intervening state change before the call.
    // Postcondition: if `hr.is_ok()` and `!raw.is_null()`, `raw` holds a newly AddRef'd (+1)
    // `IDWriteFactory` COM interface pointer owned by the caller.
    let hr = unsafe { func(DWRITE_FACTORY_TYPE_SHARED, &IDWriteFactory::IID, &mut raw) };
    hr.ok()?;
    if raw.is_null() {
        return Err(Error::from_hresult(HRESULT(0x8000_4003u32 as i32)));
    }

    // SAFETY:
    // Operation: `IDWriteFactory::from_raw(raw)`.
    // Contract (`windows::core::Interface::from_raw`): `raw` must be a non-null, properly aligned
    // COM interface pointer implementing `IDWriteFactory` with an owned +1 reference count.
    // Premises: `DWriteCreateFactory` returned `SUCCEEDED(hr)` with `&IDWriteFactory::IID`;
    // the `raw.is_null()` runtime check rejected null; `dwrite.dll` remains mapped for process
    // lifetime via `DWRITE_CREATE_FACTORY_FN`.
    // Still holds: `raw` has not been aliased or released since `func` wrote it.
    // Postcondition: ownership of the +1 COM reference count transfers to the returned `IDWriteFactory`.
    Ok(unsafe { IDWriteFactory::from_raw(raw) })
}

// ============================================================================
// Stack UTF-16 Helper & Caches (Gauge-grade zero-thrash brush/geometry caching)
// ============================================================================

#[inline]
fn with_utf16<R>(text: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    crate::platform::with_utf16::<UTF16_STACK_CAP, R>(text, f)
}

#[derive(Default)]
struct MeasureCache {
    by_fmt: Vec<(usize, HashMap<String, f32>)>,
    total: usize,
}

impl MeasureCache {
    #[inline]
    fn get(&self, fmt_key: usize, text: &str) -> Option<f32> {
        self.by_fmt
            .iter()
            .find(|(k, _)| *k == fmt_key)
            .and_then(|(_, m)| m.get(text))
            .copied()
    }

    fn insert(&mut self, fmt_key: usize, text: &str, width: f32) {
        if self.total >= MEASURE_CACHE_MAX {
            self.by_fmt.clear();
            self.total = 0;
        }
        if let Some((_, inner)) = self.by_fmt.iter_mut().find(|(k, _)| *k == fmt_key) {
            if inner.insert(text.to_string(), width).is_none() {
                self.total += 1;
            }
            return;
        }
        let mut inner = HashMap::new();
        inner.insert(text.to_string(), width);
        self.by_fmt.push((fmt_key, inner));
        self.total += 1;
    }

    fn clear_and_shrink(&mut self) {
        self.by_fmt.clear();
        self.by_fmt.shrink_to_fit();
        self.total = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GradKey {
    y0: u32,
    y1: u32,
    c0: [u32; 4],
    c1: [u32; 4],
}

impl GradKey {
    #[inline]
    fn new(y0: f32, y1: f32, c0: D2D1_COLOR_F, c1: D2D1_COLOR_F) -> Self {
        Self {
            y0: y0.to_bits(),
            y1: y1.to_bits(),
            c0: [c0.r.to_bits(), c0.g.to_bits(), c0.b.to_bits(), c0.a.to_bits()],
            c1: [c1.r.to_bits(), c1.g.to_bits(), c1.b.to_bits(), c1.a.to_bits()],
        }
    }
}

#[derive(Default)]
struct GradCache {
    slots: [Option<(GradKey, ID2D1LinearGradientBrush)>; 2],
    next_evict: usize,
}

impl GradCache {
    fn get(&self, key: GradKey) -> Option<ID2D1LinearGradientBrush> {
        for slot in &self.slots {
            if let Some((k, b)) = slot {
                if *k == key {
                    return Some(b.clone());
                }
            }
        }
        None
    }

    fn insert(&mut self, key: GradKey, brush: ID2D1LinearGradientBrush) {
        for slot in &mut self.slots {
            if slot.is_none() {
                *slot = Some((key, brush));
                return;
            }
        }
        let idx = self.next_evict % self.slots.len();
        self.slots[idx] = Some((key, brush));
        self.next_evict = (idx + 1) % self.slots.len();
    }

    fn clear(&mut self) {
        self.slots = [None, None];
        self.next_evict = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RingArcKey {
    radius_bits: u32,
    start_bits: u32,
    sweep_half_deg: u16,
}

impl RingArcKey {
    #[inline]
    fn new(radius: f32, start_rad: f32, sweep_rad: f32) -> (Self, f32) {
        let half_deg = (sweep_rad.to_degrees() * 2.0).round().clamp(1.0, 719.0) as u16;
        let q_sweep = (half_deg as f32 * 0.5).to_radians();
        (
            Self {
                radius_bits: radius.to_bits(),
                start_bits: start_rad.to_bits(),
                sweep_half_deg: half_deg,
            },
            q_sweep,
        )
    }
}

#[derive(Default)]
struct RingArcCache {
    slots: [Option<(RingArcKey, ID2D1PathGeometry)>; 4],
    next_evict: usize,
}

impl RingArcCache {
    fn get(&self, key: RingArcKey) -> Option<ID2D1PathGeometry> {
        for slot in &self.slots {
            if let Some((k, g)) = slot {
                if *k == key {
                    return Some(g.clone());
                }
            }
        }
        None
    }

    fn insert(&mut self, key: RingArcKey, geo: ID2D1PathGeometry) {
        for slot in &mut self.slots {
            if slot.is_none() {
                *slot = Some((key, geo));
                return;
            }
        }
        let idx = self.next_evict % self.slots.len();
        self.slots[idx] = Some((key, geo));
        self.next_evict = (idx + 1) % self.slots.len();
    }
}

struct ActiveBrushScope {
    rt_ptr: usize,
    solid: ID2D1SolidColorBrush,
    grads: GradCache,
}

thread_local! {
    static ACTIVE_BRUSHES: RefCell<Option<ActiveBrushScope>> = const { RefCell::new(None) };
}

struct BrushScopeGuard<'a> {
    grad_owner: &'a RefCell<GradCache>,
}

impl Drop for BrushScopeGuard<'_> {
    fn drop(&mut self) {
        ACTIVE_BRUSHES.with(|tls| {
            if let Some(active) = tls.borrow_mut().take() {
                *self.grad_owner.borrow_mut() = active.grads;
            }
        });
    }
}

fn enter_brush_scope<'a>(
    base: &ID2D1RenderTarget,
    solid: &Option<ID2D1SolidColorBrush>,
    grad_owner: &'a RefCell<GradCache>,
) -> Option<BrushScopeGuard<'a>> {
    let solid = solid.as_ref()?.clone();
    let grads = std::mem::take(&mut *grad_owner.borrow_mut());
    let rt_ptr = base.as_raw() as usize;
    ACTIVE_BRUSHES.with(|tls| {
        *tls.borrow_mut() = Some(ActiveBrushScope {
            rt_ptr,
            solid,
            grads,
        });
    });
    Some(BrushScopeGuard { grad_owner })
}

#[inline]
pub(crate) fn with_solid_brush(
    rt: &ID2D1RenderTarget,
    color: D2D1_COLOR_F,
    f: impl FnOnce(&ID2D1SolidColorBrush),
) {
    let rt_ptr = rt.as_raw() as usize;
    let mut f = Some(f);
    ACTIVE_BRUSHES.with(|tls| {
        let borrow = tls.borrow();
        if let Some(active) = borrow.as_ref() {
            if active.rt_ptr == rt_ptr {
                unsafe { active.solid.SetColor(&color) };
                if let Some(cb) = f.take() {
                    cb(&active.solid);
                }
            }
        }
    });
    if let Some(cb) = f {
        if let Some(b) = unsafe { rt.CreateSolidColorBrush(&color, None).ok() } {
            cb(&b);
        }
    }
}

// ============================================================================
// D2DFactories & DashFonts
// ============================================================================

pub struct D2DFactories {
    pub d2d: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    pub(crate) stroke_round_cap: Option<ID2D1StrokeStyle>,
    pub(crate) stroke_round_cap_join: Option<ID2D1StrokeStyle>,
    pub(crate) stroke_dashed: Option<ID2D1StrokeStyle>,
    pub(crate) brand_focus_arc_geo: Option<ID2D1PathGeometry>,
    measure_cache: RefCell<MeasureCache>,
    ring_arc_cache: RefCell<RingArcCache>,
}

/// Dynamically loads `d2d1.dll` from `System32` and creates a single-threaded `ID2D1Factory` (zero static IAT).
pub fn create_d2d_factory() -> Result<ID2D1Factory> {
    create_d2d_factory_dynamic()
}

/// Thread-transferable DirectWrite factory + prewarmed typography palette built on a background
/// worker thread so DirectWrite/font setup overlaps with HWND + `WindowSurface` creation.
pub struct SendDWriteInit {
    dwrite: IDWriteFactory,
    fonts: Fonts,
}

// SAFETY: `DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)` creates an agile, free-threaded
// DirectWrite factory (independent of COM STA). All `IDWriteTextFormat` objects inside `Fonts`
// are completely configured before handoff and immutable thereafter; `mono_family`/`ui_family`
// point to `'static` UTF-16 literals; and `SendDWriteInit` is uniquely moved once via `JoinHandle`.
unsafe impl Send for SendDWriteInit {}

/// Initializes DirectWrite (`DWRITE_FACTORY_TYPE_SHARED`) and prewarms `DashFonts` plus
/// DirectWrite's shared font-face/CJK-fallback shaping tables on a background thread,
/// hiding font file & fallback resolution behind `WindowSurface` creation on the UI thread.
pub fn init_dwrite_and_fonts_bg() -> Result<SendDWriteInit> {
    init_dwrite_and_fonts_bg_for_lang(false)
}

/// Language-aware variant of [`init_dwrite_and_fonts_bg`] selecting `Microsoft YaHei UI` first
/// for Chinese UI (eliminating Segoe/YaHei mixed-script metric jumps) and `Segoe UI Variable Text`
/// first for English UI.
pub fn init_dwrite_and_fonts_bg_for_lang(is_en: bool) -> Result<SendDWriteInit> {
    init_dwrite_and_fonts_bg_for_lang_and_font(is_en, "")
}

/// Language- and font-aware variant of [`init_dwrite_and_fonts_bg`]. `ui_font` is an optional
/// system font family name override; empty string follows the language default chain.
pub fn init_dwrite_and_fonts_bg_for_lang_and_font(
    is_en: bool,
    ui_font: &str,
) -> Result<SendDWriteInit> {
    let dwrite = create_dwrite_factory_dynamic()?;
    let fonts = Fonts::new_from_dwrite_lang_and_font(&dwrite, true, is_en, ui_font)?;
    fonts.prewarm_dwrite_shaping(&dwrite);
    Ok(SendDWriteInit { dwrite, fonts })
}

/// One installed system font family: `display` is the zh-CN localized name (or the primary
/// name when no zh-CN name exists), `english` is the en-US name (falling back to `display`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamily {
    pub display: String,
    pub english: String,
}

/// Enumerates installed system font families via DirectWrite, sorted by display name and
/// de-duplicated. Both the localized (zh-CN) display name and the en-US name are captured so
/// the picker's search box can match either.
pub fn list_system_font_families(dwrite: &IDWriteFactory) -> Vec<FontFamily> {
    let mut out: Vec<FontFamily> = Vec::new();
    let Some(coll) = D2DFactories::get_font_collection_from(dwrite) else {
        return out;
    };
    unsafe {
        let count = coll.GetFontFamilyCount();
        for i in 0..count {
            let Ok(fam) = coll.GetFontFamily(i) else {
                continue;
            };
            let Ok(names) = fam.GetFamilyNames() else {
                continue;
            };
            let pick = |locale: PCWSTR| -> Option<String> {
                let mut idx = 0u32;
                let mut exists = BOOL(0);
                let _ = names.FindLocaleName(locale, &mut idx, &mut exists);
                let use_idx = if exists.as_bool() { idx } else { 0 };
                let len = names.GetStringLength(use_idx).ok()?;
                let mut buf = vec![0u16; (len + 1) as usize];
                names.GetString(use_idx, &mut buf).ok()?;
                buf.truncate(len as usize);
                let s = String::from_utf16_lossy(&buf).trim().to_string();
                if s.is_empty() {
                    None
                } else {
                    Some(s)
                }
            };
            let display = pick(w!("zh-cn"));
            let english = pick(w!("en-us"));
            match (display, english) {
                (Some(d), Some(e)) => out.push(FontFamily { display: d, english: e }),
                (Some(d), None) => out.push(FontFamily {
                    english: d.clone(),
                    display: d,
                }),
                (None, Some(e)) => out.push(FontFamily {
                    display: e.clone(),
                    english: e,
                }),
                _ => {}
            }
        }
    }
    out.sort_by_key(|f| f.display.to_lowercase());
    out.dedup_by(|a, b| a.display.eq_ignore_ascii_case(&b.display));
    out
}

impl D2DFactories {
    pub fn from_parts(d2d: ID2D1Factory, dwrite: IDWriteFactory) -> Self {
        unsafe {
            let sp_cap = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                ..Default::default()
            };
            let stroke_round_cap = d2d.CreateStrokeStyle(&sp_cap, None).ok();

            let sp_cap_join = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let stroke_round_cap_join = d2d.CreateStrokeStyle(&sp_cap_join, None).ok();

            let sp_dash = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_FLAT,
                endCap: D2D1_CAP_STYLE_FLAT,
                dashCap: D2D1_CAP_STYLE_ROUND,
                dashStyle: D2D1_DASH_STYLE_CUSTOM,
                ..Default::default()
            };
            let dashes = [2.5_f32, 3.5_f32];
            let stroke_dashed = d2d.CreateStrokeStyle(&sp_dash, Some(&dashes)).ok();

            // Prebuilt 235° clockwise DayDial Chronometer focus arc starting at 12 o'clock
            let brand_focus_arc_geo =
                Self::build_centered_arc_geo(&d2d, 3.65, -0.5 * PI, 235.0_f32.to_radians());

            Self {
                d2d,
                dwrite,
                stroke_round_cap,
                stroke_round_cap_join,
                stroke_dashed,
                brand_focus_arc_geo,
                measure_cache: RefCell::new(MeasureCache::default()),
                ring_arc_cache: RefCell::new(RingArcCache::default()),
            }
        }
    }

    pub fn from_d2d_and_dwrite_init(d2d: ID2D1Factory, init: SendDWriteInit) -> (Self, Fonts) {
        (Self::from_parts(d2d, init.dwrite), init.fonts)
    }

    pub fn new() -> Result<Self> {
        let d2d = create_d2d_factory_dynamic()?;
        let dwrite = create_dwrite_factory_dynamic()?;
        Ok(Self::from_parts(d2d, dwrite))
    }

    fn get_or_build_ring_arc(
        &self,
        radius: f32,
        start_rad: f32,
        sweep_rad: f32,
    ) -> Option<ID2D1PathGeometry> {
        let (key, q_sweep) = RingArcKey::new(radius, start_rad, sweep_rad);
        if let Some(geo) = self.ring_arc_cache.borrow().get(key) {
            return Some(geo);
        }
        let geo = Self::build_centered_arc_geo(&self.d2d, radius, start_rad, q_sweep)?;
        self.ring_arc_cache.borrow_mut().insert(key, geo.clone());
        Some(geo)
    }

    fn build_centered_arc_geo(
        d2d: &ID2D1Factory,
        radius: f32,
        start_rad: f32,
        sweep_rad: f32,
    ) -> Option<ID2D1PathGeometry> {
        let end_rad = start_rad + sweep_rad;
        let sx = radius * start_rad.cos();
        let sy = radius * start_rad.sin();
        let ex = radius * end_rad.cos();
        let ey = radius * end_rad.sin();
        unsafe {
            let geo = d2d.CreatePathGeometry().ok()?;
            let sink = geo.Open().ok()?;
            sink.BeginFigure(pt(sx, sy), D2D1_FIGURE_BEGIN_HOLLOW);
            let seg = D2D1_ARC_SEGMENT {
                point: pt(ex, ey),
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if sweep_rad > PI {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            };
            sink.AddArc(&seg);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close().ok()?;
            Some(geo)
        }
    }

    fn get_font_collection_from(dwrite: &IDWriteFactory) -> Option<IDWriteFontCollection> {
        unsafe {
            let mut coll: Option<IDWriteFontCollection> = None;
            if dwrite.GetSystemFontCollection(&mut coll, false).is_ok() {
                coll
            } else {
                None
            }
        }
    }

    fn pick_from_collection(
        coll: Option<&IDWriteFontCollection>,
        candidates: &[PCWSTR],
        fallback: PCWSTR,
    ) -> PCWSTR {
        if let Some(c) = coll {
            unsafe {
                for &name in candidates {
                    let mut idx = 0u32;
                    let mut exists = BOOL(0);
                    if c.FindFamilyName(name, &mut idx, &mut exists).is_ok() && exists.as_bool() {
                        return name;
                    }
                }
            }
        }
        fallback
    }

    #[allow(clippy::too_many_arguments)]
    fn make_format_with_dwrite(
        dwrite: &IDWriteFactory,
        coll: Option<&IDWriteFontCollection>,
        family: PCWSTR,
        locale: PCWSTR,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        h_align: DWRITE_TEXT_ALIGNMENT,
        v_align: DWRITE_PARAGRAPH_ALIGNMENT,
        ellipsis: bool,
        wrap: bool,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let fmt = dwrite.CreateTextFormat(
                family,
                coll,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                locale,
            )?;
            fmt.SetTextAlignment(h_align)?;
            fmt.SetParagraphAlignment(v_align)?;
            fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })?;
            if ellipsis && !wrap {
                let sign = dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                fmt.SetTrimming(&trim, &sign)?;
            }
            Ok(fmt)
        }
    }

    pub fn clear_measure_cache(&self) {
        self.measure_cache.borrow_mut().clear_and_shrink();
    }

    /// Measures exact wrapped text height (in DIPs) when laid out inside `max_w` DIPs.
    pub fn measure_text_height_wrapped(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        max_w: f32,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let max_w = max_w.max(24.0);
        with_utf16(text, |wide| {
            if wide.is_empty() {
                return 0.0;
            }
            unsafe {
                if let Ok(layout) = self.dwrite.CreateTextLayout(wide, fmt, max_w, 600.0) {
                    let mut m: DWRITE_TEXT_METRICS = zeroed();
                    if layout.GetMetrics(&mut m).is_ok() {
                        return m.height.ceil().max(15.0);
                    }
                }
            }
            17.0
        })
    }

    pub fn measure_text_width_uncached(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        with_utf16(text, |wide| {
            if wide.is_empty() {
                return 0.0;
            }
            unsafe {
                if let Ok(layout) = self.dwrite.CreateTextLayout(wide, fmt, 1200.0, 120.0) {
                    let mut m: DWRITE_TEXT_METRICS = zeroed();
                    if layout.GetMetrics(&mut m).is_ok() {
                        return m.widthIncludingTrailingWhitespace.ceil();
                    }
                }
            }
            (text.chars().count() as f32 * 7.4).ceil()
        })
    }

    pub fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let fmt_key = fmt.as_raw() as usize;
        if let Some(cached) = self.measure_cache.borrow().get(fmt_key, text) {
            return cached;
        }
        let measured = self.measure_text_width_uncached(text, fmt);
        self.measure_cache.borrow_mut().insert(fmt_key, text, measured);
        measured
    }
}

/// Complete DirectWrite typography palette (`docs/DESIGN.md` Section 2.2).
pub struct DashFonts {
    pub ui_brand: IDWriteTextFormat,
    pub ui_section: IDWriteTextFormat,
    pub ui_tab: IDWriteTextFormat,
    pub ui_tab_active: IDWriteTextFormat,
    pub ui_reg: IDWriteTextFormat,
    pub ui_reg_semi: IDWriteTextFormat,
    pub ui_reg_center: IDWriteTextFormat,
    pub ui_small: IDWriteTextFormat,
    pub ui_small_wrap: IDWriteTextFormat,
    pub ui_small_center: IDWriteTextFormat,
    pub ui_small_right: IDWriteTextFormat,
    pub ui_micro: IDWriteTextFormat,
    pub ui_micro_wrap: IDWriteTextFormat,
    pub ui_micro_center: IDWriteTextFormat,
    pub ui_micro_right: IDWriteTextFormat,
    pub mono_hero: IDWriteTextFormat,
    pub mono_kpi_lg: IDWriteTextFormat,
    pub mono_kpi_center: IDWriteTextFormat,
    pub mono_med: IDWriteTextFormat,
    pub mono_med_right: IDWriteTextFormat,
    pub mono_small: IDWriteTextFormat,
    pub mono_small_center: IDWriteTextFormat,
    pub mono_small_right: IDWriteTextFormat,
}

impl DashFonts {
    fn new_from_dwrite(
        dwrite: &IDWriteFactory,
        coll: Option<&IDWriteFontCollection>,
        ui: PCWSTR,
        mono: PCWSTR,
        locale: PCWSTR,
    ) -> Result<Self> {
        let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
        let center = DWRITE_TEXT_ALIGNMENT_CENTER;
        let trail = DWRITE_TEXT_ALIGNMENT_TRAILING;
        let vc = DWRITE_PARAGRAPH_ALIGNMENT_CENTER;
        let vn = DWRITE_PARAGRAPH_ALIGNMENT_NEAR;
        let mk = |fam, sz, w, ha, va, el, wr| {
            D2DFactories::make_format_with_dwrite(dwrite, coll, fam, locale, sz, w, ha, va, el, wr)
        };

        Ok(Self {
            ui_brand: mk(ui, 15.0, DWRITE_FONT_WEIGHT_BOLD, lead, vc, false, false)?,
            ui_section: mk(ui, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, vc, true, false)?,
            ui_tab: mk(ui, 12.5, DWRITE_FONT_WEIGHT_MEDIUM, center, vc, false, false)?,
            ui_tab_active: mk(ui, 12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, center, vc, false, false)?,
            ui_reg: mk(ui, 12.5, DWRITE_FONT_WEIGHT_NORMAL, lead, vc, true, false)?,
            ui_reg_semi: mk(ui, 12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, vc, true, false)?,
            ui_reg_center: mk(ui, 12.5, DWRITE_FONT_WEIGHT_MEDIUM, center, vc, false, false)?,
            ui_small: mk(ui, 11.25, DWRITE_FONT_WEIGHT_NORMAL, lead, vc, true, false)?,
            ui_small_wrap: mk(ui, 11.25, DWRITE_FONT_WEIGHT_NORMAL, lead, vn, false, true)?,
            ui_small_center: mk(ui, 11.25, DWRITE_FONT_WEIGHT_MEDIUM, center, vc, true, false)?,
            ui_small_right: mk(ui, 11.25, DWRITE_FONT_WEIGHT_NORMAL, trail, vc, true, false)?,
            ui_micro: mk(ui, 10.5, DWRITE_FONT_WEIGHT_NORMAL, lead, vc, true, false)?,
            ui_micro_wrap: mk(ui, 10.5, DWRITE_FONT_WEIGHT_NORMAL, lead, vn, false, true)?,
            ui_micro_center: mk(ui, 10.5, DWRITE_FONT_WEIGHT_MEDIUM, center, vc, false, false)?,
            ui_micro_right: mk(ui, 10.5, DWRITE_FONT_WEIGHT_NORMAL, trail, vc, true, false)?,
            mono_hero: mk(mono, 26.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, vc, false, false)?,
            mono_kpi_lg: mk(mono, 21.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, lead, vc, false, false)?,
            mono_kpi_center: mk(mono, 16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, center, vc, false, false)?,
            mono_med: mk(mono, 12.25, DWRITE_FONT_WEIGHT_MEDIUM, lead, vc, false, false)?,
            mono_med_right: mk(mono, 11.75, DWRITE_FONT_WEIGHT_MEDIUM, trail, vc, false, false)?,
            mono_small: mk(mono, 11.0, DWRITE_FONT_WEIGHT_NORMAL, lead, vc, true, false)?,
            mono_small_center: mk(mono, 10.25, DWRITE_FONT_WEIGHT_NORMAL, center, vc, false, false)?,
            mono_small_right: mk(mono, 10.5, DWRITE_FONT_WEIGHT_NORMAL, trail, vc, true, false)?,
        })
    }
}

pub struct Fonts {
    mono_family: PCWSTR,
    ui_family: PCWSTR,
    is_en: bool,
    /// Optional user font-family override (system family name); empty = language default chain.
    ui_font_override: String,
    /// Stable UTF-16 buffer backing `ui_family` when `ui_font_override` is active.
    ui_family_buf: Vec<u16>,
    dash: RefCell<Option<DashFonts>>,
}

impl Fonts {
    fn pick_ui_family(coll: Option<&IDWriteFontCollection>, is_en: bool) -> PCWSTR {
        if is_en {
            D2DFactories::pick_from_collection(
                coll,
                &[
                    w!("Segoe UI Variable Text"),
                    w!("Segoe UI Variable"),
                    w!("Segoe UI"),
                    w!("Microsoft YaHei UI"),
                ],
                w!("Segoe UI"),
            )
        } else {
            D2DFactories::pick_from_collection(
                coll,
                &[
                    w!("Microsoft YaHei UI"),
                    w!("Segoe UI Variable Text"),
                    w!("Segoe UI Variable"),
                    w!("Segoe UI"),
                ],
                w!("Microsoft YaHei UI"),
            )
        }
    }

    /// Resolves the UI family: user override (when installed) first, then the language default
    /// chain. When the override is used, its UTF-16 buffer is stored in `buf` and the returned
    /// `PCWSTR` borrows from it (caller must keep `buf` alive as long as the pointer is used).
    fn resolve_ui_family(
        coll: Option<&IDWriteFontCollection>,
        is_en: bool,
        ui_font: &str,
        buf: &mut Vec<u16>,
    ) -> PCWSTR {
        let name = ui_font.trim();
        if !name.is_empty() {
            let wide = crate::platform::to_wide_null(name);
            let ptr = PCWSTR(wide.as_ptr());
            let installed = coll
                .map(|c| {
                    unsafe {
                        let mut idx = 0u32;
                        let mut exists = BOOL(0);
                        c.FindFamilyName(ptr, &mut idx, &mut exists).is_ok()
                            && exists.as_bool()
                    }
                })
                .unwrap_or(false);
            if installed {
                *buf = wide;
                return PCWSTR(buf.as_ptr());
            }
        }
        buf.clear();
        Self::pick_ui_family(coll, is_en)
    }

    fn locale_for(is_en: bool) -> PCWSTR {
        if is_en {
            w!("en-US")
        } else {
            w!("zh-CN")
        }
    }

    fn new_from_dwrite_lang(dwrite: &IDWriteFactory, prewarm: bool, is_en: bool) -> Result<Self> {
        Self::new_from_dwrite_lang_and_font(dwrite, prewarm, is_en, "")
    }

    fn new_from_dwrite_lang_and_font(
        dwrite: &IDWriteFactory,
        prewarm: bool,
        is_en: bool,
        ui_font: &str,
    ) -> Result<Self> {
        let coll = D2DFactories::get_font_collection_from(dwrite);
        let mono = D2DFactories::pick_from_collection(
            coll.as_ref(),
            &[w!("Cascadia Mono"), w!("Cascadia Code"), w!("Consolas")],
            w!("Consolas"),
        );
        let mut buf = Vec::new();
        let ui = Self::resolve_ui_family(coll.as_ref(), is_en, ui_font, &mut buf);
        let dash = if prewarm {
            Some(DashFonts::new_from_dwrite(
                dwrite,
                coll.as_ref(),
                ui,
                mono,
                Self::locale_for(is_en),
            )?)
        } else {
            None
        };

        Ok(Self {
            mono_family: mono,
            ui_family: ui,
            is_en,
            ui_font_override: ui_font.trim().to_string(),
            ui_family_buf: buf,
            dash: RefCell::new(dash),
        })
    }

    pub fn new(f: &D2DFactories) -> Result<Self> {
        Self::new_from_dwrite_lang(&f.dwrite, false, false)
    }

    pub fn new_for_lang(f: &D2DFactories, is_en: bool) -> Result<Self> {
        Self::new_from_dwrite_lang(&f.dwrite, false, is_en)
    }

    pub fn new_for_lang_and_font(f: &D2DFactories, is_en: bool, ui_font: &str) -> Result<Self> {
        Self::new_from_dwrite_lang_and_font(&f.dwrite, false, is_en, ui_font)
    }

    /// Switches DirectWrite UI font family & locale when the user toggles Chinese/English UI,
    /// clearing cached text widths so all layout measurements match the new font immediately.
    pub fn sync_language(&mut self, factories: &D2DFactories, is_en: bool) -> Result<()> {
        if self.is_en == is_en {
            return Ok(());
        }
        let coll = D2DFactories::get_font_collection_from(&factories.dwrite);
        self.is_en = is_en;
        let mut buf = std::mem::take(&mut self.ui_family_buf);
        self.ui_family =
            Self::resolve_ui_family(coll.as_ref(), is_en, &self.ui_font_override, &mut buf);
        self.ui_family_buf = buf;
        *self.dash.get_mut() = None;
        factories.clear_measure_cache();
        self.prewarm(factories)
    }

    /// Switches the UI font family override (empty = language default), clearing cached text
    /// widths and rebuilding `DashFonts` so layout measurements match the new font immediately.
    pub fn sync_font(&mut self, factories: &D2DFactories, ui_font: &str) -> Result<()> {
        let trimmed = ui_font.trim();
        if self.ui_font_override == trimmed {
            return Ok(());
        }
        let coll = D2DFactories::get_font_collection_from(&factories.dwrite);
        self.ui_font_override = trimmed.to_string();
        let mut buf = std::mem::take(&mut self.ui_family_buf);
        self.ui_family =
            Self::resolve_ui_family(coll.as_ref(), self.is_en, &self.ui_font_override, &mut buf);
        self.ui_family_buf = buf;
        *self.dash.get_mut() = None;
        factories.clear_measure_cache();
        self.prewarm(factories)
    }

    /// Prewarms DirectWrite's shared font-face, metric, and CJK fallback tables across the
    /// distinct family/weight pairs rendered on Frame 1 so the first `DrawText` avoids cold stalls.
    fn prewarm_dwrite_shaping(&self, dwrite: &IDWriteFactory) {
        let borrow = self.dash.borrow();
        let Some(df) = borrow.as_ref() else {
            return;
        };
        with_utf16("DAYDIAL 今日活跃深度专注 0123456789%hm:–·", |wide| {
            let fmts = [
                &df.ui_brand,
                &df.ui_section,
                &df.ui_tab,
                &df.ui_reg,
                &df.mono_kpi_lg,
                &df.mono_med,
                &df.mono_small,
            ];
            for fmt in fmts {
                // SAFETY: `wide` is a valid UTF-16 slice, `fmt` is a valid `IDWriteTextFormat`,
                // and `DWRITE_TEXT_METRICS` is a POD struct zero-initialized before `GetMetrics`.
                unsafe {
                    if let Ok(layout) = dwrite.CreateTextLayout(wide, fmt, 1200.0, 120.0) {
                        let mut m: DWRITE_TEXT_METRICS = zeroed();
                        let _ = layout.GetMetrics(&mut m);
                    }
                }
            }
        });
    }

    pub fn prewarm(&self, factories: &D2DFactories) -> Result<()> {
        if self.dash.borrow().is_none() {
            let coll = D2DFactories::get_font_collection_from(&factories.dwrite);
            let built = DashFonts::new_from_dwrite(
                &factories.dwrite,
                coll.as_ref(),
                self.ui_family,
                self.mono_family,
                Self::locale_for(self.is_en),
            )?;
            *self.dash.borrow_mut() = Some(built);
        }
        Ok(())
    }

    pub fn with_dash<R>(
        &self,
        factories: &D2DFactories,
        f_draw: impl FnOnce(&DashFonts) -> R,
    ) -> Result<R> {
        self.prewarm(factories)?;
        let borrow = self.dash.borrow();
        Ok(f_draw(borrow.as_ref().expect("DashFonts initialized")))
    }
}

// ============================================================================
// Software HWND Direct2D Surface (`--panel` only)
// ============================================================================

pub struct WindowSurface {
    rt: Option<ID2D1HwndRenderTarget>,
    solid_brush: Option<ID2D1SolidColorBrush>,
    grad_cache: RefCell<GradCache>,
    width_px: i32,
    height_px: i32,
    dpi: f32,
}

impl WindowSurface {
    pub fn new(
        factories: &D2DFactories,
        hwnd: HWND,
        width_px: i32,
        height_px: i32,
        dpi: f32,
    ) -> Result<Self> {
        Self::new_from_d2d(&factories.d2d, hwnd, width_px, height_px, dpi)
    }

    /// Creates a software `ID2D1HwndRenderTarget` directly from an `ID2D1Factory`, enabling
    /// overlapped initialization while DirectWrite / fonts / snapshot load on a background thread.
    pub fn new_from_d2d(
        d2d: &ID2D1Factory,
        hwnd: HWND,
        width_px: i32,
        height_px: i32,
        dpi: f32,
    ) -> Result<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: w as u32,
                    height: h as u32,
                },
                // DWM on Windows 10/11 already composites VSync without tearing; avoid stalling
                // `EndDraw` on vblank during cold open, hover, and scroll.
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let rt = d2d.CreateHwndRenderTarget(&props, &hprops)?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            // Opaque `D2D1_ALPHA_MODE_IGNORE` HWND target supports ClearType subpixel rendering,
            // dramatically sharpening CJK & Latin strokes at 100%–125% LCD scaling.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
            // Bound Direct2D's internal intermediate texture cache to 8 MiB (instead of the
            // 128 MiB default) via D2D 1.1 `ID2D1DeviceContext::GetDevice` with zero extra DLLs.
            if let Ok(dc) = Interface::cast::<ID2D1DeviceContext>(&rt) {
                if let Ok(dev) = dc.GetDevice() {
                    dev.SetMaximumTextureMemory(8 * 1024 * 1024);
                }
            }
            let solid_brush = rt
                .CreateSolidColorBrush(&ColorF::rgb(0, 0, 0).to_d2d(), None)
                .ok();
            Ok(Self {
                rt: Some(rt),
                solid_brush,
                grad_cache: RefCell::new(GradCache::default()),
                width_px: w,
                height_px: h,
                dpi,
            })
        }
    }

    pub fn resize(&mut self, width_px: i32, height_px: i32, dpi: f32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if self.width_px == w && self.height_px == h && (self.dpi - dpi).abs() < 0.5 {
            return Ok(());
        }
        unsafe {
            if let Some(rt) = &self.rt {
                if (self.dpi - dpi).abs() >= 0.5 {
                    rt.SetDpi(dpi, dpi);
                    self.dpi = dpi;
                }
                if self.width_px != w || self.height_px != h {
                    rt.Resize(&D2D_SIZE_U {
                        width: w as u32,
                        height: h as u32,
                    })?;
                    self.width_px = w;
                    self.height_px = h;
                }
            }
        }
        Ok(())
    }

    pub fn matches(&self, width_px: i32, height_px: i32, dpi: f32) -> bool {
        self.width_px == width_px && self.height_px == height_px && (self.dpi - dpi).abs() < 0.5
    }

    pub fn size_dip(&self) -> (f32, f32) {
        let s = (self.dpi / 96.0).max(0.5);
        (self.width_px as f32 / s, self.height_px as f32 / s)
    }

    pub fn render<F>(&self, draw_fn: F) -> Result<()>
    where
        F: FnOnce(&ID2D1RenderTarget),
    {
        unsafe {
            let Some(rt) = &self.rt else {
                return Ok(());
            };
            rt.BeginDraw();
            let base: ID2D1RenderTarget = Interface::cast(rt)?;
            {
                let _guard = enter_brush_scope(&base, &self.solid_brush, &self.grad_cache);
                draw_fn(&base);
            }
            rt.EndDraw(None, None)
        }
    }
}

impl Drop for WindowSurface {
    fn drop(&mut self) {
        self.grad_cache.get_mut().clear();
        self.solid_brush.take();
        self.rt.take();
    }
}

// ============================================================================
// WIC Offscreen PNG Renderer (`--capture` & 3× Shareable Focus Card PNG)
// ============================================================================

struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    fn init() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_ok() {
                Ok(Self { should_uninit: true })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self { should_uninit: false })
            } else {
                Err(Error::from_hresult(hr))
            }
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn write_wic_bitmap_to_png(
    wic: &IWICImagingFactory,
    bitmap: &IWICBitmap,
    out_path: &Path,
) -> Result<()> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let wide: Vec<u16> = out_path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let stream = wic.CreateStream()?;
    stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
    let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, ptr::null())?;
    encoder.Initialize(&stream, windows::Win32::Graphics::Imaging::WICBitmapEncoderNoCache)?;
    // Call standard WIC COM vtable slots CreateNewFrame(this, &frame, NULL) [slot 10]
    // and IWICBitmapFrameEncode::Initialize(this, NULL) [slot 3] without pulling in
    // Win32_System_Com_StructuredStorage (`IPropertyBag2`).
    type CreateNewFrameFn = unsafe extern "system" fn(
        *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ) -> HRESULT;
    type FrameInitFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;

    let enc_raw = encoder.as_raw();
    let enc_vtbl = *(enc_raw as *const *const usize);
    let create_frame_fn: CreateNewFrameFn = transmute(*enc_vtbl.add(10));
    let mut frame_raw: *mut c_void = ptr::null_mut();
    create_frame_fn(enc_raw, &mut frame_raw, ptr::null_mut()).ok()?;
    if frame_raw.is_null() {
        return Err(Error::from_hresult(HRESULT(0x8000_4005u32 as i32)));
    }
    let frame = IWICBitmapFrameEncode::from_raw(frame_raw);

    let frame_vtbl = *(frame.as_raw() as *const *const usize);
    let frame_init_fn: FrameInitFn = transmute(*frame_vtbl.add(3));
    frame_init_fn(frame.as_raw(), ptr::null_mut()).ok()?;

    let mut w = 0u32;
    let mut h = 0u32;
    bitmap.GetSize(&mut w, &mut h)?;
    frame.SetSize(w, h)?;
    let mut fmt = GUID_WICPixelFormat32bppPBGRA;
    frame.SetPixelFormat(&mut fmt)?;
    frame.WriteSource(bitmap, ptr::null())?;
    frame.Commit()?;
    encoder.Commit()?;
    Ok(())
}

/// Renders Direct2D draw commands offscreen at exact `(width_px, height_px, dpi)` via WIC
/// and writes a crisp 32-bit PNG directly to `out_path` with ZERO visible GUI windows.
pub fn render_offscreen_png<F>(
    factories: &D2DFactories,
    width_px: u32,
    height_px: u32,
    dpi: f32,
    out_path: &Path,
    draw_fn: F,
) -> Result<()>
where
    F: FnOnce(&ID2D1RenderTarget),
{
    let _com = ComInitGuard::init()?;
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmap(
            width_px.max(1),
            height_px.max(1),
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapCacheOnDemand,
        )?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            ..Default::default()
        };
        let rt = factories.d2d.CreateWicBitmapRenderTarget(&bitmap, &props)?;
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let solid = rt
            .CreateSolidColorBrush(&ColorF::rgb(0, 0, 0).to_d2d(), None)
            .ok();
        let grad_cache = RefCell::new(GradCache::default());

        rt.BeginDraw();
        {
            let _guard = enter_brush_scope(&rt, &solid, &grad_cache);
            draw_fn(&rt);
        }
        let end_res = rt.EndDraw(None, None);
        grad_cache.borrow_mut().clear();
        drop(solid);
        drop(rt);
        end_res?;

        write_wic_bitmap_to_png(&wic, &bitmap, out_path)
    }
}

/// Encodes a premultiplied BGRA pixel buffer directly to PNG via WIC (`windowscodecs.dll`).
pub fn encode_bgra_png_wic(
    out_path: &Path,
    width_px: u32,
    height_px: u32,
    bgra: &[u8],
) -> Result<()> {
    let w = width_px.max(1);
    let h = height_px.max(1);
    let e_invalidarg = || Error::from_hresult(HRESULT(0x8007_0057u32 as i32)); // E_INVALIDARG
    let stride = w.checked_mul(4).ok_or_else(e_invalidarg)?;
    let total_bytes = (stride as usize)
        .checked_mul(h as usize)
        .filter(|&n| n <= u32::MAX as usize)
        .ok_or_else(e_invalidarg)?;
    let pixels = bgra.get(..total_bytes).ok_or_else(e_invalidarg)?;
    let _com = ComInitGuard::init()?;
    // SAFETY: `ComInitGuard::init()` initialized COM on the current thread. Checked arithmetic
    // above guarantees `stride == w * 4` and `pixels.len() == stride * h <= u32::MAX`, so WIC's
    // `CreateBitmapFromMemory` receives a valid buffer length and never reads past `pixels`.
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let bitmap = wic.CreateBitmapFromMemory(
            w,
            h,
            &GUID_WICPixelFormat32bppPBGRA,
            stride,
            pixels,
        )?;
        write_wic_bitmap_to_png(&wic, &bitmap, out_path)
    }
}

// ============================================================================
// Drawing Primitives
// ============================================================================

#[inline]
pub fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

#[inline]
pub fn pt(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { x, y }
}

#[inline]
pub fn hit_rect(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

/// Pixel-snaps a 1.0 DIP hairline coordinate to `.5` so crisp borders never blur.
#[inline]
pub fn snap_half(v: f32) -> f32 {
    v.floor() + 0.5
}

pub fn linear_v_brush(
    rt: &ID2D1RenderTarget,
    y0: f32,
    y1: f32,
    c0: ColorF,
    c1: ColorF,
) -> Option<ID2D1LinearGradientBrush> {
    let c0d = c0.to_d2d();
    let c1d = c1.to_d2d();
    let rt_ptr = rt.as_raw() as usize;
    let key = GradKey::new(y0, y1, c0d, c1d);
    let cached = ACTIVE_BRUSHES.with(|tls| {
        let borrow = tls.borrow();
        borrow.as_ref().and_then(|active| {
            if active.rt_ptr == rt_ptr {
                active.grads.get(key)
            } else {
                None
            }
        })
    });
    if cached.is_some() {
        return cached;
    }
    let created = unsafe {
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: c0d },
            D2D1_GRADIENT_STOP { position: 1.0, color: c1d },
        ];
        let coll = rt
            .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .ok()?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: pt(0.0, y0),
            endPoint: pt(0.0, y1),
        };
        rt.CreateLinearGradientBrush(&props, None, &coll).ok()?
    };
    ACTIVE_BRUSHES.with(|tls| {
        if let Some(active) = tls.borrow_mut().as_mut() {
            if active.rt_ptr == rt_ptr {
                active.grads.insert(key, created.clone());
            }
        }
    });
    Some(created)
}

pub fn clear(rt: &ID2D1RenderTarget, color: ColorF) {
    unsafe {
        rt.Clear(Some(&color.to_d2d()));
    }
}

pub fn fill_rect(rt: &ID2D1RenderTarget, r: D2D_RECT_F, color: ColorF) {
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.FillRectangle(&r, b);
    });
}

pub fn fill_round_rect(rt: &ID2D1RenderTarget, r: D2D_RECT_F, radius: f32, color: ColorF) {
    let rr = D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    };
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.FillRoundedRectangle(&rr, b);
    });
}

pub fn stroke_round_rect(
    rt: &ID2D1RenderTarget,
    r: D2D_RECT_F,
    radius: f32,
    color: ColorF,
    width: f32,
) {
    let rr = D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    };
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.DrawRoundedRectangle(&rr, b, width, None);
    });
}

pub fn fill_circle(rt: &ID2D1RenderTarget, cx: f32, cy: f32, r: f32, color: ColorF) {
    let ell = D2D1_ELLIPSE {
        point: pt(cx, cy),
        radiusX: r,
        radiusY: r,
    };
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.FillEllipse(&ell, b);
    });
}

pub fn stroke_circle(rt: &ID2D1RenderTarget, cx: f32, cy: f32, r: f32, color: ColorF, width: f32) {
    let ell = D2D1_ELLIPSE {
        point: pt(cx, cy),
        radiusX: r,
        radiusY: r,
    };
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.DrawEllipse(&ell, b, width, None);
    });
}

pub fn draw_line(
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: ColorF,
    width: f32,
) {
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.DrawLine(pt(x0, y0), pt(x1, y1), b, width, None);
    });
}

pub fn draw_round_line(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: ColorF,
    width: f32,
) {
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.DrawLine(
            pt(x0, y0),
            pt(x1, y1),
            b,
            width,
            factories.stroke_round_cap.as_ref(),
        );
    });
}

pub fn draw_dashed_line(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: ColorF,
    width: f32,
) {
    with_solid_brush(rt, color.to_d2d(), |b| unsafe {
        rt.DrawLine(
            pt(x0, y0),
            pt(x1, y1),
            b,
            width,
            factories.stroke_dashed.as_ref(),
        );
    });
}

pub fn draw_text(
    rt: &ID2D1RenderTarget,
    text: &str,
    fmt: &IDWriteTextFormat,
    r: D2D_RECT_F,
    color: ColorF,
) {
    if text.is_empty() || r.right <= r.left || r.bottom <= r.top {
        return;
    }
    with_utf16(text, |wide| {
        with_solid_brush(rt, color.to_d2d(), |b| unsafe {
            rt.DrawText(
                wide,
                fmt,
                &r,
                b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        });
    });
}

pub fn push_clip(rt: &ID2D1RenderTarget, r: D2D_RECT_F) {
    // Use aliased axis-aligned scissor clip (zero intermediate coverage layer in WARP).
    unsafe {
        rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED);
    }
}

pub fn pop_clip(rt: &ID2D1RenderTarget) {
    unsafe {
        rt.PopAxisAlignedClip();
    }
}

/// Anti-aliased rounded-cap circular arc (`0 = 3 o'clock`, clockwise positive).
#[allow(clippy::too_many_arguments)]
pub fn draw_arc_rad(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    start_rad: f32,
    sweep_rad: f32,
    color: ColorF,
) {
    if sweep_rad <= 0.001 || radius <= 0.0 {
        return;
    }
    if sweep_rad >= 2.0 * PI - 0.005 {
        stroke_circle(rt, cx, cy, radius, color, stroke_w);
        return;
    }
    if let Some(geo) = factories.get_or_build_ring_arc(radius, start_rad, sweep_rad) {
        unsafe {
            let mut prev = Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: 0.0,
                M32: 0.0,
            };
            rt.GetTransform(&mut prev);
            let shifted = Matrix3x2 {
                M11: prev.M11,
                M12: prev.M12,
                M21: prev.M21,
                M22: prev.M22,
                M31: prev.M31 + cx * prev.M11 + cy * prev.M21,
                M32: prev.M32 + cx * prev.M12 + cy * prev.M22,
            };
            rt.SetTransform(&shifted);
            with_solid_brush(rt, color.to_d2d(), |b| {
                rt.DrawGeometry(&geo, b, stroke_w, factories.stroke_round_cap.as_ref());
            });
            rt.SetTransform(&prev);
        }
    }
}

/// Swiss radial dial gauge starting at 12 o'clock (`pct` in `0.0..=100.0`).
#[allow(clippy::too_many_arguments)]
pub fn draw_ring_gauge(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    pct: f32,
    track_col: ColorF,
    arc_col: ColorF,
) {
    stroke_circle(rt, cx, cy, radius, track_col, stroke_w);
    let clamped = pct.clamp(0.0, 100.0);
    if clamped <= 0.5 {
        return;
    }
    if clamped >= 99.5 {
        stroke_circle(rt, cx, cy, radius, arc_col, stroke_w);
        return;
    }
    draw_arc_rad(
        factories,
        rt,
        cx,
        cy,
        radius,
        stroke_w,
        -PI * 0.5,
        (clamped / 100.0) * 2.0 * PI,
        arc_col,
    );
}

/// Smooth anti-aliased polyline with optional soft vertical gradient area fill.
#[allow(clippy::too_many_arguments)]
pub fn draw_area_series(
    factories: &D2DFactories,
    rt: &ID2D1RenderTarget,
    points: &[(f32, f32)],
    y_base: f32,
    y_top: f32,
    line_col: ColorF,
    stroke_w: f32,
    fill_alpha: f32,
) {
    if points.len() < 2 {
        return;
    }
    unsafe {
        if fill_alpha > 0.0 {
            if let Ok(area_geo) = factories.d2d.CreatePathGeometry() {
                if let Ok(sink) = area_geo.Open() {
                    sink.BeginFigure(pt(points[0].0, y_base), D2D1_FIGURE_BEGIN_FILLED);
                    for &(x, y) in points {
                        sink.AddLine(pt(x, y));
                    }
                    sink.AddLine(pt(points[points.len() - 1].0, y_base));
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    if sink.Close().is_ok() {
                        let top_c = line_col.with_alpha(fill_alpha);
                        let bot_c = line_col.with_alpha(0.0);
                        if let Some(grad) = linear_v_brush(rt, y_top, y_base, top_c, bot_c) {
                            rt.FillGeometry(&area_geo, &grad, None);
                        }
                    }
                }
            }
        }
        if stroke_w > 0.0 {
            if let Ok(line_geo) = factories.d2d.CreatePathGeometry() {
                if let Ok(sink) = line_geo.Open() {
                    sink.BeginFigure(pt(points[0].0, points[0].1), D2D1_FIGURE_BEGIN_HOLLOW);
                    for &(x, y) in &points[1..] {
                        sink.AddLine(pt(x, y));
                    }
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    if sink.Close().is_ok() {
                        with_solid_brush(rt, line_col.to_d2d(), |b| {
                            rt.DrawGeometry(
                                &line_geo,
                                b,
                                stroke_w,
                                factories.stroke_round_cap_join.as_ref(),
                            );
                        });
                    }
                }
            }
        }
    }
}

// ============================================================================
// Panel-Only Native Windows App Icon Cache (Zero Daemon RAM / Zero Handle Leaks)
// ============================================================================

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct OwnedDc(HDC);
impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct SelectedObjGuard {
    dc: HDC,
    old: HGDIOBJ,
}
impl Drop for SelectedObjGuard {
    fn drop(&mut self) {
        if !self.dc.0.is_null() && !self.old.0.is_null() {
            unsafe {
                let _ = SelectObject(self.dc, self.old);
            }
        }
    }
}

unsafe fn create_top_down_dib32(dc: HDC, sz: i32) -> Option<(OwnedBitmap, *mut u32)> {
    let mut bi: BITMAPINFO = zeroed();
    bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = sz;
    bi.bmiHeader.biHeight = -sz;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut c_void = ptr::null_mut();
    let hbmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    let owned = OwnedBitmap(hbmp);
    if bits.is_null() {
        return None;
    }
    Some((owned, bits as *mut u32))
}

/// Extracts a `32×32` premultiplied BGRA bitmap from a real Windows `.exe` path using
/// `SHGetFileInfoW(SHGFI_ICON | SHGFI_LARGEICON)` and two-buffer (black + white) exact alpha
/// recovery — works identically for both 32-bit Fluent ARGB icons and legacy 1-bit masked icons,
/// with strict RAII cleanup of every `HICON`, `HDC`, and `HBITMAP`.
fn extract_exe_icon_bgra32(full_path: &str) -> Option<Vec<u8>> {
    let trimmed = full_path.trim();
    if trimmed.is_empty() || !Path::new(trimmed).is_file() {
        return None;
    }
    let wide: Vec<u16> = trimmed.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut sfi: SHFILEINFOW = zeroed();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || sfi.hIcon.0.is_null() {
            return None;
        }
        let icon = OwnedIcon(sfi.hIcon);

        let dc_raw = CreateCompatibleDC(HDC::default());
        if dc_raw.is_invalid() {
            return None;
        }
        let dc = OwnedDc(dc_raw);
        let sz = ICON_EXTRACT_PX;
        let pixel_count = (sz * sz) as usize;

        let (bmp_black, bits_black) = create_top_down_dib32(dc.0, sz)?;
        let (bmp_white, bits_white) = create_top_down_dib32(dc.0, sz)?;

        // Pass 1: Render onto opaque black -> gives `premul_rgb`
        std::slice::from_raw_parts_mut(bits_black, pixel_count).fill(0x0000_0000);
        {
            let _sel = SelectedObjGuard {
                dc: dc.0,
                old: SelectObject(dc.0, bmp_black.0),
            };
            if DrawIconEx(dc.0, 0, 0, icon.0, sz, sz, 0, None, DI_NORMAL).is_err() {
                return None;
            }
            let _ = GdiFlush();
        }

        // Pass 2: Render onto opaque white -> gives `premul_rgb + 255*(1 - alpha)`
        std::slice::from_raw_parts_mut(bits_white, pixel_count).fill(0x00FF_FFFF);
        {
            let _sel = SelectedObjGuard {
                dc: dc.0,
                old: SelectObject(dc.0, bmp_white.0),
            };
            if DrawIconEx(dc.0, 0, 0, icon.0, sz, sz, 0, None, DI_NORMAL).is_err() {
                return None;
            }
            let _ = GdiFlush();
        }

        let black_slice = std::slice::from_raw_parts(bits_black, pixel_count);
        let white_slice = std::slice::from_raw_parts(bits_white, pixel_count);

        let mut out = vec![0u8; pixel_count * 4];
        let mut visible = 0usize;
        for i in 0..pixel_count {
            let bpx = black_slice[i];
            let wpx = white_slice[i];
            let bb = (bpx & 0xFF) as u8;
            let bg = ((bpx >> 8) & 0xFF) as u8;
            let br = ((bpx >> 16) & 0xFF) as u8;
            let wb = (wpx & 0xFF) as u8;
            let wg = ((wpx >> 8) & 0xFF) as u8;
            let wr = ((wpx >> 16) & 0xFF) as u8;

            let ab = 255u16.saturating_sub(wb.saturating_sub(bb) as u16);
            let ag = 255u16.saturating_sub(wg.saturating_sub(bg) as u16);
            let ar = 255u16.saturating_sub(wr.saturating_sub(br) as u16);
            let a = ((ab + ag + ar + 1) / 3).min(255) as u8;
            if a > 8 {
                visible += 1;
            }
            let o = i * 4;
            out[o] = bb.min(a);
            out[o + 1] = bg.min(a);
            out[o + 2] = br.min(a);
            out[o + 3] = a;
        }

        if visible == 0 {
            None
        } else {
            Some(out)
        }
    }
}

/// Panel-only bounded native Windows app icon cache (`--panel` / `--capture` only; 0 B in daemon).
/// Automatically invalidates Direct2D `ID2D1Bitmap`s if the `ID2D1RenderTarget` is recreated while
/// retaining extracted 32×32 CPU BGRA buffers for instantaneous re-upload.
pub struct AppIconCache {
    pixels: HashMap<String, Option<Vec<u8>>>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    rt_ptr: usize,
}

impl Default for AppIconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AppIconCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppIconCache")
            .field("cached_entries", &self.pixels.len())
            .field("cached_bitmaps", &self.bitmaps.len())
            .finish()
    }
}

impl AppIconCache {
    pub fn new() -> Self {
        Self {
            pixels: HashMap::new(),
            bitmaps: HashMap::new(),
            rt_ptr: 0,
        }
    }

    pub fn clear(&mut self) {
        self.pixels.clear();
        self.bitmaps.clear();
        self.rt_ptr = 0;
    }

    pub fn clear_bitmaps(&mut self) {
        self.bitmaps.clear();
        self.rt_ptr = 0;
    }

    pub fn len(&self) -> usize {
        self.pixels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }

    fn normalize_key(app_exe: &str, full_path: Option<&str>) -> String {
        let path = full_path.unwrap_or("").trim().to_ascii_lowercase();
        if !path.is_empty() {
            path
        } else {
            app_exe.trim().to_ascii_lowercase()
        }
    }

    /// Returns a render-target-bound `ID2D1Bitmap` for `(app_exe, full_path)`, if extractable.
    pub fn get_or_create_bitmap(
        &mut self,
        rt: &ID2D1RenderTarget,
        app_exe: &str,
        full_path: Option<&str>,
    ) -> Option<ID2D1Bitmap> {
        let path = full_path.map(str::trim).filter(|s| !s.is_empty())?;
        let key = Self::normalize_key(app_exe, Some(path));
        if key.is_empty() {
            return None;
        }
        let ptr = rt.as_raw() as usize;
        if self.rt_ptr != ptr {
            self.bitmaps.clear();
            self.rt_ptr = ptr;
        }
        if let Some(bmp) = self.bitmaps.get(&key) {
            return Some(bmp.clone());
        }
        if !self.pixels.contains_key(&key) {
            if self.pixels.len() >= APP_ICON_CACHE_MAX {
                self.pixels.clear();
                self.bitmaps.clear();
            }
            let extracted = extract_exe_icon_bgra32(path);
            self.pixels.insert(key.clone(), extracted);
        }
        let bgra = self.pixels.get(&key)?.as_deref()?;
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let created = unsafe {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: ICON_EXTRACT_PX as u32,
                    height: ICON_EXTRACT_PX as u32,
                },
                Some(bgra.as_ptr().cast()),
                (ICON_EXTRACT_PX * 4) as u32,
                &props,
            )
            .ok()?
        };
        self.bitmaps.insert(key, created.clone());
        Some(created)
    }
}

fn monogram_glyph_stack<'a>(
    display_name: &str,
    app_exe: &str,
    buf: &'a mut [u8; 16],
) -> &'a str {
    let preferred = display_name
        .split_once(" · ")
        .map(|(_, right)| right.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| display_name.trim());
    let source = if !preferred.is_empty() {
        preferred
    } else {
        app_exe
            .trim()
            .strip_suffix(".exe")
            .or_else(|| app_exe.trim().strip_suffix(".EXE"))
            .unwrap_or_else(|| app_exe.trim())
    };
    let mut len = 0usize;
    for ch in source.chars() {
        if ch.is_alphanumeric() {
            for up in ch.to_uppercase() {
                let mut tmp = [0u8; 4];
                let enc = up.encode_utf8(&mut tmp).as_bytes();
                if len + enc.len() <= buf.len() {
                    buf[len..len + enc.len()].copy_from_slice(enc);
                    len += enc.len();
                }
            }
            if len > 0 {
                break;
            }
        }
    }
    if len > 0 {
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            return s;
        }
    }
    "·"
}

/// Picks a clean 1-character Swiss monogram glyph for web domains, UWP, or `--demo` fallback.
/// Browser-domain labels like `"Edge · Bilibili"` or `"Brave · GitHub"` use the site initial (`B`/`G`).
#[cfg(test)]
pub fn monogram_glyph_for(display_name: &str, app_exe: &str) -> String {
    let mut buf = [0u8; 16];
    monogram_glyph_stack(display_name, app_exe, &mut buf).to_string()
}

/// Renders a crisp native `16×16` Windows app icon from `cache` when `full_path` resolves to an
/// existing `.exe` (including browser rows with parsed domains), or falls back cleanly to a Swiss
/// geometric rounded-square monogram (for privacy mode, unresolved UWP apps, offline logs, or
/// deterministic `--demo` shots). Returns `true` if a native icon was drawn.
#[allow(clippy::too_many_arguments)]
pub fn draw_app_icon_or_monogram(
    rt: &ID2D1RenderTarget,
    fonts: &DashFonts,
    theme: &Theme,
    cache: &mut AppIconCache,
    r: D2D_RECT_F,
    app_exe: &str,
    full_path: Option<&str>,
    display_name: &str,
    accent_color: ColorF,
) -> bool {
    if let Some(bmp) = cache.get_or_create_bitmap(rt, app_exe, full_path) {
        unsafe {
            rt.DrawBitmap(
                &bmp,
                Some(&r),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        return true;
    }

    let side = (r.right - r.left).min(r.bottom - r.top).max(10.0);
    let rad = (side * 0.25).clamp(3.0, 5.0);
    let bg = accent_color.with_alpha(if theme.is_dark { 0.20 } else { 0.13 });
    let rim = accent_color.with_alpha(if theme.is_dark { 0.42 } else { 0.30 });
    fill_round_rect(rt, r, rad, bg);
    stroke_round_rect(rt, r, rad, rim, 0.75);

    let mut glyph_buf = [0u8; 16];
    let glyph = monogram_glyph_stack(display_name, app_exe, &mut glyph_buf);
    draw_text(rt, glyph, &fonts.ui_micro_center, r, accent_color);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{theme_for, THEME_OBSIDIAN};
    use daydial_core::model::ThemeMode;

    #[test]
    fn dynamic_d2d_and_wic_offscreen_png_render_cleanly() {
        let factories = D2DFactories::new().expect("dynamic D2D1/DWrite factory init");
        let fonts = Fonts::new(&factories).expect("DirectWrite font discovery");
        fonts.prewarm(&factories).expect("DashFonts prewarm");

        let out = std::env::temp_dir().join(format!(
            "daydial_ui_d2d_test_{}.png",
            std::process::id()
        ));
        render_offscreen_png(&factories, 320, 180, 96.0, &out, |rt| {
            let t = theme_for(ThemeMode::Obsidian);
            clear(rt, t.bg);
            fill_round_rect(rt, rect_f(12.0, 12.0, 296.0, 156.0), 10.0, t.surface);
            draw_ring_gauge(&factories, rt, 64.0, 90.0, 22.0, 3.5, 84.0, t.grid, t.accent);
            let _ = fonts.with_dash(&factories, |df| {
                draw_text(rt, "DAYDIAL 84", &df.mono_kpi_lg, rect_f(104.0, 68.0, 180.0, 44.0), t.text);
            });
        })
        .expect("offscreen WIC+D2D PNG render");

        let bytes = std::fs::read(&out).expect("read rendered PNG");
        let _ = std::fs::remove_file(&out);
        assert!(bytes.len() > 256, "PNG too small: {}", bytes.len());
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "invalid PNG signature");

        // Also verify raw BGRA -> WIC PNG encoder path (used for Shot 09 Capsule sheet)
        let out_bgra = std::env::temp_dir().join(format!(
            "daydial_ui_bgra_test_{}.png",
            std::process::id()
        ));
        let (cw, ch, bgra) = crate::capsule::CapsuleRenderer::render_contact_sheet_bgra(96.0);
        encode_bgra_png_wic(&out_bgra, cw as u32, ch as u32, &bgra)
            .expect("WIC BGRA PNG encode");
        let bytes2 = std::fs::read(&out_bgra).expect("read BGRA PNG");
        let _ = std::fs::remove_file(&out_bgra);
        assert!(bytes2.len() > 1024);
        assert_eq!(&bytes2[..8], b"\x89PNG\r\n\x1a\n");

        // Verify overlapped parallel cold-start factory/DirectWrite handoff across threads
        let bg = std::thread::spawn(init_dwrite_and_fonts_bg);
        let d2d_only = create_d2d_factory().expect("dynamic D2D1 factory");
        let dw_init = bg
            .join()
            .expect("bg thread join")
            .expect("bg DWrite + DashFonts init");
        let (ov_factories, ov_fonts) =
            D2DFactories::from_d2d_and_dwrite_init(d2d_only, dw_init);
        let measured = ov_fonts
            .with_dash(&ov_factories, |df| {
                ov_factories.measure_text_width("DAYDIAL 今日 4h 20m", &df.ui_small)
            })
            .expect("overlapped DashFonts ready");
        assert!(measured > 40.0, "unexpected measured width: {measured}");

        // Verify recreate-target detection & cached text width
        assert!(is_recreate_target_err(&Error::from_hresult(HRESULT(
            0x8899_000Cu32 as i32
        ))));
        let _ = THEME_OBSIDIAN;
    }

    #[test]
    fn app_icon_cache_extracts_real_system_icon_and_renders_monogram_fallback() {
        assert_eq!(monogram_glyph_for("Edge · Bilibili", "msedge.exe"), "B");
        assert_eq!(monogram_glyph_for("Brave · GitHub", "brave.exe"), "G");
        assert_eq!(monogram_glyph_for("VS Code", "Code.exe"), "V");
        assert_eq!(monogram_glyph_for("微信", "WeChat.exe"), "微");
        assert_eq!(monogram_glyph_for("", "notepad.exe"), "N");

        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        let candidates = [
            format!("{windir}\\explorer.exe"),
            format!("{windir}\\System32\\notepad.exe"),
        ];
        let real_exe = candidates
            .iter()
            .find(|p| Path::new(p).is_file())
            .expect("Windows system exe should exist")
            .clone();

        // Repeatedly extract raw icon to confirm RAII cleanup & valid premultiplied BGRA invariant
        for _ in 0..12 {
            let bgra = extract_exe_icon_bgra32(&real_exe).expect("system exe icon extraction");
            assert_eq!(bgra.len(), (ICON_EXTRACT_PX * ICON_EXTRACT_PX * 4) as usize);
            let mut visible = 0usize;
            for px in bgra.chunks_exact(4) {
                let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
                assert!(r <= a && g <= a && b <= a, "premultiplied invariant violated");
                if a > 16 {
                    visible += 1;
                }
            }
            assert!(visible > 20, "extracted icon appears blank");
        }

        // Render both native icon & monogram fallback into an offscreen D2D render target
        let factories = D2DFactories::new().expect("dynamic D2D1/DWrite factory init");
        let fonts = Fonts::new(&factories).expect("DirectWrite font discovery");
        let mut cache = AppIconCache::new();
        let mut drew_native = false;
        let mut drew_stale_then_updated = false;
        let mut drew_fallback = true;

        let out = std::env::temp_dir().join(format!(
            "daydial_ui_icon_cache_test_{}.png",
            std::process::id()
        ));
        render_offscreen_png(&factories, 160, 64, 96.0, &out, |rt| {
            let t = theme_for(ThemeMode::Paper);
            clear(rt, t.surface);
            let _ = fonts.with_dash(&factories, |df| {
                drew_native = draw_app_icon_or_monogram(
                    rt,
                    df,
                    t,
                    &mut cache,
                    rect_f(16.0, 24.0, 16.0, 16.0),
                    "explorer.exe",
                    Some(&real_exe),
                    "Explorer",
                    t.cat_engineering,
                );
                // Stale auto-updated path fails first, then updated path for same exe must recover
                let stale_drew = draw_app_icon_or_monogram(
                    rt,
                    df,
                    t,
                    &mut cache,
                    rect_f(32.0, 24.0, 16.0, 16.0),
                    "gemini.exe",
                    Some(r"C:\NonExistent\app-1.26.0\Gemini.exe"),
                    "Gemini",
                    t.cat_research_web,
                );
                assert!(!stale_drew, "missing exe path must fall back to monogram");
                drew_stale_then_updated = draw_app_icon_or_monogram(
                    rt,
                    df,
                    t,
                    &mut cache,
                    rect_f(32.0, 24.0, 16.0, 16.0),
                    "gemini.exe",
                    Some(&real_exe),
                    "Gemini",
                    t.cat_research_web,
                );
                drew_fallback = draw_app_icon_or_monogram(
                    rt,
                    df,
                    t,
                    &mut cache,
                    rect_f(48.0, 24.0, 16.0, 16.0),
                    "msedge.exe",
                    None,
                    "Edge · Bilibili",
                    t.cat_media_meeting,
                );
            });
        })
        .expect("offscreen icon+monogram render");
        let _ = std::fs::remove_file(&out);

        assert!(drew_native, "expected real native Windows icon for system exe");
        assert!(
            drew_stale_then_updated,
            "updated exe path must bypass stale failed cache entry for the same app_exe"
        );
        assert!(!drew_fallback, "expected monogram fallback when full_path is None");
        assert_eq!(
            cache.len(),
            2,
            "distinct normalized full_paths (stale + real) should each occupy one pixel cache entry"
        );
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn cached_dynamic_factory_loaders_succeed_repeatedly_without_error() {
        let f1 = create_d2d_factory().expect("first D2D1 factory");
        let f2 = create_d2d_factory().expect("cached D2D1 factory");
        drop((f1, f2));

        let d1 = D2DFactories::new().expect("first D2DFactories");
        let d2 = D2DFactories::new().expect("cached D2DFactories");
        drop((d1, d2));
    }

    #[test]
    fn encode_bgra_png_wic_rejects_overflowing_dimensions_before_ffi() {
        let dummy = std::env::temp_dir().join("daydial_unused_overflow_test.png");
        let tiny = [0u8; 64];
        // `0x4000_0001 * 4` wraps to 4 in unchecked u32 arithmetic
        let err1 = encode_bgra_png_wic(&dummy, 0x4000_0001, 1, &tiny).unwrap_err();
        assert_eq!(err1.code(), HRESULT(0x8007_0057u32 as i32));
        // `stride * h` wraps u32 (`65536 * 4 * 16384 == 2^32`)
        let err2 = encode_bgra_png_wic(&dummy, 65_536, 16_384, &tiny).unwrap_err();
        assert_eq!(err2.code(), HRESULT(0x8007_0057u32 as i32));
        assert!(!dummy.exists());
    }
}
