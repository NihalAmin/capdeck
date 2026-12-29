//! Screenshots: the picture as shown, without the overlay or black bars, saved as a PNG in Pictures.
use crate::ui;
use std::{path::{Path, PathBuf}, sync::atomic::AtomicBool};
use windows::{
    Win32::{
        Foundation::{E_FAIL, GENERIC_WRITE},
        Graphics::Imaging::*,
        System::{Com::*, SystemInformation::GetLocalTime},
        UI::Shell::{FOLDERID_Pictures, KF_FLAG_CREATE, SHGetKnownFolderPath},
    },
    core::*,
};

/// Set by the key or menu; the video thread takes the picture with its next frame.
pub static WANTED: AtomicBool = AtomicBool::new(false);

fn new_path() -> Result<PathBuf> {
    unsafe {
        let dir = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_CREATE, None)?;
        let name = dir.to_string();
        CoTaskMemFree(Some(dir.0 as _));
        let t = GetLocalTime();
        Ok(PathBuf::from(name?).join(format!("CapDeck {}-{:02}-{:02} {:02}-{:02}-{:02}-{:03}.png",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds)))
    }
}

/// Needs COM on the calling thread.
fn write_png(path: &Path, bgra: &[[u8; 4]], (w, h): (u32, u32)) -> Result<()> {
    let bgr: Vec<u8> = bgra.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let file = wic.CreateStream()?;
        file.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
        let png = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        png.Initialize(&file, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        png.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        frame.SetPixelFormat(&mut GUID_WICPixelFormat24bppBGR.clone())?;
        frame.WritePixels(h, w * 3, &bgr)?;
        frame.Commit()?;
        png.Commit()
    }
}

/// Saves in the background, as packing a PNG takes longer than a frame, then says how it went.
pub fn save(picture: Result<Vec<[u8; 4]>>, size: (u32, u32)) {
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let saved = picture.and_then(|px| {
            let path = new_path()?;
            write_png(&path, &px, size).inspect_err(|_| { let _ = std::fs::remove_file(&path); })
        });
        ui::notify(match saved {
            Ok(()) => "Saved to Pictures".into(),
            Err(e) => format!("Screenshot not saved: {}", e.message()),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GENERIC_READ;

    #[test]
    fn png_reads_back_the_same() {
        // An odd width, so rows are not a multiple of 4 bytes
        let (w, h) = (5u32, 3u32);
        let px: Vec<[u8; 4]> = (0..w * h).map(|i| [i as u8, 100 + i as u8, 255 - i as u8, 255]).collect();
        let path = std::env::temp_dir().join(format!("capdeck-test-{}.png", std::process::id()));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            write_png(&path, &px, (w, h)).unwrap();
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            let png = wic.CreateDecoderFromFilename(&HSTRING::from(path.as_path()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad).unwrap();
            let frame = png.GetFrame(0).unwrap();
            let (mut gw, mut gh) = (0, 0);
            frame.GetSize(&mut gw, &mut gh).unwrap();
            assert_eq!((gw, gh), (w, h));
            assert_eq!(frame.GetPixelFormat().unwrap(), GUID_WICPixelFormat24bppBGR);
            let mut got = vec![0u8; (w * h * 3) as usize];
            frame.CopyPixels(std::ptr::null(), w * 3, &mut got).unwrap();
            assert_eq!(got, px.iter().flat_map(|p| p[..3].to_vec()).collect::<Vec<_>>());
        }
        std::fs::remove_file(&path).unwrap();
    }
}
