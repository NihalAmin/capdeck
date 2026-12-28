use crate::{settings::{self, AUDIO_GEN, AUDIO_MS, VOLUME}, video::LIVE};
use std::{collections::VecDeque, sync::atomic::{AtomicU32, Ordering::Relaxed}, time::Duration};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::*,
        Media::{Audio::*, Multimedia::WAVE_FORMAT_IEEE_FLOAT},
        System::{Com::*, Threading::*},
    },
    core::*,
};

static BUFFERED_MS: AtomicU32 = AtomicU32::new(u32::MAX);
static GAPS: AtomicU32 = AtomicU32::new(0);

pub fn status() -> String {
    match BUFFERED_MS.load(Relaxed) {
        u32::MAX => "no audio".into(),
        ms => format!("audio buffer {ms} ms, {} gaps", GAPS.load(Relaxed)),
    }
}

/// The card's clock and the speaker's clock drift apart. Resample by a hair (max 0.5%) to hold the
/// buffer at `target` frames, instead of slowly gaining delay or crackling.
struct Drift { q: VecDeque<[f32; 2]>, frac: f64, avg: f64, target: usize, extra: usize, primed: bool }

impl Drift {
    fn new(target: usize) -> Self {
        Drift { q: VecDeque::new(), frac: 0.0, avg: target as f64, target, extra: 0, primed: false }
    }
    /// Fills interleaved `out`; returns true if it ran dry.
    fn fill(&mut self, out: &mut [f32], ch: usize) -> bool {
        let want = self.target + self.extra;
        let t = want as f64;
        if self.q.len() > want * 4 { // stalled: jump back to live
            self.q.drain(..self.q.len() - want);
            self.avg = t;
        }
        out.fill(0.0);
        if !self.primed {
            if self.q.len() < want { return false; }
            (self.primed, self.avg) = (true, t);
        }
        self.avg += (self.q.len() as f64 - self.avg) * 0.01;
        let step = 1.0 + ((self.avg - t) / t * 0.01).clamp(-0.005, 0.005);
        for o in out.chunks_exact_mut(ch) {
            if self.q.len() < 3 { // ran dry: this PC needs a deeper buffer than asked, so learn it
                self.extra = (self.extra + self.target / 8).min(self.target * 2);
                self.primed = false;
                return true;
            }
            let (a, b, f) = (self.q[0], self.q[1], self.frac as f32);
            for c in 0..ch.min(2) { o[c] = a[c] + (b[c] - a[c]) * f; }
            self.frac += step;
            while self.frac >= 1.0 { self.q.pop_front(); self.frac -= 1.0; }
        }
        false
    }
}

/// Active endpoints with their friendly names; `flow` is eCapture or eRender.
pub fn endpoints(flow: EDataFlow) -> Result<Vec<(String, IMMDevice)>> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..list.GetCount()?).map(|i| {
            let d = list.Item(i)?;
            Ok((d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string(), d))
        }).collect()
    }
}

fn find(flow: EDataFlow, want: &str) -> Result<IMMDevice> {
    let want = want.to_lowercase();
    endpoints(flow)?.into_iter().find(|(n, _)| !want.is_empty() && n.to_lowercase().contains(&want)).map(|(_, d)| d)
        .ok_or_else(|| Error::new(E_FAIL, "audio device not found"))
}

fn default_output() -> Result<IMMDevice> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        en.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

