use std::{path::PathBuf, sync::{LazyLock, Mutex, atomic::{AtomicU32, Ordering::Relaxed}}};

pub struct Slider { pub key: &'static str, pub label: &'static str, pub min: i32, pub max: i32, pub default: i32 }
const fn sl(key: &'static str, label: &'static str, min: i32, max: i32, default: i32) -> Slider {
    Slider { key, label, min, max, default }
}
pub const SHARPEN: usize = 0;
pub const DEBAND: usize = 1;
pub const BRIGHTNESS: usize = 2;
pub const CONTRAST: usize = 3;
pub const GAMMA: usize = 4;
pub const SATURATION: usize = 5;
pub const VOLUME: usize = 6;
pub const AUDIO_MS: usize = 7;
pub const SLIDERS: [Slider; 8] = [
    sl("sharpen", "Sharpening", 0, 100, 50),
    sl("deband", "Debanding", 0, 10, 3),
    sl("brightness", "Brightness", -50, 50, 0),
    sl("contrast", "Contrast %", 50, 150, 100),
    sl("gamma", "Gamma %", 50, 200, 100),
    sl("saturation", "Saturation %", 0, 200, 100),
    sl("volume", "Volume %", 0, 100, 100),
    // Both ends work in ~10 ms packets, so it takes two of them to survive one arriving late.
    sl("audio_ms", "Audio buffer ms", 8, 100, 22),
];

/// Empty string / zero always means "auto".
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub device: String, pub audio_in: String, pub audio_out: String,
    pub width: u32, pub height: u32, pub fps: u32,
    pub format: u32, // 1 raw, 2 MJPEG
    pub matrix: u32, // 1 BT.601, 2 BT.709
    pub range: u32,  // 1 limited, 2 full
    pub upscaler: u32, // 0 plain, 1 FSR, 2 FSRCNNX
    pub tearing: bool, pub mute: bool, pub stats: bool, pub overlay: bool, pub match_hz: bool,
    pub native: bool, // run the upscaler even when the picture is not enlarged
    pub updates: bool, // look for a new version at startup
    pub sliders: [i32; 8],
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            device: String::new(), audio_in: String::new(), audio_out: String::new(),
            width: 0, height: 0, fps: 0, format: 0, matrix: 0, range: 0,
            upscaler: 1, tearing: false, mute: false, stats: true, overlay: false, match_hz: true, native: false, updates: true, sliders: SLIDERS.map(|s| s.default),
        }
    }
}

impl Settings {
    fn to_text(&self) -> String {
        let mut t = format!(
            "device={}\naudio_in={}\naudio_out={}\nwidth={}\nheight={}\nfps={}\nformat={}\nmatrix={}\nrange={}\nupscaler={}\ntearing={}\nmute={}\nstats={}\noverlay={}\nmatch_hz={}\nnative={}\nupdates={}\n",
            self.device, self.audio_in, self.audio_out, self.width, self.height, self.fps, self.format, self.matrix, self.range,
            self.upscaler, self.tearing, self.mute, self.stats, self.overlay, self.match_hz, self.native, self.updates);
        for (s, v) in SLIDERS.iter().zip(self.sliders) { t += &format!("{}={v}\n", s.key); }
        t
    }
    /// Unknown keys and bad values fall back to the default.
    fn from_text(text: &str) -> Self {
        let mut s = Settings::default();
        fn set<T: std::str::FromStr>(to: &mut T, v: &str) { if let Ok(v) = v.parse() { *to = v; } }
        for (k, v) in text.lines().filter_map(|l| l.trim_end().split_once('=')) {
            match k {
                "device" => set(&mut s.device, v), "audio_in" => set(&mut s.audio_in, v), "audio_out" => set(&mut s.audio_out, v),
                "width" => set(&mut s.width, v), "height" => set(&mut s.height, v), "fps" => set(&mut s.fps, v),
                "format" => set(&mut s.format, v), "matrix" => set(&mut s.matrix, v), "range" => set(&mut s.range, v),
                "fsr" if v == "false" => s.upscaler = 0, // older settings files
                "upscaler" => set(&mut s.upscaler, v), "tearing" => set(&mut s.tearing, v),
                "mute" => set(&mut s.mute, v), "stats" => set(&mut s.stats, v), "overlay" => set(&mut s.overlay, v), "match_hz" => set(&mut s.match_hz, v), "native" => set(&mut s.native, v), "updates" => set(&mut s.updates, v),
                _ => if let Some(i) = SLIDERS.iter().position(|d| d.key == k) {
                    set(&mut s.sliders[i], v);
                    s.sliders[i] = s.sliders[i].clamp(SLIDERS[i].min, SLIDERS[i].max);
                }
            }
        }
        s
    }
}

fn path() -> PathBuf { std::env::current_exe().unwrap_or_default().with_file_name("capdeck.ini") }

static CURRENT: LazyLock<Mutex<Settings>> =
    LazyLock::new(|| Mutex::new(Settings::from_text(&std::fs::read_to_string(path()).unwrap_or_default())));

/// Bumped when the video / audio stream has to be reopened.
pub static VIDEO_GEN: AtomicU32 = AtomicU32::new(0);
pub static AUDIO_GEN: AtomicU32 = AtomicU32::new(0);

pub fn get() -> Settings { CURRENT.lock().unwrap().clone() }

/// Applies a change live, without saving it.
pub fn preview(f: impl FnOnce(&mut Settings)) {
    let mut cur = CURRENT.lock().unwrap();
    let old = cur.clone();
    f(&mut cur);
    let video = |s: &Settings| (s.device.clone(), s.width, s.height, s.fps, s.format);
    if video(&old) != video(&cur) { VIDEO_GEN.fetch_add(1, Relaxed); }
    if (&old.audio_in, &old.audio_out) != (&cur.audio_in, &cur.audio_out) { AUDIO_GEN.fetch_add(1, Relaxed); }
}
pub fn save() { let _ = std::fs::write(path(), get().to_text()); }
pub fn update(f: impl FnOnce(&mut Settings)) { preview(f); save(); }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn survives_save_load_and_garbage() {
        let mut s = Settings { device: "A=B & C".into(), width: 1280, height: 720, upscaler: 2, overlay: true, match_hz: false, native: true, updates: false, ..Default::default() };
        s.sliders[BRIGHTNESS] = -20;
        assert_eq!(Settings::from_text(&s.to_text()), s);
        let g = Settings::from_text("fps=banana\nvolume=9999\nnonsense\nwhat=1\r\nstats=false\r\nfsr=false");
        assert_eq!((g.fps, g.sliders[VOLUME], g.stats, g.upscaler), (0, 100, false, 0));
    }
}
