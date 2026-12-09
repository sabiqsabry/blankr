//! Light or dark, and the glass that fills both programs' windows.
//!
//! Windows 11 draws the frosted material behind a window whose frame is extended over all
//! of it. This program lays one black or white tint over that material, equally dense
//! everywhere:
//!
//! - Surfaces and buttons this program paints fill themselves with [`window_fill`] and
//!   draw text and symbols solid on top.
//! - Windows' own text fields, lists and sliders can't paint see-through, so each gets a
//!   layer of its own that Windows blends as densely as the tint (see [`set_layer`]).
//!   The window behind such a control is left completely clear, so it isn't tinted twice.
//!
//! Older versions of Windows, "Transparency effects" switched off and high contrast keep
//! every window solid, as does a transparency of 0.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;

use blankr_core::theme::{self, Look, Rgba, blend};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_CAPTION_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BLACK_BRUSH, DCX_CACHE, FillRect, GetDCEx, GetStockObject, HBRUSH, InvalidateRect, MapWindowPoints,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, ReleaseDC,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWL_EXSTYLE, GWL_STYLE, GetParent, GetWindowLongPtrW, GetWindowRect, IsWindow, LWA_ALPHA,
    SPI_GETHIGHCONTRAST, SPI_SETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SystemParametersInfoW, WM_NCACTIVATE, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
    WM_WINDOWPOSCHANGED, WS_EX_LAYERED, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

use super::window::{colorref, dark, set_dark_mode, subclass, themed};

/// "Use the usual caption color", which lets the material show behind a title bar.
const DEFAULT_COLOR: COLORREF = COLORREF(0xFFFF_FFFF);

/// How a control's own layer is blended while glass is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// As densely as the tint, so the control looks like the window around it.
    Tinted,
    /// Solid, for something floating over other controls.
    Solid,
}

#[derive(Debug, Clone, Copy)]
struct Layered {
    layer: Layer,
    /// The opacity in effect; `None` while the control has no layer.
    applied: Option<u8>,
}

thread_local! {
    static CHOSEN: Cell<u8> = const { Cell::new(0) };
    /// False once Windows has turned the material, or a control's layer, down.
    static SUPPORTED: Cell<bool> = const { Cell::new(true) };
    /// Whether the user's settings switch glass off; forgotten when they change.
    static TURNED_OFF: Cell<Option<bool>> = const { Cell::new(None) };
    static LAYERS: RefCell<HashMap<isize, Layered>> = RefCell::new(HashMap::new());
    /// The transparency and theme each window was last drawn with.
    static DRAWN: RefCell<HashMap<isize, (u8, bool)>> = RefCell::new(HashMap::new());
}

fn key(hwnd: HWND) -> isize {
    hwnd.0 as isize
}

fn handle(key: isize) -> HWND {
    HWND(key as *mut c_void)
}

/// A yes-or-no choice from Settings → Personalization → Colors.
fn personal_setting(name: PCWSTR) -> Option<bool> {
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: reading one number into a buffer of its size.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut value).cast::<c_void>()),
            Some(&mut size),
        )
    };
    read.is_ok().then_some(value != 0)
}

/// Whether apps are asked to be dark.
pub fn system_dark() -> bool {
    personal_setting(w!("AppsUseLightTheme")) == Some(false)
}

/// Whether the taskbar (and so the tray) is light. It has a setting of its own,
/// `SystemUsesLightTheme`, which older versions of Windows don't write: those are dark.
pub fn taskbar_light() -> bool {
    personal_setting(w!("SystemUsesLightTheme")) == Some(true)
}

/// Whether a message says the light or dark choice, transparency or high contrast
/// changed.
pub fn is_appearance_change(message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    let changed = changes_appearance(message, wparam, lparam);
    if changed {
        TURNED_OFF.set(None);
    }
    changed
}

fn changes_appearance(message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    if message == WM_SYSCOLORCHANGE {
        return true;
    }
    if message != WM_SETTINGCHANGE {
        return false;
    }
    if wparam.0 == SPI_SETHIGHCONTRAST.0 as usize {
        return true;
    }
    if lparam.0 == 0 {
        return false;
    }
    // SAFETY: for this message a non-zero argument points to a terminated string.
    let area = unsafe { PCWSTR(lparam.0 as *const u16).to_string() };
    area.is_ok_and(|area| area == "ImmersiveColorSet")
}

fn high_contrast() -> bool {
    let mut contrast = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    // SAFETY: filling a structure of the stated size.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some(std::ptr::from_mut(&mut contrast).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && contrast.dwFlags.contains(HCF_HIGHCONTRASTON)
}

