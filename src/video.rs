use crate::{overlay::{Overlay, cost, note}, render::{Consts, Pipeline}, settings::{self, Settings, VIDEO_GEN, AUDIO_GEN}, *};
use std::{ffi::c_void, fmt, time::{Duration, Instant}};
use windows::Win32::{
    Graphics::{Direct3D::*, Direct3D11::*, Dxgi::{Common::*, *}},
    Media::MediaFoundation::*,
    System::Com::*,
};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode { pub w: u32, pub h: u32, pub fps: f64, pub raw: bool }
impl Mode {
    pub fn rate(&self) -> u32 { self.fps.round() as u32 }
}
impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}x{} {}", self.w, self.h, if self.raw { "raw YUY2" } else { "MJPEG" })
    }
}

/// What the open device is and offers, for the menu.
pub struct Live { pub device: String, pub modes: Vec<Mode>, pub mode: Option<Mode> }
pub static LIVE: Mutex<Live> = Mutex::new(Live { device: String::new(), modes: vec![], mode: None });

/// The user's choices first. Then auto: smoothest up to 60, sharpest up to 1080p, raw over MJPEG.
fn score(m: &Mode, s: &Settings) -> [u32; 7] {
    let wants = |auto: bool, hit: bool| (auto || hit) as u32;
    [
        wants(s.width == 0, (m.w, m.h) == (s.width, s.height)),
        wants(s.fps == 0, m.rate() == s.fps),
        wants(s.format == 0, m.raw == (s.format == 1)),
        (m.w * 9 == m.h * 16 && m.h <= 1080) as u32, m.rate().min(60), m.w * m.h, m.raw as u32,
    ]
}

/// Spots frames that waited in a queue because the GPU fell behind, so that delay never builds up.
struct Queue { best: f64, skipped: u32 }

impl Queue {
    /// `age` and `frame` in ms. True if a newer frame must already be waiting.
    fn stale(&mut self, age: f64, frame: f64) -> bool {
        self.best = age.min(self.best + 0.01); // creeps up, in case the card's clock drifts
        if age <= self.best + 1.5 * frame { self.skipped = 0; return false; }
        self.skipped += 1;
        if self.skipped <= 8 { return true; }
        *self = Queue { best: age, skipped: 0 }; // skipping did not help: this is simply the card's delay now
        false
    }
}

struct Gpu {
    hwnd: HWND, pipe: Pipeline, swap: IDXGISwapChain1,
    flags: DXGI_SWAP_CHAIN_FLAG, rtv: Option<ID3D11RenderTargetView>, size: (u32, u32), scaling: &'static str,
}

impl Gpu {
    fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory5 = CreateDXGIFactory1()?;
            // Always the fastest GPU, even if another one drives this monitor: on a hybrid laptop the
            // integrated one is too slow for FSRCNNX, and handing over the finished picture costs less.
            let adapter = factory.cast::<IDXGIFactory6>().and_then(|f| f.EnumAdapterByGpuPreference::<IDXGIAdapter>(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)).ok();
            let kind = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
            let pipe = Pipeline::new(adapter.as_ref(), kind)?;
            let mut tear = BOOL(0);
            let _ = factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &mut tear as *mut _ as _, 4);
            let flags = if tear.as_bool() { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) };
            let swap = factory.CreateSwapChainForHwnd(&pipe.dev, hwnd, &DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3, // a newer frame replaces a waiting one instead of blocking
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: flags.0 as u32,
                ..Default::default()
            }, None, None)?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            pipe.dev.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1)?;
            Ok(Gpu { hwnd, pipe, swap, flags, rtv: None, size: (0, 0), scaling: "" })
        }
    }

    /// Returns how long Present took.
    fn draw(&mut self, input: &ID3D11ShaderResourceView, s: &Settings, bt709: bool, full: bool, w: u32, h: u32) -> Result<Duration> {
        unsafe {
            let mut r = RECT::default();
            GetClientRect(self.hwnd, &mut r)?;
            let size = (r.right as u32, r.bottom as u32);
            if size.0 == 0 || size.1 == 0 { return Ok(Duration::ZERO); } // minimized
            if self.rtv.is_none() || size != self.size {
                self.pipe.ctx.OMSetRenderTargets(None, None);
                self.rtv = None;
                self.swap.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, self.flags)?;
                let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
                self.pipe.dev.CreateRenderTargetView(&back, None, Some(&mut self.rtv))?;
                self.size = size;
            }
            let k = (size.0 as f32 / w as f32).min(size.1 as f32 / h as f32);
            let dst = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
            let at = (((size.0 - dst.0.min(size.0)) / 2) as f32, ((size.1 - dst.1.min(size.1)) / 2) as f32);
            let c = Consts::new(s, bt709, full, (w, h), dst, COMPARE.load(Relaxed));
            self.scaling = c.scaling();
            self.pipe.poll_timer();
            self.pipe.draw(input, &c, self.rtv.as_ref().unwrap(), at)?;
            let tear = s.tearing && self.flags.0 != 0;
            let t = Instant::now();
            self.swap.Present(0, if tear { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }).ok()?;
            let took = t.elapsed();
            // After Present, so this frame is not late. ponytail: waits for the GPU, which can cost
            // the next frame on a slow one; poll the copy over later frames if that shows.
            if shot::WANTED.swap(false, Relaxed) { shot::save(self.pipe.picture(input, &c), dst); }
            Ok(took)
        }
    }
}

