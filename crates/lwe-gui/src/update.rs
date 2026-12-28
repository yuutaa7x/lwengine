//! Background update checking and installer download (ADR-0013).
//!
//! Network I/O happens only on a worker thread, never on the UI thread (INV-5),
//! and only after the user opts in through `[updates] enabled = true` (NFR-9).
//! Release metadata and assets come from HTTPS; the setup executable is
//! verified against the release's `SHA256SUMS.txt` before it is launched.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};

use lwe_core::VERSION;
use lwe_core::config::UpdateChannel;
use lwe_core::update::{Release, expected_sha256, is_newer_version, parse_releases, pick_release};
use sha2::{Digest, Sha256};

const RELEASES_URL: &str = "https://api.github.com/repos/yuutaa7x/lwengine/releases?per_page=30";

/// Result of one update check.
pub struct CheckOutcome {
    pub release: Release,
    pub newer: bool,
}

/// Messages sent from the update worker to the UI thread.
pub enum UpdateMessage {
    Checked(Result<CheckOutcome, String>),
    Installed(Result<String, String>),
}

/// Start an update check on a worker thread.
pub fn spawn_check(channel: UpdateChannel) -> Receiver<UpdateMessage> {
    let (tx, rx) = mpsc::channel();
    thread_spawn("lwe-gui-update-check", move || {
        let _ = tx.send(UpdateMessage::Checked(check(channel)));
    });
    rx
}

/// Download, verify, and launch the setup executable for `release`.
pub fn spawn_install(release: Release) -> Receiver<UpdateMessage> {
    let (tx, rx) = mpsc::channel();
    thread_spawn("lwe-gui-update-install", move || {
        let _ = tx.send(UpdateMessage::Installed(install(&release)));
    });
    rx
}

fn thread_spawn<F>(name: &str, work: F)
where
    F: FnOnce() + Send + 'static,
{
    if let Err(error) = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
    {
        // The receiver is immediately disconnected; callers report it as a
        // failed worker rather than hanging.
        let _ = error;
    }
}

fn check(channel: UpdateChannel) -> Result<CheckOutcome, String> {
    let json = curl_stdout(&[RELEASES_URL.to_owned()])?;
    let text =
        String::from_utf8(json).map_err(|error| format!("release list is not UTF-8: {error}"))?;
    let releases = parse_releases(&text)?;
    let release = pick_release(&releases, channel)
        .cloned()
        .ok_or_else(|| "no matching releases published yet".to_owned())?;
    let newer = is_newer_version(VERSION, &release.tag_name);
    Ok(CheckOutcome { release, newer })
}

fn install(release: &Release) -> Result<String, String> {
    if !cfg!(windows) {
        return Err("installing updates is only supported on Windows".to_owned());
    }
    let setup = release
        .setup_asset()
        .ok_or_else(|| format!("release {} has no setup executable", release.tag_name))?;
    let sums = release
        .sums_asset()
        .ok_or_else(|| format!("release {} has no SHA256SUMS.txt", release.tag_name))?;
    let file_name = safe_file_name(&setup.name)
        .ok_or_else(|| format!("unsupported installer file name `{}`", setup.name))?;

    let dir = std::env::temp_dir().join("lwengine-update");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let installer_path = dir.join(file_name);
    let _ = std::fs::remove_file(&installer_path);

    let sums_bytes = curl_stdout(std::slice::from_ref(&sums.browser_download_url))?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let expected = expected_sha256(&sums_text, &setup.name)
        .ok_or_else(|| format!("SHA256SUMS.txt has no entry for {}", setup.name))?;

    curl_download(&setup.browser_download_url, &installer_path)?;
    let actual = sha256_file(&installer_path)?;
    if !actual.eq_ignore_ascii_case(&expected) {
        let _ = std::fs::remove_file(&installer_path);
        return Err(format!(
            "checksum mismatch for {} (expected {expected}, got {actual})",
            setup.name
        ));
    }

    let mut command = Command::new(&installer_path);
    command.args([
        "/SILENT",
        "/CLOSEAPPLICATIONS",
        "/RESTARTAPPLICATIONS",
        "/NORESTART",
    ]);
    command.stdin(Stdio::null()).spawn().map_err(|error| {
        format!(
            "cannot start installer {}: {error}",
            installer_path.display()
        )
    })?;
    Ok(release.tag_name.clone())
}

/// Only allow a plain file name for a downloaded asset, never a path.
fn safe_file_name(name: &str) -> Option<&str> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !name.starts_with('.');
    valid.then_some(name)
}

fn curl_stdout(urls: &[String]) -> Result<Vec<u8>, String> {
    let mut args = vec![
        "-fsSL".to_owned(),
        "--max-time".to_owned(),
        "30".to_owned(),
        "-H".to_owned(),
        format!("User-Agent: LWEngine/{VERSION}"),
    ];
    args.extend(urls.iter().cloned());
    let output = curl_command(&args)
        .output()
        .map_err(|error| format!("cannot run curl: {error} (install curl or use Windows 10+)"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "download failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(output.stdout)
}

fn curl_download(url: &str, destination: &Path) -> Result<(), String> {
    let args = vec![
        "-fsSL".to_owned(),
        "--retry".to_owned(),
        "2".to_owned(),
        "--max-time".to_owned(),
        "300".to_owned(),
        "-o".to_owned(),
        destination.to_string_lossy().into_owned(),
        url.to_owned(),
    ];
    let output = curl_command(&args)
        .output()
        .map_err(|error| format!("cannot run curl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "download failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn curl_command(args: &[String]) -> Command {
    let mut command = Command::new("curl");
    command.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Keep the GUI app console-less while curl runs.
        command.creation_flags(0x0800_0000);
    }
    command
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut text = String::with_capacity(64);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_known_sha256_vector() {
        let path = std::env::temp_dir().join(format!("lwe-gui-sha-{}.txt", std::process::id()));
        std::fs::write(&path, b"abc").expect("write temp file");
        let hash = sha256_file(&path).expect("hash file");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_paths_as_asset_file_names() {
        assert_eq!(safe_file_name("setup.exe"), Some("setup.exe"));
        assert!(safe_file_name("../setup.exe").is_none());
        assert!(safe_file_name("dir/setup.exe").is_none());
        assert!(safe_file_name(".hidden").is_none());
    }
}