/// Takes up a chosen theme and transparency; windows then show it with [`apply_glass`].
/// True when the theme changed between light and dark.
pub fn use_look(look: Look) -> bool {
    TURNED_OFF.set(None);
    CHOSEN.set(look.transparency.min(theme::glass::MAXIMUM));
    let wanted = look.appearance.is_dark(system_dark());
    let changed = wanted != dark();
    set_dark_mode(wanted);
    changed
}

/// A color for text and symbols that may sit on glass: the same shade it has on the
/// solid background, drawn opaque so it stays legible whatever is behind.
pub fn ink(color: Rgba) -> Rgba {
    blend(color, themed(theme::BASE))
}

/// Why glass can or can't be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassSupport {
    Yes,
    /// This version of Windows has no such material.
    No,
    /// Transparency effects are off, or high contrast is on.
    TurnedOff,
}

pub fn glass_support() -> GlassSupport {
    if !SUPPORTED.get() {
        return GlassSupport::No;
    }
    // Asked for every time something is painted, so the answer is kept.
    let off = TURNED_OFF.get().unwrap_or_else(|| {
        let off = personal_setting(w!("EnableTransparency")) == Some(false) || high_contrast();
        TURNED_OFF.set(Some(off));
        off
    });
    if off { GlassSupport::TurnedOff } else { GlassSupport::Yes }
}

/// The transparency in effect.
fn level() -> u8 {
    if glass_support() == GlassSupport::Yes { CHOSEN.get() } else { 0 }
}

/// Whether windows are see-through just now.
pub fn is_glass() -> bool {
    level() > 0
}

/// The background of every window: solid black or white, or that tint over the material.
pub fn window_fill() -> Rgba {
    Rgba { a: theme::glass::tint(level()) as f32, ..themed(theme::BASE) }
}

fn set_attribute<T>(window: HWND, attribute: DWMWINDOWATTRIBUTE, value: &T) -> bool {
    // SAFETY: a window attribute of the stated size. Unknown ones are refused.
    unsafe { DwmSetWindowAttribute(window, attribute, std::ptr::from_ref(value).cast(), size_of::<T>() as u32).is_ok() }
}

/// Puts the material, or the solid base color, behind the whole of a top-level window,
/// and brings its controls into line. Cheap to call again; the window is only repainted
/// when the glass or the theme differ from what it last showed.
pub fn apply_glass(window: HWND) {
    TURNED_OFF.set(None);
    set_attribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(dark()));
    let backdrop = |on: bool| {
        let kind: DWM_SYSTEMBACKDROP_TYPE = if on { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE };
        set_attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, &kind)
    };
    if !backdrop(is_glass()) {
        SUPPORTED.set(false);
    }
    apply_layers();
    let on = is_glass();
    if !on {
        // A control's layer may just have been refused: then everything stays solid.
        backdrop(false);
        apply_layers();
    }
    // -1 on every side: the whole window is frame, so the material shows all over it.
    let side = if on { -1 } else { 0 };
    let margins = MARGINS { cxLeftWidth: side, cxRightWidth: side, cyTopHeight: side, cyBottomHeight: side };
    // SAFETY: margins for this program's window.
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(window, &margins);
    }
    let caption = if on { DEFAULT_COLOR } else { colorref(themed(theme::BASE)) };
    set_attribute(window, DWMWA_CAPTION_COLOR, &caption);
    let now = (level(), dark());
    if DRAWN.with(|d| d.borrow_mut().insert(key(window), now)) != Some(now) {
        // SAFETY: asking for a repaint of this window and everything in it.
        unsafe {
            let _ = RedrawWindow(Some(window), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME);
        }
    }
}

/// While glass is on, a window is drawn as the active one even when it isn't, so the
/// material doesn't turn flat. Call for each message of a top-level window.
pub fn keep_active(window: HWND, message: u32, lparam: LPARAM) -> Option<LRESULT> {
    if message != WM_NCACTIVATE || !is_glass() {
        return None;
    }
    // SAFETY: the usual handling of this message for this window.
    Some(unsafe { DefWindowProcW(window, message, WPARAM(1), lparam) })
}

