//! Matches the monitor to the video while fullscreen: 60 fps on 144 Hz shows frames unevenly, on 120 Hz evenly.
use windows::{
    Win32::{Foundation::HWND, Graphics::Gdi::*},
    core::PCWSTR,
};

/// Drivers report 119 or 143 for 120 / 144 (119.88, 143.9), hence the +1.
fn even(hz: u32, fps: u32) -> bool { fps > 0 && (hz % fps == 0 || (hz + 1) % fps == 0) }

/// Fastest rate that is a whole multiple of `fps`; None if the current one already is, or none exists.
fn best(current: u32, fps: u32, rates: &[u32]) -> Option<u32> {
    if even(current, fps) { return None; }
    rates.iter().copied().filter(|&hz| hz >= fps && even(hz, fps)).max()
}

fn device(hwnd: HWND) -> [u16; 32] {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    unsafe { let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi as *mut _ as _); }
    mi.szDevice
}

fn mode(dev: PCWSTR, which: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut m = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(dev, which, &mut m) }.as_bool().then_some(m)
}

/// Switches the window's monitor. Returns its device name if it changed, for `restore`.
/// CDS_FULLSCREEN is temporary: Windows undoes it by itself if this program quits or crashes.
pub fn match_rate(hwnd: HWND, fps: u32) -> Option<[u16; 32]> {
    let name = device(hwnd);
    let dev = PCWSTR(name.as_ptr());
    let now = mode(dev, ENUM_CURRENT_SETTINGS)?;
    let same = |m: &DEVMODEW| (m.dmPelsWidth, m.dmPelsHeight, m.dmBitsPerPel) == (now.dmPelsWidth, now.dmPelsHeight, now.dmBitsPerPel);
    let rates: Vec<u32> = (0..).map_while(|i| mode(dev, ENUM_DISPLAY_SETTINGS_MODE(i))).filter(same).map(|m| m.dmDisplayFrequency).collect();
    let mut m = now;
    m.dmDisplayFrequency = best(now.dmDisplayFrequency, fps, &rates)?;
    m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY;
    let ok = unsafe { ChangeDisplaySettingsExW(dev, Some(&m), None, CDS_FULLSCREEN, None) } == DISP_CHANGE_SUCCESSFUL;
    ok.then_some(name)
}

/// Back to the rate saved in Windows.
pub fn restore(name: [u16; 32]) {
    unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), None, None, CDS_TYPE(0), None); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picks_an_even_multiple() {
        let rates = [60, 75, 100, 119, 120, 143, 144, 240];
        assert_eq!(best(143, 60, &rates[..7]), Some(120));
        assert_eq!(best(144, 50, &rates[..7]), Some(100));
        assert_eq!(best(240, 60, &rates), None); // already even
        assert_eq!(best(119, 60, &rates), None);
        assert_eq!(best(75, 60, &[75]), None); // nothing better
        assert_eq!(best(144, 0, &rates), None); // video not running yet
    }
}
