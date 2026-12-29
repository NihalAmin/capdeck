//! Menu bar, the same menus on right-click, and the slider window, both plain Win32.
use crate::{audio, settings::{self, SLIDERS, Settings}, update::{self, State}, video, *};
use std::{cell::RefCell, sync::atomic::{AtomicI32, AtomicIsize}, time::{Duration, Instant}};
use windows::Win32::{
    Media::Audio::{eCapture, eRender},
    System::ApplicationInstallationAndServicing::*,
    UI::Controls::*,
};

const TBM_GETPOS: u32 = WM_USER; // both missing from the windows crate
const ACTCTX_FLAG_RESOURCE_NAME_VALID: u32 = 8;

type Action = Box<dyn FnOnce(HWND)>;
struct Menu { h: HMENU }
type Actions = Vec<Action>;

fn text(s: &str) -> HSTRING { HSTRING::from(s.replace('&', "&&")) }

impl Menu {
    fn new() -> Result<Self> { Ok(Menu { h: unsafe { CreatePopupMenu()? } }) }
    fn item(&self, acts: &mut Actions, label: &str, on: bool, f: impl FnOnce(HWND) + 'static) {
        acts.push(Box::new(f));
        let flags = MF_STRING | if on { MF_CHECKED } else { MF_UNCHECKED };
        unsafe { let _ = AppendMenuW(self.h, flags, acts.len(), &text(label)); }
    }
    fn set(&self, acts: &mut Actions, label: &str, on: bool, f: impl FnOnce(&mut Settings) + 'static) {
        self.item(acts, label, on, |_| settings::update(f));
    }
    fn note(&self, label: &str) { unsafe { let _ = AppendMenuW(self.h, MF_STRING | MF_GRAYED, 0, &text(label)); } }
    fn line(&self) { unsafe { let _ = AppendMenuW(self.h, MF_SEPARATOR, 0, None); } }
    fn sub(&self, label: &str, m: Menu) { unsafe { let _ = AppendMenuW(self.h, MF_POPUP, m.h.0 as usize, &text(label)); } }
}

const UPDATE: usize = 5;
fn titles() -> [&'static str; 6] {
    ["Device", "Video", "Audio", "Picture", "View", if matches!(update::state(), State::Found(_)) { "Update available" } else { "Update" }]
}

