#![windows_subsystem = "windows"]
//! CapDeck: capdeck [device-name-substring]: capture card -> GPU -> screen, nothing in between.
mod audio;
mod display;
mod nn;
mod overlay;
mod render;
mod settings;
mod shot;
mod ui;
mod update;
mod video;

use std::sync::{Mutex, atomic::{AtomicBool, Ordering::Relaxed}};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFStartup},
        System::{Com::*, LibraryLoader::GetModuleHandleW, Power::*, Threading::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

/// Held down: show the untouched picture.
pub static COMPARE: AtomicBool = AtomicBool::new(false);
pub static FULLSCREEN: AtomicBool = AtomicBool::new(false);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// The logo at `size` pixels, from the exe's own icon (see build.rs).
fn icon(size: i32) -> Result<HANDLE> {
    unsafe { LoadImageW(HINSTANCE::from(GetModuleHandleW(None)?), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) }
}

/// The monitor whose refresh rate we changed.
static SWITCHED: Mutex<Option<[u16; 32]>> = Mutex::new(None);

/// Applies or undoes the refresh rate match, to fit the current state.
pub fn sync_refresh_rate(hwnd: HWND) {
    // Lock only briefly: changing the mode sends messages back to this window.
    let old = SWITCHED.lock().unwrap().take();
    if let Some(name) = old { display::restore(name); }
    if FULLSCREEN.load(Relaxed) && settings::get().match_hz {
        let fps = video::LIVE.lock().unwrap().mode.map_or(0, |m| m.rate());
        let new = display::match_rate(hwnd, fps);
        *SWITCHED.lock().unwrap() = new;
    }
}

static WINDOWED: Mutex<Option<WINDOWPLACEMENT>> = Mutex::new(None);

pub fn toggle_fullscreen(hwnd: HWND) {
    let on = !FULLSCREEN.fetch_xor(true, Relaxed);
    unsafe {
        if on {
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut wp);
            *WINDOWED.lock().unwrap() = Some(wp);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let r = mi.rcMonitor;
            ui::show_bar(hwnd, false);
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
            let _ = SetWindowPos(hwnd, HWND_TOP, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED);
        } else {
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
            ui::show_bar(hwnd, true);
            let saved = WINDOWED.lock().unwrap().take(); // unlocked before SetWindowPlacement re-enters wndproc
            if let Some(wp) = saved { let _ = SetWindowPlacement(hwnd, &wp); }
        }
    }
    sync_refresh_rate(hwnd);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN if lp.0 & (1 << 30) == 0 => match VIRTUAL_KEY(wp.0 as u16) {
            VK_F | VK_F11 => toggle_fullscreen(hwnd),
            VK_ESCAPE if FULLSCREEN.load(Relaxed) => toggle_fullscreen(hwnd),
            VK_ESCAPE => std::process::exit(0),
            VK_SPACE => COMPARE.store(true, Relaxed),
            VK_M => ui::toggle_mute(),
            VK_S => shot::WANTED.store(true, Relaxed),
            _ => {}
        },
        WM_KEYUP if wp.0 == VK_SPACE.0 as usize => COMPARE.store(false, Relaxed),
        WM_KILLFOCUS => COMPARE.store(false, Relaxed),
        WM_MOUSEWHEEL => ui::wheel((wp.0 >> 16) as i16 as i32),
        WM_RBUTTONUP => ui::popup(hwnd),
        WM_INITMENU => ui::refresh_bar(HMENU(wp.0 as _)),
        WM_COMMAND => ui::command(hwnd, wp.0 & 0xffff),
        WM_LBUTTONDBLCLK => toggle_fullscreen(hwnd),
        // Menus and the slider window ask this window, their owner, for the cursor too,
        // so only hide it when nothing but the video is open.
        WM_SETCURSOR if FULLSCREEN.load(Relaxed) => unsafe {
            let busy = MENU_OPEN.load(Relaxed) || ui::window().is_some();
            let arrow = if busy { LoadCursorW(None, IDC_ARROW).ok() } else { None };
            SetCursor(arrow.as_ref());
            return LRESULT(1);
        },
        WM_ENTERMENULOOP => MENU_OPEN.store(true, Relaxed),
        WM_EXITMENULOOP => MENU_OPEN.store(false, Relaxed),
        update::WM_UPDATE => ui::refresh_title(hwnd),
        WM_DESTROY => std::process::exit(0),
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn main() -> Result<()> {
    if let Some(name) = std::env::args().nth(1) { settings::preview(|s| s.device = name); }
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        // A gamepad on the console doesn't count as PC input: keep the screen awake.
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);

        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("capdeck"),
            ..Default::default()
        });
        let mut r = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, true, WINDOW_EX_STYLE(0))?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("capdeck"), w!("CapDeck"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            ((sw - w) / 2).max(0), ((sh - h) / 2).max(0), w.min(sw), h.min(sh),
            None, None, inst, None,
        )?;
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            SendMessageW(hwnd, WM_SETICON, WPARAM(which as _), LPARAM(icon(GetSystemMetrics(metric))?.0 as _));
        }

        ui::show_bar(hwnd, true);
        let h = hwnd.0 as isize;
        std::thread::spawn(move || video::run(HWND(h as _)));
        std::thread::spawn(audio::run);
        std::thread::spawn(audio::watch_default);
        if settings::get().updates { update::check(hwnd); }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if ui::is_slider_message(&msg) { continue; }
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_loads_at_every_size() {
        for size in [16, 20, 24, 32, 40, 48, 64, 96] { assert!(super::icon(size).is_ok(), "{size}"); }
    }
}