fn id(d: &IMMDevice) -> String {
    unsafe {
        let Ok(p) = d.GetId() else { return String::new() };
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn play() -> Result<()> {
    let generation = AUDIO_GEN.load(Relaxed);
    let set = settings::get();
    unsafe {
        // Auto input: "USB3 Video" belongs with "... (USB3 Digital Audio)"
        let input = if set.audio_in.is_empty() {
            let card = LIVE.lock().unwrap().device.split(' ').next().unwrap_or("").to_string();
            find(eCapture, &card)?
        } else { find(eCapture, &set.audio_in)? };
        let output = if set.audio_out.is_empty() { default_output()? } else { find(eRender, &set.audio_out)? };
        let out: IAudioClient3 = output.Activate(CLSCTX_ALL, None)?;

        // Output: the smallest period the driver allows (often 3 ms instead of 10).
        let fmt = out.GetMixFormat()?; // shared-mode mix format is always 32-bit float
        let (rate, ch) = ((*fmt).nSamplesPerSec, (*fmt).nChannels as usize);
        let (mut def, mut step, mut min, mut max) = (0, 0, 0, 0);
        let mut res = out.GetSharedModeEnginePeriod(fmt, &mut def, &mut step, &mut min, &mut max);
        if res.is_ok() { res = out.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, min, fmt, None); }
        if res.is_err() {
            min = rate / 100;
            res = out.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, fmt, None);
        }
        CoTaskMemFree(Some(fmt as _));
        res?;
        let event = Owned::new(CreateEventW(None, false, false, None)?);
        out.SetEventHandle(*event)?;
        let render: IAudioRenderClient = out.GetService()?;
        let fill_to = out.GetBufferSize()?.min(min * 2);

        // Input: whatever the card sends, delivered as stereo float at the output's rate.
        let inp: IAudioClient = input.Activate(CLSCTX_ALL, None)?;
        inp.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000, 0, &WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16, nChannels: 2, nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0,
            }, None)?;
        let cap: IAudioCaptureClient = inp.GetService()?;

        let mut drift = Drift::new(rate as usize * set.sliders[AUDIO_MS] as usize / 1000);
        inp.Start()?;
        out.Start()?;
        while AUDIO_GEN.load(Relaxed) == generation {
            if WaitForSingleObject(*event, 1000) != WAIT_OBJECT_0 {
                return Err(Error::new(E_FAIL, "audio output stalled"));
            }
            while cap.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    drift.q.extend((0..n).map(|_| [0.0; 2]));
                } else {
                    drift.q.extend(std::slice::from_raw_parts(p as *const [f32; 2], n as usize));
                }
                cap.ReleaseBuffer(n)?;
            }
            let pad = out.GetCurrentPadding()?;
            let n = fill_to.saturating_sub(pad);
            if n > 0 {
                let buf = std::slice::from_raw_parts_mut(render.GetBuffer(n)? as *mut f32, n as usize * ch);
                let set = settings::get();
                drift.target = rate as usize * set.sliders[AUDIO_MS] as usize / 1000;
                if drift.fill(buf, ch) { GAPS.fetch_add(1, Relaxed); }
                let gain = if set.mute { 0.0 } else { (set.sliders[VOLUME] as f32 / 100.0).powi(2) }; // ear-friendly curve
                buf.iter_mut().for_each(|x| *x *= gain);
                render.ReleaseBuffer(n, 0)?;
            }
            BUFFERED_MS.store(((drift.avg + fill_to as f64) * 1000.0 / rate as f64) as u32, Relaxed);
        }
    }
    Ok(())
}

/// Follows the Windows default output. On its own thread: the query can take longer than an audio period.
pub fn watch_default() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let now = || default_output().map(|d| id(&d)).unwrap_or_default();
    let mut last = now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let cur = now();
        if cur != last {
            last = cur;
            if settings::get().audio_out.is_empty() { AUDIO_GEN.fetch_add(1, Relaxed); }
        }
    }
}

/// Reopens after a settings change, or after unplugging the card or the speakers.
pub fn run() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0);
    }
    loop {
        if play().is_err() {
            BUFFERED_MS.store(u32::MAX, Relaxed);
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 10 simulated minutes, card clock 0.1% fast and slow: no gaps, buffer stays near target.
    #[test]
    fn drift_is_absorbed() {
        for per_packet in [480.48, 479.52] {
            let (mut d, mut owed, mut gaps) = (Drift::new(720), 0.0, 0);
            let mut out = [0f32; 160 * 2];
            for i in 0..180_000 {
                if i % 3 == 0 {
                    owed += per_packet;
                    d.q.extend((0..owed as usize).map(|_| [0.5; 2]));
                    owed = f64::fract(owed);
                }
                gaps += d.fill(&mut out, 2) as u32;
                assert!(d.q.len() < 1600, "delay grew to {}", d.q.len());
            }
            assert_eq!(gaps, 0);
            assert_eq!(out[0], 0.5);
        }
    }

    /// Packets that often arrive one whole period late: a few gaps while learning, then none.
    #[test]
    fn learns_a_deep_enough_buffer() {
        let (mut d, mut late, mut gaps, mut rng) = (Drift::new(480), 0, [0, 0], 1u32);
        let mut out = [0f32; 480 * 2];
        for i in 0..60_000 {
            d.q.extend(vec![[0.5; 2]; late]);
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            late = if rng >> 30 == 0 { 480 } else { 0 };
            d.q.extend(vec![[0.5; 2]; 480 - late]);
            gaps[(i >= 6000) as usize] += d.fill(&mut out, 2) as u32;
        }
        assert!(gaps[0] < 20 && gaps[1] == 0, "{gaps:?}");
    }
}
