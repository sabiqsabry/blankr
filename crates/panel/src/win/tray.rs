//! The icon in the system tray (the notification area).

use std::cell::OnceCell;

use blankr_ui::win::windows::Win32::Foundation::{HWND, POINT, RECT};
use blankr_ui::win::windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
};
use blankr_ui::win::windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use blankr_ui::win::windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetSystemMetrics, HICON, ICONINFO, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW,
    LoadImageW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, WM_APP,
};
use blankr_ui::win::windows::core::{PCWSTR, w};
use blankr_ui::win::{after, instance};

/// The message the tray icon sends its window.
pub const MESSAGE: u32 = WM_APP + 1;
/// Events of a version 4 icon: clicked, or chosen with the keyboard.
pub const SELECT: u32 = 0x0400;
pub const KEY_SELECT: u32 = 0x0401;
const ID: u32 = 1;

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    App,
    Recording,
    Paused,
}

/// Sent to every window when the taskbar is created again (after Explorer restarts).
pub fn taskbar_created() -> u32 {
    // SAFETY: registering returns the same number each time.
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

/// A round dot of one color, at the tray's size.
fn dot_icon((red, green, blue): (u32, u32, u32)) -> HICON {
    // SAFETY: the bitmap is as large as the loop writes; both bitmaps are copied into
    // the icon and deleted here.
    unsafe {
        let side = GetSystemMetrics(SM_CXSMICON).max(16);
        let format = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &format, DIB_RGB_COLORS, &mut pixels, None, 0) else {
            return load_icon();
        };
        let middle = f64::from(side) / 2.0;
        for y in 0..side {
            for x in 0..side {
                let distance = (f64::from(x) + 0.5 - middle).hypot(f64::from(y) + 0.5 - middle);
                // Soft at the rim.
                let cover = (middle * 0.82 - distance + 0.5).clamp(0.0, 1.0);
                let alpha = (cover * 255.0).round() as u32;
                let pixel = (alpha << 24) | (red << 16) | (green << 8) | blue;
                pixels.cast::<u32>().add((y * side + x) as usize).write(pixel);
            }
        }
        let mask = CreateBitmap(side, side, 1, 1, None);
        let parts = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&parts);
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(color.into());
        icon.unwrap_or_else(|_| load_icon())
    }
}

fn icon(mark: Mark) -> HICON {
    thread_local! {
        static RECORDING: OnceCell<isize> = const { OnceCell::new() };
        static PAUSED: OnceCell<isize> = const { OnceCell::new() };
    }
    let (kept, color) = match mark {
        Mark::App => return app_icon(taskbar_light()),
        Mark::Recording => (&RECORDING, (0xE5, 0x48, 0x4D)),
        Mark::Paused => (&PAUSED, (0xE8, 0x87, 0x1E)),
    };
    HICON(kept.with(|icon| *icon.get_or_init(|| dot_icon(color).0 as isize)) as *mut _)
}

/// The product's mark in one colour that stands out on the taskbar: white on a dark one,
/// dark on a light one. Both are made from the shapes in `blankr_core::mark`, so they
/// are the same for every size and need no pictures of their own.
fn app_icon(light_taskbar: bool) -> HICON {
    thread_local! {
        static ICONS: [OnceCell<isize>; 2] = const { [OnceCell::new(), OnceCell::new()] };
    }
    let made =
        ICONS.with(|icons| *icons[usize::from(light_taskbar)].get_or_init(|| mark_icon(light_taskbar).0 as isize));
    HICON(made as *mut _)
}

/// Which taskbar variant the icon is in. The tray is refreshed when this changes.
pub fn taskbar_light() -> bool {
    blankr_ui::win::taskbar_light()
}

fn mark_icon(light_taskbar: bool) -> HICON {
    // SAFETY: the bitmap is as large as the loop writes; both bitmaps are copied into
    // the icon and deleted here.
    unsafe {
        let side = GetSystemMetrics(SM_CXSMICON).max(16);
        let coverage = blankr_ui::product().mark.coverage(side as usize, 0.9);
        let (red, green, blue) = blankr_core::mark::tray_ink(light_taskbar);
        let format = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: side,
                biHeight: -side,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &format, DIB_RGB_COLORS, &mut pixels, None, 0) else {
            return load_icon();
        };
        for (at, &alpha) in coverage.iter().enumerate() {
            let pixel = (u32::from(alpha) << 24) | (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue);
            pixels.cast::<u32>().add(at).write(pixel);
        }
        let mask = CreateBitmap(side, side, 1, 1, None);
        let parts = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&parts);
        let _ = DeleteObject(mask.into());
        let _ = DeleteObject(color.into());
        icon.unwrap_or_else(|_| load_icon())
    }
}

/// The application's own full-colour icon: the fallback if drawing the mark fails.
fn load_icon() -> HICON {
    // SAFETY: loading an icon that lives as long as the program.
    unsafe {
        let own = LoadImageW(
            Some(instance()),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        );
        match own {
            Ok(handle) => HICON(handle.0),
            // Development builds have no icon of their own.
            Err(_) => LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
        }
    }
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: ID, ..Default::default() }
}

fn described(window: HWND, tip: &str, mark: Mark) -> NOTIFYICONDATAW {
    let mut data = data(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = MESSAGE;
    data.hIcon = icon(mark);
    let length = data.szTip.len() - 1;
    for (slot, unit) in data.szTip.iter_mut().zip(tip.encode_utf16().take(length)) {
        *slot = unit;
    }
    data
}

/// Adds the icon. The taskbar may not be ready just after signing in, so it tries again.
pub fn add(window: HWND, tip: String, mark: Mark, attempts: u32) {
    let icon = described(window, &tip, mark);
    // SAFETY: a filled-in structure.
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &icon).as_bool() {
            let mut version = data(window);
            version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &version);
        } else if attempts > 0 {
            after(2.0, move || add(window, tip, mark, attempts - 1));
        }
    }
}

pub fn update(window: HWND, tip: &str, mark: Mark) {
    // SAFETY: a filled-in structure.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &described(window, tip, mark));
    }
}

pub fn remove(window: HWND) {
    // SAFETY: removing this program's icon.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(window));
    }
}

/// Where the icon is on screen, if Windows will say.
pub fn position(window: HWND) -> Option<RECT> {
    let identifier = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: window,
        uID: ID,
        ..Default::default()
    };
    // SAFETY: a filled-in structure.
    unsafe { Shell_NotifyIconGetRect(&identifier) }.ok()
}

/// The screen point carried by a version 4 event.
pub fn event_point(wparam: usize) -> POINT {
    POINT { x: i32::from(wparam as i16), y: i32::from((wparam >> 16) as i16) }
}