fn fill([device, video, sound, picture, view, news]: &[Menu; 6], a: &mut Actions) -> Result<()> {
    let s = settings::get();
    let (modes, mode) = { let l = video::LIVE.lock().unwrap(); (l.modes.clone(), l.mode) };

    device.set(a, "Auto (USB capture card)", s.device.is_empty(), |s| s.device.clear());
    for (n, _) in video::devices().unwrap_or_default() {
        // A new device has other modes, so its mode choices start on auto.
        device.set(a, &n.clone(), s.device == n, move |s| {
            *s = Settings { device: n, width: 0, height: 0, fps: 0, format: 0, ..s.clone() };
        });
    }

    let mut sizes: Vec<_> = modes.iter().map(|m| (m.w, m.h)).collect();
    sizes.sort_by_key(|&(w, h)| std::cmp::Reverse((w * h, w)));
    sizes.dedup();
    let m = Menu::new()?;
    m.set(a, "Auto (best)", s.width == 0, |s| (s.width, s.height) = (0, 0));
    for (w, h) in sizes {
        let top = modes.iter().filter(|m| (m.w, m.h) == (w, h)).map(|m| m.rate()).max().unwrap_or(0);
        m.set(a, &format!("{w} x {h}   (up to {top} fps)"), (s.width, s.height) == (w, h), move |s| (s.width, s.height) = (w, h));
    }
    video.sub("Resolution", m);

    // Only what the current resolution can do
    let here: Vec<_> = modes.iter().filter(|m| mode.is_some_and(|c| (c.w, c.h) == (m.w, m.h))).collect();
    let mut rates: Vec<_> = here.iter().map(|m| m.rate()).collect();
    rates.sort_by_key(|&r| std::cmp::Reverse(r));
    rates.dedup();
    let m = Menu::new()?;
    m.set(a, "Auto (fastest)", s.fps == 0, |s| s.fps = 0);
    for r in rates { m.set(a, &format!("{r} fps"), s.fps == r, move |s| s.fps = r); }
    video.sub("Frame rate", m);

    let m = Menu::new()?;
    m.set(a, "Auto", s.format == 0, |s| s.format = 0);
    if here.iter().any(|m| m.raw) { m.set(a, "Uncompressed (YUY2)", s.format == 1, |s| s.format = 1); }
    if here.iter().any(|m| !m.raw) { m.set(a, "Compressed (MJPEG)", s.format == 2, |s| s.format = 2); }
    video.sub("Format", m);
    video.line();
    let m = Menu::new()?;
    for (i, n) in ["Auto (what the card reports)", "BT.601", "BT.709"].iter().enumerate() {
        m.set(a, n, s.matrix == i as u32, move |s| s.matrix = i as u32);
    }
    video.sub("Color standard", m);
    let m = Menu::new()?;
    for (i, n) in ["Auto (what the card reports)", "Limited (TV)", "Full (PC)"].iter().enumerate() {
        m.set(a, n, s.range == i as u32, move |s| s.range = i as u32);
    }
    video.sub("Brightness range", m);

    let m = Menu::new()?;
    m.set(a, "Auto (matches the video device)", s.audio_in.is_empty(), |s| s.audio_in.clear());
    for (n, _) in audio::endpoints(eCapture).unwrap_or_default() { m.set(a, &n.clone(), s.audio_in == n, |s| s.audio_in = n); }
    sound.sub("Input", m);
    let m = Menu::new()?;
    m.set(a, "Windows default", s.audio_out.is_empty(), |s| s.audio_out.clear());
    for (n, _) in audio::endpoints(eRender).unwrap_or_default() { m.set(a, &n.clone(), s.audio_out == n, |s| s.audio_out = n); }
    sound.sub("Output", m);
    sound.line();
    sound.item(a, "Mute\tM", s.mute, |_| toggle_mute());
    sound.item(a, "Volume...\tMouse wheel", false, |h| sliders(h, true));

    for (i, n) in ["Plain upscaling", "FSR upscaling (fast)", "FSRCNNX upscaling (AI, slower)"].iter().enumerate() {
        picture.set(a, n, s.upscaler == i as u32, move |s| s.upscaler = i as u32);
    }
    picture.set(a, "Upscaler at native size too (crisper, needs FSR or FSRCNNX)", s.native, |s| s.native ^= true);
    picture.line();
    picture.item(a, "Sharpening, debanding, color...", false, |h| sliders(h, false));
    picture.line();
    picture.item(a, "Show original (or hold Space)", COMPARE.load(Relaxed), |_| { COMPARE.fetch_xor(true, Relaxed); });
    picture.item(a, "Save screenshot\tS", false, |_| shot::WANTED.store(true, Relaxed));

    view.item(a, "Fullscreen\tF11", FULLSCREEN.load(Relaxed), toggle_fullscreen);
    view.item(a, "Match monitor refresh rate in fullscreen", s.match_hz, |h| {
        settings::update(|s| s.match_hz ^= true);
        sync_refresh_rate(h);
    });
    view.set(a, "Allow tearing (lowest delay)", s.tearing, |s| s.tearing ^= true);
    view.set(a, "Performance overlay", s.overlay, |s| s.overlay ^= true);
    view.set(a, "Stats in title bar", s.stats, |s| s.stats ^= true);
    view.line();
    view.item(a, "Quit", false, |_| std::process::exit(0));

    news.note(&format!("CapDeck {}", update::VERSION));
    match update::state() {
        State::Found(r) => {
            let notes = r.clone();
            news.item(a, &format!("Install {} and restart", r.version), false, |h| update::install(h, r));
            news.item(a, "What's new", false, move |_| update::open_notes(&notes));
        }
        State::Busy(what) => news.note(what),
        other => {
            match other { State::Latest => news.note("You have the latest version"), State::Failed(e) => news.note(&e), _ => {} }
            news.item(a, "Check now", false, update::check);
        }
    }
    news.line();
    news.set(a, "Check at startup", s.updates, |s| s.updates ^= true);
    Ok(())
}