/// Every camera-class device: capture cards and webcams.
pub fn devices() -> Result<Vec<(String, IMFActivate)>> {
    unsafe {
        let mut attr = None;
        MFCreateAttributes(&mut attr, 1)?;
        let attr = attr.unwrap();
        attr.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut n) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&attr, &mut list, &mut n)?;
        let devs: Vec<IMFActivate> = (0..n as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list as *const c_void));
        devs.into_iter().map(|d| {
            let (mut p, mut l) = (PWSTR::null(), 0);
            d.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut p, &mut l)?;
            let name = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            Ok((name, d))
        }).collect()
    }
}

/// ponytail: matched by name, so two identical cards can't be told apart; use the symbolic link if that matters.
fn open(want: &str) -> Result<(IMFMediaSource, String)> {
    let want = if want.is_empty() { "USB" } else { want }; // auto: UVC capture cards call themselves "USB3 Video" etc.
    let all = devices()?;
    match all.iter().find(|(n, _)| n.to_lowercase().contains(&want.to_lowercase())) {
        Some((n, d)) => Ok((unsafe { d.ActivateObject()? }, n.clone())),
        None => Err(Error::new(E_FAIL, format!("no capture device matching \"{want}\" (found: {}). Choose one in the Device menu",
            all.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")))),
    }
}

/// Always shuts the device down, so the card is free for the next attempt.
struct Source(IMFMediaSource);
impl Drop for Source {
    fn drop(&mut self) { unsafe { let _ = self.0.Shutdown(); } }
}

fn stream(gpu: &mut Gpu) -> Result<()> {
    let generation = VIDEO_GEN.load(Relaxed); // before reading settings, so no change is missed
    let set = settings::get();
    unsafe {
        let (src, name) = open(&set.device)?;
        let src = Source(src);
        let mut attr = None;
        MFCreateAttributes(&mut attr, 1)?;
        let attr = attr.unwrap();
        attr.SetUINT32(&MF_LOW_LATENCY, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&src.0, &attr)?;

        let mut modes: Vec<(Mode, IMFMediaType)> = vec![];
        for t in (0..).map_while(|i| reader.GetNativeMediaType(STREAM, i).ok()) {
            let raw = match t.GetGUID(&MF_MT_SUBTYPE)? {
                g if g == MFVideoFormat_YUY2 => true,
                g if g == MFVideoFormat_MJPG => false,
                _ => continue,
            };
            let (s, f) = (t.GetUINT64(&MF_MT_FRAME_SIZE)?, t.GetUINT64(&MF_MT_FRAME_RATE)?);
            let m = Mode { w: (s >> 32) as u32, h: s as u32, fps: (f >> 32) as f64 / (f as u32).max(1) as f64, raw };
            modes.push((m, t));
        }
        let (mode, native) = modes.iter().max_by_key(|(m, _)| score(m, &set)).cloned().ok_or_else(|| Error::new(E_FAIL, "device has no YUY2 or MJPEG mode"))?;
        reader.SetCurrentMediaType(STREAM, None, &native)?;
        {
            let mut live = LIVE.lock().unwrap();
            live.modes = modes.iter().map(|m| m.0).collect();
            live.mode = Some(mode);
            if live.device != name { live.device = name.clone(); AUDIO_GEN.fetch_add(1, Relaxed); }
        }
        if !mode.raw {
            // Only on a slow USB link: let Windows decode MJPEG to the same YUY2 layout.
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_YUY2)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, native.GetUINT64(&MF_MT_FRAME_SIZE)?)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, native.GetUINT64(&MF_MT_FRAME_RATE)?)?;
            reader.SetCurrentMediaType(STREAM, None, &out)?;
        }
        let cur = reader.GetCurrentMediaType(STREAM)?;
        let is709 = cur.GetUINT32(&MF_MT_YUV_MATRIX).map_or(true, |m| m != MFVideoTransferMatrix_BT601.0 as u32);
        let is_full = cur.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);

        let Mode { w, h, .. } = mode;
        let (tex, srv) = gpu.pipe.source(w, h)?;

        gpu.pipe.gpu = Default::default();
        // Sums since the last report, in ms: card, copy, draw, present
        let (mut t0, mut last, mut frames, mut sum, mut slowest) = (Instant::now(), Instant::now(), 0u32, [0f64; 4], 0f64);
        let (mut perf, mut shown) = (vec![], None);
        shot::WANTED.store(false, Relaxed); // pressed while there was no picture
        let mut queue = Queue { best: f64::MAX, skipped: 0 };
        while VIDEO_GEN.load(Relaxed) == generation {
            let (mut flags, mut ts, mut sample) = (0, 0, None);
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                return Err(Error::new(E_FAIL, "capture stream ended"));
            }
            let Some(sample) = sample else { continue };
            let begin = Instant::now();
            let card = (MFGetSystemTime() - ts) as f64 / 1e4;
            if queue.stale(card, 1e3 / mode.fps) { continue; }
            let need = (w * h * 2) as usize; // a short buffer is a truncated USB frame: skip it
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0);
            // Lock() makes a copy of the whole frame first; Lock2D() does not
            let mut direct = buf.cast::<IMF2DBuffer>().ok().filter(|_| buf.GetCurrentLength().is_ok_and(|n| n as usize >= need));
            if let Some(b) = &direct {
                let mut pitch = 0;
                b.Lock2D(&mut p, &mut pitch)?;
                len = need as u32;
                if pitch != w as i32 * 2 { b.Unlock2D()?; direct = None; } // padded lines: let Lock() pack them
            }
            if direct.is_none() { buf.Lock(&mut p, None, Some(&mut len))?; }
            let up = if len as usize >= need { gpu.pipe.upload(&tex, std::slice::from_raw_parts(p, need), w).map(|_| true) } else { Ok(false) };
            if let Some(b) = &direct { b.Unlock2D()?; } else { buf.Unlock()?; }
            if !up? { continue; }
            let copied = Instant::now();
            let set = settings::get();
            let bt709 = if set.matrix == 0 { is709 } else { set.matrix == 2 };
            let full = if set.range == 0 { is_full } else { set.range == 2 };
            let notice = ui::notice();
            if notice != shown {
                shown = notice;
                gpu.pipe.overlay = Overlay::panel(&gpu.pipe.dev, &perf, &shown, gpu.size.1);
            }
            let present = gpu.draw(&srv, &set, bt709, full, w, h)?;

            let ms = |d: Duration| d.as_secs_f64() * 1e3;
            for (s, v) in sum.iter_mut().zip([card, ms(copied - begin), ms(copied.elapsed().saturating_sub(present)), ms(present)]) { *s += v; }
            slowest = slowest.max(ms(last.elapsed()));
            last = Instant::now();
            frames += 1;
            let dt = (last - t0).as_secs_f64();
            if dt >= 0.5 {
                let fps = frames as f64 / dt;
                let [card, copy, draw, show] = sum.map(|v| v / frames as f64);
                let (g, n) = std::mem::take(&mut gpu.pipe.gpu);
                let g = g.map(|v| v / n.max(1) as f64);
                let (cpu, gpu_ms) = (copy + draw + show, g.iter().sum::<f64>());
                perf = if set.overlay {
                    let frame = 1e3 / mode.fps; // what the chosen mode allows per frame
                    let step = |name: &str, ms| cost(format!("  {name}"), ms, frame);
                    vec![
                        note(format!("{fps:.1} fps   {mode}")),
                        cost("Frame time", 1e3 / fps, frame * 1.1), cost("Slowest frame", slowest, frame * 1.5),
                        note(""), note("CAPTURE CARD"), cost("  Capture + USB", card, f64::INFINITY),
                        note("CPU"), step("Copy frame to GPU", copy), step("Prepare drawing", draw), step("Hand to screen", show),
                        note("GPU"), step("Color convert + deband", g[0]), step(&format!("Upscale ({})", gpu.scaling), g[1]),
                        step("Sharpen + color", g[2]), step("This overlay", g[3]),
                        note(""), cost("Added by this app", cpu + gpu_ms, frame), cost("Total to finished image", card + cpu + gpu_ms, f64::INFINITY),
                        note(audio::status()),
                    ]
                } else { vec![] };
                gpu.pipe.overlay = Overlay::panel(&gpu.pipe.dev, &perf, &shown, gpu.size.1);
                let title = if set.stats { format!(
                    "CapDeck | {name} {mode} {fps:.1} fps | card {card:.1} ms, CPU {cpu:.2} ms, GPU {gpu_ms:.2} ms | {} {} | {}",
                    if bt709 { "BT.709" } else { "BT.601" }, if full { "full" } else { "limited" }, audio::status(),
                ) } else { "CapDeck".into() };
                let _ = SetWindowTextW(gpu.hwnd, &HSTRING::from(title));
                (t0, frames, sum, slowest) = (last, 0, [0.0; 4], 0.0);
            }
        }
    }
    Ok(()) // settings changed: reopen
}

