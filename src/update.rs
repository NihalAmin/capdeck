//! One-click updates from GitHub releases. Uses the curl and tar that come with Windows 10 and later.
//! A release must have the tag vX.Y.Z and the asset CapDeck-X.Y.Z-windows-x64.zip.
use crate::*;
use std::{fs, io, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command, time::Duration};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

const REPO: &str = "NihalAmin/capdeck";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Posted to the main window when the menu bar has to show or drop "Update available".
pub const WM_UPDATE: u32 = WM_APP + 1;

type Res<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Release { pub version: String, sha256: String }

#[derive(Clone)]
pub enum State { Idle, Busy(&'static str), Latest, Found(Release), Failed(String) }
static STATE: Mutex<State> = Mutex::new(State::Idle);

pub fn state() -> State { STATE.lock().unwrap().clone() }
fn set(hwnd: isize, s: State) {
    *STATE.lock().unwrap() = s;
    unsafe { let _ = PostMessageW(HWND(hwnd as _), WM_UPDATE, None, None); }
}

/// "1.2.3" -> numbers that compare in the right order. Also keeps anything odd out of file names and links.
fn numbers(v: &str) -> Option<[u32; 3]> {
    let n: Vec<u32> = v.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    n.try_into().ok()
}
fn asset(version: &str) -> String { format!("CapDeck-{version}-windows-x64.zip") }

/// The first `"key": "value"` in some JSON. Quotes inside JSON text are escaped, so release notes can't fake one.
fn field<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let rest = json.split_once(&format!("\"{key}\""))?.1.trim_start().strip_prefix(':')?.trim_start();
    rest.strip_prefix('"')?.split('"').next()
}

/// The release GitHub describes, if it is newer than `current`.
fn newer(json: &str, current: &str) -> Res<Option<Release>> {
    let version = field(json, "tag_name").and_then(|t| t.strip_prefix('v')).ok_or("GitHub sent an unexpected answer")?;
    if numbers(version).ok_or("unknown version number")? <= numbers(current).unwrap_or_default() { return Ok(None); }
    let ours = json.split_once(&format!("\"{}\"", asset(version))).ok_or("the release has no download yet")?.1;
    let sha256 = field(ours, "digest").and_then(|d| d.strip_prefix("sha256:")).filter(|d| d.len() == 64).ok_or("the download has no checksum")?;
    Ok(Some(Release { version: version.into(), sha256: sha256.to_lowercase() }))
}

/// Runs a tool from System32, by full path so nothing next to CapDeck can take its place.
fn tool(name: &str, args: &[&std::ffi::OsStr]) -> Res<Vec<u8>> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let out = Command::new(format!("{root}\\System32\\{name}")).args(args)
        .creation_flags(CREATE_NO_WINDOW.0).output().map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() { return Ok(out.stdout); }
    Err(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("failed").trim().to_string())
}
fn curl(url: &str, seconds: &str, extra: &[&std::ffi::OsStr]) -> Res<Vec<u8>> {
    let mut args: Vec<_> = ["-q", "-fsSL", "--proto", "=https", "--max-filesize", "50000000", "--max-time", seconds].map(|a| a.as_ref()).to_vec();
    args.extend(extra);
    args.push(url.as_ref());
    tool("curl.exe", &args)
}

fn sha256(data: &[u8]) -> String {
    let mut h = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut h) };
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// Looks for a newer release in the background.
pub fn check(hwnd: HWND) {
    let h = hwnd.0 as isize;
    set(h, State::Busy("Checking for updates..."));
    std::thread::spawn(move || {
        let found = curl(&format!("https://api.github.com/repos/{REPO}/releases/latest"), "20", &[])
            .and_then(|json| newer(&String::from_utf8_lossy(&json), VERSION));
        set(h, match found { Ok(Some(r)) => State::Found(r), Ok(None) => State::Latest, Err(e) => State::Failed(format!("Update check failed: {e}")) });
    });
}

pub fn open_notes(r: &Release) {
    let _ = Command::new("explorer.exe").arg(format!("https://github.com/{REPO}/releases/tag/v{}", r.version)).spawn();
}

fn backup(exe: &Path) -> PathBuf { exe.with_extension("old.exe") }

