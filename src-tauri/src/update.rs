//! In-app updates from GitHub Releases: check the latest release, and on Windows download the same
//! kind of installer SkyPort was installed with, check it against the release's SHA256SUMS.txt,
//! install it silently and start SkyPort again.
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REPO: &str = "ks-rdz-07/app.skyport.desktop";
pub const RELEASES_URL: &str = "https://github.com/ks-rdz-07/app.skyport.desktop/releases/latest";

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    /// False where SkyPort can't install by itself (macOS, Linux, MSI installs): open the release page instead.
    pub can_install: bool,
}

fn hidden(program: &str) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    c
}

/// curl ships with Windows 10+, macOS and Linux; no HTTP stack in the app.
fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = hidden("curl")
        .args(["-fsSL", "--max-time", "600", "-H", "User-Agent: SkyPort", "-H", "Accept: application/vnd.github+json"])
        .args(args)
        .output()
        .map_err(|_| "Couldn't check for updates on this PC.".to_string())?;
    if !out.status.success() {
        return Err("Couldn't reach GitHub to check for updates. Check your internet connection.".into());
    }
    Ok(out.stdout)
}

fn latest_release() -> Result<Value, String> {
    serde_json::from_slice(&curl(&[&format!("https://api.github.com/repos/{REPO}/releases/latest")])?).map_err(|_| "GitHub sent an unexpected answer.".into())
}

/// "v1.2.3" or "1.2.3" -> (1, 2, 3). Anything else -> None (never offered).
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

#[derive(PartialEq, Debug)]
enum Kind {
    Nsis,
    Inno,
}

/// How this copy was installed, from the uninstaller next to the exe.
fn install_kind(exe_dir: &Path) -> Option<Kind> {
    if exe_dir.join("unins000.exe").exists() {
        Some(Kind::Inno)
    } else if exe_dir.join("uninstall.exe").exists() {
        Some(Kind::Nsis)
    } else {
        None
    }
}

fn asset_suffix(k: &Kind) -> &'static str {
    match k {
        Kind::Nsis => "_x64-setup.exe",
        Kind::Inno => "_x64-inno-setup.exe",
    }
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

pub fn check(current: &str) -> Result<UpdateInfo, String> {
    let latest = latest_release()?["tag_name"].as_str().map(str::to_string);
    let available = matches!((latest.as_deref().and_then(parse_version), parse_version(current)), (Some(l), Some(c)) if l > c);
    let can_install = cfg!(windows) && exe_dir().and_then(|d| install_kind(&d)).is_some();
    Ok(UpdateInfo { current: current.into(), latest, available, can_install })
}

/// The line for `name` in a SHA256SUMS.txt ("<hex>  <name>" or "<hex> *<name>").
pub fn expected_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

fn sha256_hex(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| e.to_string())?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Downloads and checks the installer; returns the path to run. Does not stop anything yet.
pub fn download() -> Result<(PathBuf, &'static [&'static str]), String> {
    let dir = exe_dir().ok_or("Couldn't find where SkyPort is installed.")?;
    let kind = install_kind(&dir).ok_or("This copy of SkyPort can't update itself. Download the new version from the release page.")?;
    let rel = latest_release()?;
    let assets = rel["assets"].as_array().cloned().unwrap_or_default();
    let url_of = |pred: &dyn Fn(&str) -> bool| assets.iter().find(|a| a["name"].as_str().is_some_and(pred)).and_then(|a| Some((a["name"].as_str()?.to_string(), a["browser_download_url"].as_str()?.to_string())));
    let (name, url) = url_of(&|n| n.ends_with(asset_suffix(&kind))).ok_or("The new release has no installer for this PC yet.")?;
    let (_, sums_url) = url_of(&|n| n == "SHA256SUMS.txt").ok_or("The new release has no checksums, so it can't be verified.")?;
    let want = expected_sum(&String::from_utf8_lossy(&curl(&[&sums_url])?), &name).ok_or("The new installer isn't listed in the release checksums.")?;

    let tmp = std::env::temp_dir().join("skyport-update");
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let file = tmp.join(&name);
    curl(&["-o", &file.display().to_string(), &url])?;
    if sha256_hex(&file)? != want {
        let _ = std::fs::remove_file(&file);
        return Err("The downloaded installer didn't match its checksum, so it wasn't installed. Try again later.".into());
    }
    let args: &'static [&'static str] = match kind {
        Kind::Nsis => &["/S"],
        Kind::Inno => &["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/CLOSEAPPLICATIONS"],
    };
    Ok((file, args))
}

/// Runs the installer once SkyPort has exited, then starts SkyPort again. Paths go through the
/// environment so no quoting can break the command.
pub fn launch_installer(file: &Path, args: &[&str]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let script = "Start-Sleep -Seconds 2; Start-Process -Wait -FilePath $env:SP_INSTALLER -ArgumentList $env:SP_ARGS; Start-Process -FilePath $env:SP_EXE";
    hidden("powershell")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .env("SP_INSTALLER", file)
        .env("SP_ARGS", args.join(" "))
        .env("SP_EXE", exe)
        .stdout(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "Couldn't start the installer.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_and_reject_odd_tags() {
        assert_eq!(parse_version("v0.1.10"), Some((0, 1, 10)));
        assert!(parse_version("v0.2.0").unwrap() > parse_version("0.1.10").unwrap());
        assert_eq!(parse_version("v0.2.0-beta.1"), None);
        assert_eq!(parse_version("0.2"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
    }

    #[test]
    fn checksum_line_is_found_by_exact_name() {
        let sums = "AB12  SkyPort_0.2.0_x64-setup.exe\ncd34 *SkyPort_0.2.0_x64-inno-setup.exe\n";
        assert_eq!(expected_sum(sums, "SkyPort_0.2.0_x64-setup.exe").as_deref(), Some("ab12"));
        assert_eq!(expected_sum(sums, "SkyPort_0.2.0_x64-inno-setup.exe").as_deref(), Some("cd34"));
        assert_eq!(expected_sum(sums, "setup.exe"), None);
    }

    #[test]
    fn installer_kind_comes_from_the_uninstaller() {
        let d = std::env::temp_dir().join(format!("sp-kind-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(install_kind(&d), None);
        std::fs::write(d.join("uninstall.exe"), b"").unwrap();
        assert_eq!(install_kind(&d), Some(Kind::Nsis));
        std::fs::write(d.join("unins000.exe"), b"").unwrap();
        assert_eq!(install_kind(&d), Some(Kind::Inno));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