pub fn run(hwnd: HWND) {
    let report = |e: Error| unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(format!("CapDeck | retrying: {e}")));
        std::thread::sleep(Duration::from_secs(1));
    };
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    loop {
        let mut gpu = match Gpu::new(hwnd) { Ok(g) => g, Err(e) => { report(e); continue } };
        // Unplugged card or console: keep the GPU, reopen the card. Lost GPU: start over.
        while unsafe { gpu.pipe.dev.GetDeviceRemovedReason() }.is_ok() {
            if let Err(e) = stream(&mut gpu) { report(e); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_queued_frames_are_skipped() {
        let mut q = Queue { best: f64::MAX, skipped: 0 };
        for i in 0..1000 { assert!(!q.stale(16.7 + (i % 5) as f64 * 2.0, 16.7)); } // normal jitter
        assert!(q.stale(90.0, 16.7) && q.stale(73.0, 16.7) && !q.stale(18.0, 16.7)); // a queue drains to the newest
        // If the card itself becomes slower, showing it late beats not showing it
        let shown = (0..1000).filter(|_| !q.stale(90.0, 16.7)).count();
        assert!(shown > 990, "{shown}");
    }
    const USB3: [(u32, u32, f64, bool); 7] = [(1920, 1080, 60.0002, false), (1920, 1080, 60.0002, true), (2048, 1152, 60.0002, true),
        (3840, 2160, 18.0, true), (2560, 1440, 30.0, true), (2560, 1440, 10.0, true), (1920, 1080, 30.0, true)];
    fn pick(v: &[(u32, u32, f64, bool)], s: &Settings) -> (u32, u32, u32, bool) {
        let m = v.iter().map(|&(w, h, fps, raw)| Mode { w, h, fps, raw }).max_by_key(|m| score(m, s)).unwrap();
        (m.w, m.h, m.rate(), m.raw)
    }
    #[test]
    fn auto_picks_raw_1080p60_on_usb3_and_720p60_on_usb2() {
        let auto = Settings::default();
        assert_eq!(pick(&USB3, &auto), (1920, 1080, 60, true));
        let usb2 = [(1920, 1080, 50.0, false), (1280, 720, 60.0002, false), (1360, 768, 60.0002, false), (640, 480, 60.0002, true)];
        assert_eq!(pick(&usb2, &auto), (1280, 720, 60, false));
    }
    #[test]
    fn user_choice_wins_and_impossible_choice_degrades() {
        let s = Settings { width: 2560, height: 1440, ..Default::default() };
        assert_eq!(pick(&USB3, &s), (2560, 1440, 30, true));
        assert_eq!(pick(&USB3, &Settings { fps: 60, ..s }), (2560, 1440, 30, true)); // resolution beats fps
        assert_eq!(pick(&USB3, &Settings { format: 2, ..Default::default() }), (1920, 1080, 60, false));
    }
}
