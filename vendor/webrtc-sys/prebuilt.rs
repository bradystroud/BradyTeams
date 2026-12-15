//! Downloads the prebuilt libwebrtc and checks it before anything reads it.
//!
//! The archive holds the library the app links and the headers its C++ is compiled against,
//! so whoever can replace it on the release page or on the way decides what runs in the app.
//! `webrtc_sys_build::download_webrtc` unpacks whatever the URL answers. This module takes the
//! same archive from the same place and unpacks it only when its SHA-256 is the pinned one.

use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, process};

use sha2::{Digest, Sha256};

/// What every download URL starts with; the rest is `<tag>/<archive>`, the key of [`ARCHIVES`].
const RELEASES: &str = "https://github.com/livekit/rust-sdks/releases/download/";

/// SHA-256 of each archive the app is built from, by `<tag>/<archive>`. The tag is in the key:
/// a `webrtc-sys-build` with another `WEBRTC_TAG` finds no entry and the build stops until the
/// new archives are pinned here.
///
/// To pin a new tag, download each archive and run `shasum -a 256` on it. The release's asset
/// list (`gh api repos/livekit/rust-sdks/releases/tags/<tag>`) shows the same digests.
const ARCHIVES: &[(&str, &str)] = &[
    (
        "webrtc-89d790b/webrtc-linux-arm64-release.zip",
        "f716b10eade18dd11b03b9f93b50cee2ca2eec73b975a63f2ae9ea2a35706420",
    ),
    (
        "webrtc-89d790b/webrtc-linux-x64-release.zip",
        "b167adad5291cea0e4d66a0454d9d52d2ad714e6b0ed70f4410317d3ebde70c5",
    ),
    (
        "webrtc-89d790b/webrtc-mac-arm64-release.zip",
        "9f25fea48588deac18d68e120d18b33af7ef10f921f74b7c57f66b642262c348",
    ),
    (
        "webrtc-89d790b/webrtc-mac-x64-release.zip",
        "04eea79951eaefc1054099464f949f6dcfab9bc7460c16004811abc4f9ec15d4",
    ),
    (
        "webrtc-89d790b/webrtc-win-arm64-release.zip",
        "b07a3a23fc7f98a7335e0f2334767fa4f0ed1c505e120c9b28ce114fb6fe12f4",
    ),
    (
        "webrtc-89d790b/webrtc-win-x64-release.zip",
        "5c2349c960bae4f06f71c102f58552d0d09c912a142811acfcadfb7c883cbf58",
    ),
];

const ATTEMPTS: u32 = 3;
const RETRY_WAIT: Duration = Duration::from_secs(5);

type Outcome<T> = Result<T, Box<dyn Error>>;

/// Downloads the archive for the target, checks it and unpacks it to `webrtc_dir`.
pub fn download(webrtc_dir: &Path) -> Outcome<()> {
    let url = webrtc_sys_build::download_url();
    let expected = pinned_digest(&url)?;
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let archive_path = out_dir.join("webrtc.zip");
    let mut archive = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&archive_path)?;
    fetch(&url, &mut archive)?;
    archive.seek(SeekFrom::Start(0))?;
    let found = digest(&mut archive)?;
    if found != expected {
        drop(archive);
        let _ = fs::remove_file(&archive_path);
        return Err(format!(
            "{url} has SHA-256 {found}, pinned is {expected}. Nothing was unpacked."
        )
        .into());
    }
    archive.seek(SeekFrom::Start(0))?;
    unpack(archive, webrtc_dir)?;
    fs::remove_file(&archive_path)?;
    Ok(())
}

fn pinned_digest(url: &str) -> Outcome<&'static str> {
    let name = url
        .strip_prefix(RELEASES)
        .ok_or_else(|| format!("{url} is not a libwebrtc release archive"))?;
    ARCHIVES
        .iter()
        .find(|(archive, _)| *archive == name)
        .map(|(_, digest)| *digest)
        .ok_or_else(|| {
            format!(
                "no SHA-256 is pinned for {name}. Add it to ARCHIVES in vendor/webrtc-sys/prebuilt.rs, \
                 or build libwebrtc yourself and set LK_CUSTOM_WEBRTC."
            )
            .into()
        })
}

fn fetch(url: &str, into: &mut File) -> Outcome<()> {
    let mut attempt = 1;
    loop {
        let response = reqwest::blocking::get(url);
        let transient = match &response {
            Ok(response) => {
                response.status().is_server_error()
                    || response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            }
            Err(_) => true,
        };
        if transient && attempt < ATTEMPTS {
            println!("cargo:warning=webrtc download attempt {attempt} failed, retrying");
            std::thread::sleep(RETRY_WAIT);
            attempt += 1;
            continue;
        }
        let mut response = response?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("{url} answered {}", response.status()).into());
        }
        response.copy_to(into)?;
        return Ok(());
    }
}

fn digest(file: &mut impl Read) -> Outcome<String> {
    let mut hasher = Sha256::new();
    io::copy(file, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Unpacks next to `webrtc_dir` and renames into place, so another build never sees a
/// half-unpacked folder. The archive's root is the folder named like `webrtc_dir`.
fn unpack(archive: File, webrtc_dir: &Path) -> Outcome<()> {
    let (Some(parent), Some(name)) = (webrtc_dir.parent(), webrtc_dir.file_name()) else {
        return Err(format!("{} has no parent folder", webrtc_dir.display()).into());
    };
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!(".{}.{}.tmp", name.to_string_lossy(), process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    zip::ZipArchive::new(archive)?.extract(&staging)?;
    let unpacked = staging.join(name);
    #[cfg(unix)]
    make_owner_writable(&unpacked)?;
    let renamed = fs::rename(&unpacked, webrtc_dir);
    let _ = fs::remove_dir_all(&staging);
    match renamed {
        // Another build of the same archive was faster.
        Err(_) if webrtc_dir.exists() => Ok(()),
        other => Ok(other?),
    }
}

/// The archive carries read-only entries; a later build must be able to replace the folder.
#[cfg(unix)]
fn make_owner_writable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    let search = if metadata.is_dir() { 0o100 } else { 0 };
    permissions.set_mode(permissions.mode() | 0o600 | search);
    let _ = fs::set_permissions(path, permissions);
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            make_owner_writable(&entry?.path())?;
        }
    }
    Ok(())
}
