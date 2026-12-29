//! Performance overlay: text and bars painted with GDI into a texture the video pipeline blends on top.
//! Not a separate window: that would push fullscreen through the desktop compositor and add delay.
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Direct3D11::*, Dxgi::Common::*, Gdi::*},
    },
    core::*,
};

/// (cost, limit) in ms gets a bar, red above the limit; a line without one is a heading or note.
#[derive(Clone)]
pub struct Line { text: String, ms: Option<(f64, f64)> }
pub fn note(text: impl Into<String>) -> Line { Line { text: text.into(), ms: None } }
pub fn cost(text: impl Into<String>, ms: f64, limit: f64) -> Line { Line { text: text.into(), ms: Some((ms, limit)) } }

const NAME: usize = 25;
const COLS: i32 = NAME as i32 + 11; // "name  12.34 ms"
const BAR: i32 = 16; // characters; a full bar is one 60 fps frame
const FRAME_MS: f64 = 1000.0 / 60.0;

/// Paints premultiplied BGRA: a translucent dark panel with solid text.
pub fn paint(lines: &[Line], font_px: i32) -> (Vec<u8>, u32, u32) {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let font = CreateFontW(-font_px, 0, 0, 0, 500, 0, 0, 0, 0, 0, 0, ANTIALIASED_QUALITY.0 as u32, 0, w!("Consolas"));
        let old_font = SelectObject(dc, font);
        let mut cell = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &[b'0' as u16], &mut cell);
        let (cw, ch, pad) = (cell.cx.max(1), cell.cy.max(1), font_px / 2);
        let cols = if lines.iter().any(|l| l.ms.is_some()) { COLS + BAR + 1 } else { lines.iter().map(|l| l.text.chars().count()).max().unwrap_or(0) as i32 };
        let (w, h) = (cw * cols + pad * 2, ch * lines.len() as i32 + pad * 2);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let mut out = vec![];
        if let Ok(bmp) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT);
            for (i, l) in lines.iter().enumerate() {
                let y = pad + ch * i as i32;
                let (text, color) = match l.ms {
                    Some((ms, _)) => (format!("{:<NAME$.NAME$}{ms:>7.2} ms", l.text), 0xffffff),
                    None => (l.text.clone(), 0xffd080), // BGR: light blue
                };
                SetTextColor(dc, COLORREF(color));
                let _ = TextOutW(dc, pad, y, &text.encode_utf16().collect::<Vec<_>>());
                if let Some((ms, limit)) = l.ms {
                    let full = cw * BAR;
                    let len = ((ms / FRAME_MS * full as f64) as i32).clamp(1, full);
                    let x = pad + cw * COLS;
                    let brush = CreateSolidBrush(COLORREF(if ms > limit { 0x5050ff } else { 0x80d060 })); // red : green
                    FillRect(dc, &RECT { left: x, top: y + ch / 4, right: x + len, bottom: y + ch * 3 / 4 }, brush);
                    let _ = DeleteObject(brush);
                }
            }
            let _ = GdiFlush();
            out = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            for p in out.chunks_exact_mut(4) { p[3] = p[0].max(p[1]).max(p[2]).max(185); }
            SelectObject(dc, old);
            let _ = DeleteObject(bmp);
        }
        SelectObject(dc, old_font);
        let _ = DeleteObject(font);
        let _ = DeleteDC(dc);
        (out, w as u32, h as u32)
    }
}

/// What the volume was just changed to.
pub fn volume(percent: i32, mute: bool) -> String {
    let n = percent as usize / 5;
    format!("Volume {percent:>3}% {}{}{}", "█".repeat(n), "░".repeat(20 - n), if mute { " muted" } else { "" })
}

pub struct Overlay { pub srv: ID3D11ShaderResourceView, pub size: (u32, u32) }

impl Overlay {
    /// The performance lines, if on, with a short notice above them, such as a new volume.
    /// None if there is nothing to show, or if it fails: never stop the video over a missing overlay.
    pub fn panel(dev: &ID3D11Device, perf: &[Line], notice: &Option<String>, window_height: u32) -> Option<Self> {
        let lines: Vec<Line> = notice.iter().map(note).chain(perf.iter().cloned()).collect();
        if lines.is_empty() { return None; }
        Overlay::new(dev, &lines, if perf.is_empty() { window_height * 2 } else { window_height }).ok()
    }
    /// ponytail: a new small texture on each refresh (twice a second); reuse one if it ever shows up in timings.
    pub fn new(dev: &ID3D11Device, lines: &[Line], window_height: u32) -> Result<Self> {
        let (px, w, h) = paint(lines, (window_height as i32 / 70).max(13));
        if px.is_empty() { return Err(Error::new(E_FAIL, "overlay bitmap")); }
        let (mut tex, mut srv) = (None, None);
        unsafe {
            dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
            }, Some(&D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 }), Some(&mut tex))?;
            dev.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut srv))?;
        }
        Ok(Overlay { srv: srv.unwrap(), size: (w, h) })
    }
}