/// Has a child control drawn in a layer of its own while glass is on. Controls that
/// can't paint see-through are given [`Layer::Tinted`] as they are created.
pub fn set_layer(control: HWND, layer: Layer) {
    let known = LAYERS.with(|l| {
        let mut layers = l.borrow_mut();
        match layers.get_mut(&key(control)) {
            Some(entry) => {
                entry.layer = layer;
                true
            }
            None => {
                layers.insert(key(control), Layered { layer, applied: None });
                false
            }
        }
    });
    if !known {
        subclass(
            control,
            Box::new(|control, message, _, _| {
                match message {
                    // Moved, resized, shown or hidden: what was cleared behind it, or what
                    // it newly covers, has to be painted again.
                    WM_WINDOWPOSCHANGED if is_glass() => repaint_behind(control),
                    WM_NCDESTROY => {
                        repaint_behind(control);
                        LAYERS.with(|l| l.borrow_mut().remove(&key(control)));
                    }
                    _ => {}
                }
                None
            }),
        );
    }
    apply_layer(control);
}

fn repaint_behind(control: HWND) {
    // SAFETY: asking for the parent of a window of this thread to be repainted.
    unsafe {
        if let Ok(parent) = GetParent(control) {
            let _ = InvalidateRect(Some(parent), None, false);
        }
    }
}

fn apply_layers() {
    let controls: Vec<isize> = LAYERS.with(|l| l.borrow().keys().copied().collect());
    for control in controls {
        apply_layer(handle(control));
    }
}

/// Gives a control the layer it should have now.
fn apply_layer(control: HWND) {
    // SAFETY: a query.
    if !unsafe { IsWindow(Some(control)).as_bool() } {
        LAYERS.with(|l| l.borrow_mut().remove(&key(control)));
        return;
    }
    let Some(entry) = LAYERS.with(|l| l.borrow().get(&key(control)).copied()) else { return };
    let wanted = is_glass().then(|| match entry.layer {
        Layer::Tinted => (window_fill().a * 255.0).round() as u8,
        Layer::Solid => 255,
    });
    if wanted == entry.applied {
        return;
    }
    let mut applied = wanted;
    // SAFETY: changing the layering of this program's own child window.
    unsafe {
        let style = GetWindowLongPtrW(control, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        match wanted {
            Some(alpha) => {
                if style & layered == 0 {
                    SetWindowLongPtrW(control, GWL_EXSTYLE, style | layered);
                }
                if SetLayeredWindowAttributes(control, COLORREF(0), alpha, LWA_ALPHA).is_err() {
                    // Without layers these controls couldn't be seen on glass.
                    SetWindowLongPtrW(control, GWL_EXSTYLE, style & !layered);
                    SUPPORTED.set(false);
                    applied = None;
                }
            }
            None => {
                SetWindowLongPtrW(control, GWL_EXSTYLE, style & !layered);
            }
        }
    }
    LAYERS.with(|l| {
        if let Some(entry) = l.borrow_mut().get_mut(&key(control)) {
            entry.applied = applied;
        }
    });
    if entry.applied.is_none() != applied.is_none() {
        // SAFETY: asking for repaints of this control and what is behind it.
        unsafe {
            let flags = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_FRAME;
            let _ = RedrawWindow(Some(control), None, None, flags);
        }
        repaint_behind(control);
    }
}

/// After a window has painted itself: leaves it completely clear behind its tinted
/// controls, so they are as see-through as everything around them and no more.
pub(super) fn clear_behind_layers(parent: HWND) {
    if !is_glass() {
        return;
    }
    let tinted: Vec<HWND> = LAYERS.with(|l| {
        l.borrow()
            .iter()
            .filter(|(_, entry)| entry.layer == Layer::Tinted && entry.applied.is_some())
            .map(|(&control, _)| handle(control))
            // SAFETY: queries about windows of this thread.
            .filter(|&control| unsafe {
                GetParent(control).is_ok_and(|p| p == parent)
                    && GetWindowLongPtrW(control, GWL_STYLE) & WS_VISIBLE.0 as isize != 0
            })
            .collect()
    });
    if tinted.is_empty() {
        return;
    }
    // SAFETY: a drawing context that isn't clipped to leave the controls out, used and
    // released here. Black drawn this way is fully see-through.
    unsafe {
        let dc = GetDCEx(Some(parent), None, DCX_CACHE);
        if dc.is_invalid() {
            return;
        }
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        for control in tinted {
            let mut area = RECT::default();
            if GetWindowRect(control, &mut area).is_err() {
                continue;
            }
            let mut corners = [POINT { x: area.left, y: area.top }, POINT { x: area.right, y: area.bottom }];
            MapWindowPoints(None, Some(parent), &mut corners);
            let area = RECT { left: corners[0].x, top: corners[0].y, right: corners[1].x, bottom: corners[1].y };
            FillRect(dc, &area, black);
        }
        ReleaseDC(Some(parent), dc);
    }
}