fn groups(root: HMENU) -> Result<[Menu; 6]> {
    let g = [Menu::new()?, Menu::new()?, Menu::new()?, Menu::new()?, Menu::new()?, Menu::new()?];
    for (m, t) in g.iter().zip(titles()) { unsafe { AppendMenuW(root, MF_POPUP, m.h.0 as usize, &text(t))?; } }
    Ok(g)
}

// Only the window thread touches these.
thread_local! {
    static BAR: RefCell<Option<(HMENU, [Menu; 6])>> = const { RefCell::new(None) };
    static ACTIONS: RefCell<Actions> = const { RefCell::new(vec![]) };
}

/// Shows or hides the menu bar.
pub fn show_bar(hwnd: HWND, on: bool) {
    let bar = BAR.with_borrow_mut(|b| {
        if b.is_none() {
            let root = unsafe { CreateMenu() }.ok()?;
            *b = Some((root, groups(root).ok()?));
        }
        b.as_ref().map(|b| b.0)
    });
    unsafe { let _ = SetMenu(hwnd, if on { bar.unwrap_or_default() } else { HMENU::default() }); }
}

/// Shows on the menu bar whether there is an update.
pub fn refresh_title(hwnd: HWND) {
    BAR.with_borrow(|b| {
        let Some((root, groups)) = b else { return };
        unsafe {
            let _ = ModifyMenuW(*root, UPDATE as u32, MF_BYPOSITION | MF_POPUP, groups[UPDATE].h.0 as usize, &text(titles()[UPDATE]));
            let _ = DrawMenuBar(hwnd);
        }
    });
}

/// WM_INITMENU: refill the dropdowns, so devices, modes and check marks are always current.
pub fn refresh_bar(opening: HMENU) {
    BAR.with_borrow(|b| {
        let Some((root, groups)) = b else { return };
        if *root != opening { return; }
        for g in groups { unsafe { while DeleteMenu(g.h, 0, MF_BYPOSITION).is_ok() {} } }
        let mut acts = vec![];
        let _ = fill(groups, &mut acts);
        ACTIONS.set(acts);
    });
}

/// WM_COMMAND from the bar or the right-click menu.
pub fn command(hwnd: HWND, id: usize) {
    let act = ACTIONS.with_borrow_mut(|a| (id > 0 && id <= a.len()).then(|| a.swap_remove(id - 1)));
    ACTIONS.set(vec![]); // ids are good for one click; the next opening makes new ones
    if let Some(f) = act { f(hwnd); }
}

/// The same menus at the mouse, for fullscreen.
pub fn popup(hwnd: HWND) {
    unsafe {
        let Ok(root) = CreatePopupMenu() else { return };
        let mut acts = vec![];
        let ok = groups(root).and_then(|g| fill(&g, &mut acts)).is_ok();
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        SetCursor(LoadCursorW(None, IDC_ARROW).ok().as_ref());
        let id = if ok { TrackPopupMenu(root, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, None).0 as usize } else { 0 };
        let _ = DestroyMenu(root); // takes the submenus with it
        ACTIONS.set(acts);
        command(hwnd, id);
    }
}

static NOTICE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Shows a line on the video for a moment.
pub fn notify(text: String) { *NOTICE.lock().unwrap() = Some((text, Instant::now())); }
/// What the video should show now, if anything.
pub fn notice() -> Option<String> {
    NOTICE.lock().unwrap().as_ref().filter(|(_, t)| t.elapsed() < Duration::from_millis(1500)).map(|(s, _)| s.clone())
}

fn change_volume(f: impl FnOnce(&mut Settings)) {
    settings::update(f);
    let s = settings::get();
    notify(crate::overlay::volume(s.sliders[settings::VOLUME], s.mute));
    if let Some(w) = window() { show_values(w); }
}
pub fn toggle_mute() { change_volume(|s| s.mute ^= true); }