/// Windows lets a running program be renamed, just not overwritten.
fn swap(exe: &Path, new: &Path) -> io::Result<()> {
    fs::rename(exe, backup(exe))?;
    fs::rename(new, exe).inspect_err(|_| { let _ = fs::rename(backup(exe), exe); })
}

fn download(r: &Release, dir: &Path) -> Res<()> {
    let zip = dir.join("update.zip");
    let url = format!("https://github.com/{REPO}/releases/download/v{}/{}", r.version, asset(&r.version));
    curl(&url, "300", &["-o".as_ref(), zip.as_os_str()])?;
    if sha256(&fs::read(&zip).map_err(|e| e.to_string())?) != r.sha256 { return Err("the download is damaged, try again".into()); }
    tool("tar.exe", &["-xf".as_ref(), zip.as_os_str(), "-C".as_ref(), dir.as_os_str()])?;
    Ok(())
}

fn install_in(exe: &Path, r: &Release, dir: &Path) -> Res<()> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir(dir).map_err(|e| format!("can't write to CapDeck's folder: {e}"))?;
    download(r, dir)?;
    let new = dir.join("CapDeck");
    swap(exe, &new.join("capdeck.exe")).map_err(|e| e.to_string())?;
    // Only close this version once the new one has proved that it runs.
    let started = Command::new(exe).args(std::env::args_os().skip(1)).spawn().is_ok_and(|mut c| {
        std::thread::sleep(Duration::from_secs(2));
        matches!(c.try_wait(), Ok(None))
    });
    if !started {
        fs::rename(backup(exe), exe).map_err(|e| format!("rename capdeck.old.exe back by hand: {e}"))?;
        return Err("the new version didn't start, so the old one was kept".into());
    }
    for f in ["LICENSE.txt", "THIRD-PARTY-NOTICES.md"] { let _ = fs::rename(new.join(f), exe.with_file_name(f)); }
    Ok(())
}

/// Downloads, checks and swaps in the new version, then restarts. Settings live in their own file and stay.
pub fn install(hwnd: HWND, r: Release) {
    let h = hwnd.0 as isize;
    set(h, State::Busy("Installing the update..."));
    std::thread::spawn(move || {
        let done = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| {
            let dir = exe.with_file_name("capdeck-update");
            let done = install_in(&exe, &r, &dir);
            let _ = fs::remove_dir_all(&dir);
            done
        });
        match done { Ok(()) => std::process::exit(0), Err(e) => set(h, State::Failed(format!("Update failed: {e}"))) }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const SUM: &str = "59907decdafd3ba48fdfcb288f8de9c8de526a5b3efb22f89c264e27421be5f3";

    #[test]
    fn only_a_newer_complete_release_is_offered() {
        let json = |tag: &str, digest: &str| format!(r#"{{"tag_name": "{tag}", "body": "\"tag_name\": \"v9.9.9\"", "assets":[
            {{"name":"other.zip","digest":"sha256:00"}}, {{"name":"CapDeck-0.10.0-windows-x64.zip","digest": {digest}}}]}}"#);
        let good = json("v0.10.0", &format!("\"sha256:{SUM}\""));
        assert_eq!(newer(&good, "0.9.9"), Ok(Some(Release { version: "0.10.0".into(), sha256: SUM.into() })));
        assert_eq!(newer(&good, "0.10.0"), Ok(None));
        assert_eq!(newer(&good, "1.0.0"), Ok(None));
        for bad in [json("v0.10.0", "null"), json("v0.11.0", "\"\""), json("v0.10.0/../x", "\"\""), "{}".into(), "".into()] {
            assert!(newer(&bad, "0.1.0").is_err(), "{bad}");
        }
    }
    #[test]
    fn sha256_is_right() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
    #[test]
    fn swap_keeps_a_backup_and_undoes_a_failure() {
        let d = std::env::temp_dir().join(format!("capdeck-swap-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (exe, new) = (d.join("capdeck.exe"), d.join("new.exe"));
        fs::write(&exe, "1").unwrap();
        assert!(swap(&exe, &new).is_err()); // nothing to install
        assert_eq!(fs::read_to_string(&exe).unwrap(), "1");
        fs::write(&new, "2").unwrap();
        swap(&exe, &new).unwrap();
        assert_eq!((fs::read_to_string(&exe).unwrap(), fs::read_to_string(backup(&exe)).unwrap()), ("2".into(), "1".into()));
        fs::remove_dir_all(&d).unwrap();
    }
}