/// One notch is 5%. Touchpads and smooth wheels send parts of a notch, so those add up first.
pub fn wheel(delta: i32) {
    static PART: AtomicI32 = AtomicI32::new(0);
    let sum = PART.load(Relaxed) + delta;
    PART.store(sum % WHEEL_DELTA as i32, Relaxed);
    let notches = sum / WHEEL_DELTA as i32;
    if notches != 0 { change_volume(|s| add_volume(s, notches * 5)); }
}
/// Turning it up also unmutes.
fn add_volume(s: &mut Settings, by: i32) {
    let d = &SLIDERS[settings::VOLUME];
    s.sliders[settings::VOLUME] = (s.sliders[settings::VOLUME] + by).clamp(d.min, d.max);
    s.mute &= by < 0;
}

/// The slider window shows either the picture or the sound settings.
static SOUND: AtomicBool = AtomicBool::new(false);
fn shown() -> std::ops::Range<usize> { if SOUND.load(Relaxed) { settings::VOLUME..SLIDERS.len() } else { 0..settings::VOLUME } }

static WINDOW: AtomicIsize = AtomicIsize::new(0);
const RESET: usize = 100; // slider i has id i, its label id 200+i
const MUTE: usize = 101;
const LABEL: i32 = 200;

/// The slider window, while it is open.
pub fn window() -> Option<HWND> {
    let h = HWND(WINDOW.load(Relaxed) as _);
    unsafe { IsWindow(h).as_bool() }.then_some(h)
}

/// Tab and arrow keys inside the slider window.
pub fn is_slider_message(msg: &MSG) -> bool {
    window().is_some_and(|h| unsafe { IsDialogMessageW(h, msg).as_bool() })
}

fn show_values(hwnd: HWND) {
    let s = settings::get();
    unsafe { if let Ok(b) = GetDlgItem(hwnd, MUTE as i32) { SendMessageW(b, BM_SETCHECK, WPARAM(s.mute as usize), None); } }
    for (i, d) in SLIDERS.iter().enumerate() {
        unsafe {
            if let Ok(l) = GetDlgItem(hwnd, LABEL + i as i32) { let _ = SetWindowTextW(l, &HSTRING::from(format!("{}: {}", d.label, s.sliders[i]))); }
            if let Ok(b) = GetDlgItem(hwnd, i as i32) { SendMessageW(b, TBM_SETPOS, WPARAM(1), LPARAM(s.sliders[i] as isize)); }
        }
    }
}

extern "system" fn slider_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HSCROLL => {
                let bar = HWND(lp.0 as _);
                let (i, v) = (GetDlgCtrlID(bar) as usize, SendMessageW(bar, TBM_GETPOS, None, None).0 as i32);
                if i < SLIDERS.len() {
                    settings::preview(|s| s.sliders[i] = v);
                    show_values(hwnd);
                    if (wp.0 & 0xffff) as u32 == TB_ENDTRACK { settings::save(); }
                }
            }
            WM_COMMAND if wp.0 & 0xffff == RESET => {
                settings::update(|s| for i in shown() { s.sliders[i] = SLIDERS[i].default });
                show_values(hwnd);
            }
            WM_COMMAND if wp.0 & 0xffff == MUTE => toggle_mute(),
            WM_MOUSEWHEEL => {} // not the video's: Windows would pass it on to the owner
            WM_COMMAND if wp.0 & 0xffff == IDCANCEL.0 as usize => { let _ = DestroyWindow(hwnd); } // Esc
            WM_DESTROY => settings::save(),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

fn sliders(owner: HWND, sound: bool) {
    let same = SOUND.swap(sound, Relaxed) == sound;
    if let Some(h) = window() {
        if same { unsafe { let _ = SetForegroundWindow(h); } return; }
        unsafe { let _ = DestroyWindow(h); }
    }
    let _ = build_sliders(owner);
}

fn build_sliders(owner: HWND) -> Result<()> {
    unsafe {
        // Modern control style without shipping a manifest: borrow the one inside shell32.
        let dir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let file = HSTRING::from(format!("{dir}\\System32\\shell32.dll"));
        let ctx = CreateActCtxW(&ACTCTXW {
            cbSize: size_of::<ACTCTXW>() as u32, dwFlags: ACTCTX_FLAG_RESOURCE_NAME_VALID,
            lpSource: PCWSTR(file.as_ptr()), lpResourceName: PCWSTR(124 as _), ..Default::default()
        });
        let mut cookie = 0;
        let styled = ctx.is_ok_and(|c| ActivateActCtx(c, &mut cookie).is_ok());
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: 8, dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES });

        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(slider_proc), hInstance: inst, hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as _), lpszClassName: w!("capdeck-sliders"), ..Default::default()
        });
        let (sound, rows) = (SOUND.load(Relaxed), shown().len() as i32);
        let dpi = GetDpiForWindow(owner);
        let px = |v: i32| v * dpi as i32 / 96;
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let mut r = RECT { left: 0, top: 0, right: px(440), bottom: px(36 * rows + 56) };
        AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_TOOLWINDOW, dpi)?;
        let mut o = RECT::default();
        GetWindowRect(owner, &mut o)?;
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, w!("capdeck-sliders"), if sound { w!("Sound") } else { w!("Picture") }, style,
            o.left + px(24), o.top + px(56), r.right - r.left, r.bottom - r.top, owner, None, inst, None)?;
        WINDOW.store(h.0 as isize, Relaxed);
        let font = CreateFontW(-px(12), 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 5, 0, w!("Segoe UI"));
        let child = |class: PCWSTR, text: PCWSTR, st: u32, x: i32, y: i32, w: i32, hh: i32, id: usize| -> Result<HWND> {
            let c = CreateWindowExW(WINDOW_EX_STYLE(0), class, text, WS_CHILD | WS_VISIBLE | WINDOW_STYLE(st),
                px(x), px(y), px(w), px(hh), h, HMENU(id as _), inst, None)?;
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            Ok(c)
        };
        for (row, i) in shown().enumerate() {
            let (y, d) = (12 + 36 * row as i32, &SLIDERS[i]);
            child(w!("STATIC"), w!(""), 0, 14, y + 5, 140, 22, LABEL as usize + i)?;
            let b = child(w!("msctls_trackbar32"), w!(""), WS_TABSTOP.0 | TBS_NOTICKS, 156, y, 270, 30, i)?;
            SendMessageW(b, TBM_SETRANGEMIN, WPARAM(0), LPARAM(d.min as isize));
            SendMessageW(b, TBM_SETRANGEMAX, WPARAM(1), LPARAM(d.max as isize));
            SendMessageW(b, TBM_SETPAGESIZE, None, LPARAM(((d.max - d.min) / 10).max(1) as isize));
        }
        child(w!("BUTTON"), w!("Reset all"), WS_TABSTOP.0, 14, 36 * rows + 16, 100, 28, RESET)?;
        if sound {
            child(w!("BUTTON"), w!("Mute"), WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32, 130, 36 * rows + 18, 60, 24, MUTE)?;
            child(w!("STATIC"), w!("Or use the mouse wheel and M on the video"), 0, 194, 36 * rows + 22, 240, 22, 300)?;
        } else {
            child(w!("STATIC"), w!("Hold Space on the video to see the original"), 0, 130, 36 * rows + 22, 300, 22, 300)?;
        }
        show_values(h);
        let _ = ShowWindow(h, SW_SHOW);
        if styled { let _ = DeactivateActCtx(0, cookie); }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_stays_in_range_and_turning_it_up_unmutes() {
        let mut s = Settings { mute: true, ..Default::default() };
        add_volume(&mut s, -5);
        assert_eq!((s.sliders[settings::VOLUME], s.mute), (95, true));
        add_volume(&mut s, 50);
        assert_eq!((s.sliders[settings::VOLUME], s.mute), (100, false));
        add_volume(&mut s, -500);
        assert_eq!(s.sliders[settings::VOLUME], 0);
        for v in 0..=100 { assert_eq!(crate::overlay::volume(v, false).chars().count(), 32); }
    }
}
