//! macOS replaces the whole `.app` from a release zip, never a Mach-O inside it: that
//! would break the bundle's signature. Apple's code signature is the trust root here,
//! not the Ed25519 release key: the new bundle must carry the same identifier and the
//! same Developer ID team as the running one. A local or ad-hoc signed build has no
//! team, so it never replaces itself and opens the release page instead.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const VERSION_FILE: &str = "version.txt";
const STAGED_DIRECTORY: &str = "app";
const ZIP_NAME: &str = "update.zip";
const SWAP_LOG: &str = "swap.log";

/// Waits for the app to quit, moves the old bundle aside, moves the new one in, and
/// starts it. When the move fails the old bundle goes back, so an app always remains.
/// Arguments: process id, installed bundle, staged bundle, update folder, start command,
/// then the arguments of the new process. `-n` because a window of another account may
/// still run from the old bundle, and `open` would only bring that one to the front.
const SWAP_SCRIPT: &str = r#"
pid="$1"; old="$2"; new="$3"; updates="$4"; start="$5"
shift 5
tries=0
while kill -0 "$pid" 2>/dev/null; do
  tries=$((tries + 1))
  if [ "$tries" -gt 600 ]; then echo "the app did not quit"; exit 1; fi
  sleep 0.1
done
previous="$old.previous"
rm -rf "$previous"
if ! mv "$old" "$previous"; then
  echo "could not move $old aside"
  "$start" -n "$old" --args "$@"
  exit 1
fi
if mv "$new" "$old"; then
  rm -rf "$previous"
  rm -f "$updates/version.txt"
  rm -rf "$updates/app"
  echo "installed"
else
  echo "could not move the update in, restoring"
  rm -rf "$old"
  mv "$previous" "$old"
fi
"$start" -n "$old" --args "$@"
"#;

/// Waits for this window's process to quit, then opens the bundle again.
/// Arguments: process id, installed bundle, start command, then the arguments of the new process.
const REOPEN_SCRIPT: &str = r#"
pid="$1"; bundle="$2"; start="$3"
shift 3
tries=0
while kill -0 "$pid" 2>/dev/null; do
  tries=$((tries + 1))
  if [ "$tries" -gt 600 ]; then echo "the app did not quit"; exit 1; fi
  sleep 0.1
done
"$start" -n "$bundle" --args "$@"
"#;

/// Who signed a bundle, from `codesign -dv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    pub identifier: String,
    pub team: String,
}

impl Signer {
    /// The code requirement a replacement must meet: Apple-anchored, same identifier, same team.
    pub fn requirement(&self) -> String {
        format!(
            "anchor apple generic and identifier \"{}\" and certificate leaf[subject.OU] = \"{}\"",
            self.identifier, self.team
        )
    }
}

/// Both values go into a code requirement, so only plain identifier characters pass.
fn plain(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-'))
}

/// Reads `Identifier=` and `TeamIdentifier=`. Ad-hoc builds print `TeamIdentifier=not set`.
pub fn parse_signer(codesign_output: &str) -> Option<Signer> {
    let field = |name: &str| {
        codesign_output
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(str::trim)
            .filter(|value| plain(value))
            .map(str::to_owned)
    };
    Some(Signer {
        identifier: field("Identifier=")?,
        team: field("TeamIdentifier=")?,
    })
}

/// `/Applications/BradyTeams.app` for `/Applications/BradyTeams.app/Contents/MacOS/teams`.
pub fn bundle_of(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then(|| bundle.to_owned())
}

/// The running bundle, who signed it, and where its updates are staged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub bundle: PathBuf,
    pub signer: Signer,
    pub update_directory: PathBuf,
}

impl Install {
    fn version_file(&self) -> PathBuf {
        self.update_directory.join(VERSION_FILE)
    }

    fn staged_directory(&self) -> PathBuf {
        self.update_directory.join(STAGED_DIRECTORY)
    }

    /// The one `.app` the release zip unpacked to.
    fn staged_app(&self) -> Option<PathBuf> {
        let mut apps = fs::read_dir(self.staged_directory())
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "app"));
        let app = apps.next()?;
        apps.next().is_none().then_some(app)
    }

    fn staged_tag(&self) -> Option<String> {
        fs::read_to_string(self.version_file())
            .ok()
            .map(|tag| tag.trim().to_owned())
            .filter(|tag| !tag.is_empty())
    }

    fn clear(&self) {
        let _ = fs::remove_file(self.version_file());
        let _ = fs::remove_dir_all(self.staged_directory());
        let _ = fs::remove_file(self.update_directory.join(ZIP_NAME));
    }
}

fn run(command: &mut Command) -> Result<String, String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
        Ok(text)
    } else {
        Err(text.trim().to_owned())
    }
}

fn signer_of(bundle: &Path) -> Option<Signer> {
    let output = run(Command::new("/usr/bin/codesign")
        .args(["-d", "--verbose=2"])
        .arg(bundle))
    .ok()?;
    parse_signer(&output)
}

fn short_version(app: &Path) -> Result<String, String> {
    run(Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleShortVersionString"])
        .arg(app.join("Contents/Info.plist")))
    .map(|version| version.trim().to_owned())
}

fn can_write_in(directory: &Path) -> bool {
    tempfile::Builder::new()
        .prefix(".bradyteams-update-check")
        .tempfile_in(directory)
        .is_ok()
}

fn detect() -> Option<Install> {
    if crate::updater::updates_disabled() {
        return None;
    }
    let bundle = bundle_of(&std::env::current_exe().ok()?.canonicalize().ok()?)?;
    let Some(signer) = signer_of(&bundle) else {
        log::info!(
            "{} has no Developer ID team, it does not update itself",
            bundle.display()
        );
        return None;
    };
    if !can_write_in(bundle.parent()?) {
        log::info!(
            "cannot write beside {}, updates open the release page",
            bundle.display()
        );
        return None;
    }
    let caches = PathBuf::from(std::env::var_os("HOME")?).join("Library/Caches");
    Some(Install {
        update_directory: caches.join(&signer.identifier).join("update"),
        bundle,
        signer,
    })
}

/// The running Developer ID signed bundle that may replace itself, or `None`.
pub fn current() -> Option<&'static Install> {
    #[cfg(target_os = "macos")]
    {
        static INSTALL: std::sync::OnceLock<Option<Install>> = std::sync::OnceLock::new();
        INSTALL.get_or_init(detect).as_ref()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The staged bundle must meet the running one's requirement and be the release it claims.
pub fn verify(install: &Install, app: &Path, tag: &str) -> Result<(), String> {
    let requirement = format!("-R={}", install.signer.requirement());
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep", &requirement])
        .arg(app))
    .map_err(|error| format!("signature check failed: {error}"))?;
    let version = short_version(app)?;
    let expected = tag.strip_prefix('v').unwrap_or(tag);
    if version != expected {
        return Err(format!("the update is {version}, not {expected}"));
    }
    Ok(())
}

/// Whether `tag` is already unpacked and still verifies.
pub fn is_staged(install: &Install, tag: &str) -> bool {
    install.staged_tag().as_deref() == Some(tag)
        && install
            .staged_app()
            .is_some_and(|app| verify(install, &app, tag).is_ok())
}

/// Unpacks a downloaded release zip and verifies it. The version file is written last,
/// so a half-unpacked update is never offered for install.
pub fn stage(install: &Install, tag: &str, zip: &[u8]) -> Result<(), String> {
    install.clear();
    fs::create_dir_all(&install.update_directory).map_err(|error| error.to_string())?;
    let zip_path = install.update_directory.join(ZIP_NAME);
    fs::write(&zip_path, zip).map_err(|error| error.to_string())?;
    let unpacked = run(Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(&zip_path)
        .arg(install.staged_directory()));
    let _ = fs::remove_file(&zip_path);
    unpacked.map_err(|error| format!("unzip failed: {error}"))?;
    let app = install
        .staged_app()
        .ok_or_else(|| "the release zip holds no single .app".to_owned())?;
    if let Err(error) = verify(install, &app, tag) {
        install.clear();
        return Err(error);
    }
    fs::write(install.version_file(), tag).map_err(|error| error.to_string())
}

/// A staged update newer than `running_tag`. An older or broken one is removed.
pub fn staged_update(install: &Install, running_tag: &str) -> Option<String> {
    let tag = install.staged_tag()?;
    if crate::release_feed::is_newer(&tag, running_tag) && is_staged(install, &tag) {
        return Some(tag);
    }
    install.clear();
    None
}

fn spawn_swap(install: &Install, app: &Path, start: &str) -> Result<(), String> {
    fs::create_dir_all(&install.update_directory).map_err(|error| error.to_string())?;
    let log = fs::File::create(install.update_directory.join(SWAP_LOG))
        .map_err(|error| error.to_string())?;
    let log_error = log.try_clone().map_err(|error| error.to_string())?;
    Command::new("/bin/sh")
        .args(["-c", SWAP_SCRIPT, "bradyteams-update"])
        .arg(std::process::id().to_string())
        .arg(&install.bundle)
        .arg(app)
        .arg(&install.update_directory)
        .arg(start)
        .args(crate::start_flags::current_restart_arguments())
        .env_remove(crate::updater::RELAUNCH_ENV)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_error)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Start: {error}"))
}

/// Checks the staged bundle once more and starts the swap. The caller quits the app;
/// the swap waits for that, then opens the new bundle.
pub fn install_and_relaunch(install: &Install, tag: &str) -> Result<(), String> {
    let app = install
        .staged_app()
        .ok_or_else(|| "no update is staged".to_owned())?;
    verify(install, &app, tag)?;
    spawn_swap(install, &app, "/usr/bin/open")
}

/// Which file on disk a path names. A replaced bundle has the same path and another file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
pub fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = fs::metadata(path).ok()?;
    Some(FileId {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(not(unix))]
pub fn file_id(_path: &Path) -> Option<FileId> {
    None
}

/// Whether another file took the place of the one `started` names. A missing file is not a
/// replacement: the swap has the bundle moved aside for a moment.
pub fn replaced(started: FileId, executable: &Path) -> bool {
    file_id(executable).is_some_and(|now| now != started)
}

/// The installed bundle is complete and signed like the running one. A copy still in progress
/// fails this. Runs `codesign`, so call it off the main thread.
pub fn installed_is_complete(install: &Install) -> bool {
    let requirement = format!("-R={}", install.signer.requirement());
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--deep", &requirement])
        .arg(&install.bundle))
    .is_ok()
}

fn spawn_reopen(process_id: u32, bundle: &Path, start: &str) -> Result<Child, String> {
    Command::new("/bin/sh")
        .args(["-c", REOPEN_SCRIPT, "bradyteams-reopen"])
        .arg(process_id.to_string())
        .arg(bundle)
        .arg(start)
        .args(crate::start_flags::current_restart_arguments())
        .env_remove(crate::updater::RELAUNCH_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Start: {error}"))
}

/// Opens the installed bundle again, for the same account, once this process has quit.
/// The caller quits the app.
pub fn reopen_after_quit(install: &Install) -> Result<(), String> {
    spawn_reopen(std::process::id(), &install.bundle, "/usr/bin/open").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_developer_id_signature_names_identifier_and_team() {
        let output = "Executable=/Applications/BradyTeams.app/Contents/MacOS/teams\n\
                      Identifier=dev.stroud.bradyteams\n\
                      Format=app bundle with Mach-O thin (arm64)\n\
                      Authority=Developer ID Application: Someone (AB12CD34EF)\n\
                      TeamIdentifier=AB12CD34EF\n";
        let signer = parse_signer(output).unwrap();
        assert_eq!(signer.identifier, "dev.stroud.bradyteams");
        assert_eq!(signer.team, "AB12CD34EF");
        assert_eq!(
            signer.requirement(),
            "anchor apple generic and identifier \"dev.stroud.bradyteams\" and \
             certificate leaf[subject.OU] = \"AB12CD34EF\""
        );
    }

    #[test]
    fn an_ad_hoc_or_odd_signature_cannot_update() {
        assert!(
            parse_signer("Identifier=dev.stroud.bradyteams\nTeamIdentifier=not set\n").is_none()
        );
        assert!(parse_signer("Identifier=dev.stroud.bradyteams\n").is_none());
        assert!(parse_signer("Identifier=a\" or true\nTeamIdentifier=AB12CD34EF\n").is_none());
    }

    #[test]
    fn only_an_executable_inside_an_app_bundle_has_a_bundle() {
        assert_eq!(
            bundle_of(Path::new(
                "/Applications/BradyTeams.app/Contents/MacOS/teams"
            )),
            Some(PathBuf::from("/Applications/BradyTeams.app"))
        );
        assert_eq!(bundle_of(Path::new("/repo/target/release/teams")), None);
        assert_eq!(bundle_of(Path::new("/x/Teams/Contents/MacOS/teams")), None);
    }

    fn install(root: &Path) -> Install {
        Install {
            bundle: root.join("Applications/BradyTeams.app"),
            signer: Signer {
                identifier: "dev.stroud.bradyteams".to_owned(),
                team: "AB12CD34EF".to_owned(),
            },
            update_directory: root.join("update"),
        }
    }

    #[test]
    fn the_staged_app_is_the_single_bundle_in_the_folder() {
        let directory = tempfile::tempdir().unwrap();
        let install = install(directory.path());
        assert_eq!(install.staged_app(), None);
        fs::create_dir_all(install.staged_directory().join("BradyTeams.app")).unwrap();
        assert_eq!(
            install.staged_app(),
            Some(install.staged_directory().join("BradyTeams.app"))
        );
        fs::create_dir_all(install.staged_directory().join("Other.app")).unwrap();
        assert_eq!(install.staged_app(), None);
    }

    #[test]
    fn an_old_or_unverified_staged_update_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        let install = install(directory.path());
        fs::create_dir_all(install.staged_directory().join("BradyTeams.app")).unwrap();
        fs::write(install.version_file(), "v1.0.3").unwrap();
        assert_eq!(staged_update(&install, "v1.0.3"), None);
        assert!(!install.version_file().exists());
        assert!(!install.staged_directory().exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_another_file_at_the_same_path_counts_as_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("teams");
        let aside = directory.path().join("teams.previous");
        fs::write(&executable, "old").unwrap();
        let started = file_id(&executable).unwrap();
        assert!(!replaced(started, &executable));
        fs::rename(&executable, &aside).unwrap();
        assert!(!replaced(started, &executable), "moved aside mid-swap");
        fs::write(&executable, "new").unwrap();
        assert!(replaced(started, &executable));
        fs::rename(&aside, &executable).unwrap();
        assert!(!replaced(started, &executable), "a failed swap was undone");
    }

    /// A start command that writes the arguments it gets, one per line.
    #[cfg(unix)]
    fn recorder(directory: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let script = directory.join("start.sh");
        let output = directory.join("arguments");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                output.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        (script, output)
    }

    #[cfg(unix)]
    #[test]
    fn both_scripts_open_a_new_instance_with_the_account_of_the_window() {
        let directory = tempfile::tempdir().unwrap();
        let install = install(directory.path());
        let (start, output) = recorder(directory.path());
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        let bundle = install.bundle.display().to_string();
        let expected = format!("-n\n{bundle}\n--args\n--account\norg two\n");

        fs::create_dir_all(&install.bundle).unwrap();
        let staged = install.staged_directory().join("BradyTeams.app");
        fs::create_dir_all(&staged).unwrap();
        let status = Command::new("/bin/sh")
            .args(["-c", SWAP_SCRIPT, "test"])
            .arg(gone.id().to_string())
            .args([&install.bundle, &staged, &install.update_directory, &start])
            .args(["--account", "org two"])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_to_string(&output).unwrap(), expected);

        fs::remove_file(&output).unwrap();
        let status = Command::new("/bin/sh")
            .args(["-c", REOPEN_SCRIPT, "test"])
            .arg(gone.id().to_string())
            .args([&install.bundle, &start])
            .args(["--account", "org two"])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_to_string(&output).unwrap(), expected);
    }

    #[cfg(unix)]
    fn swap(install: &Install, staged: &Path) -> String {
        // A process that is already gone stands in for the quitting app.
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        fs::create_dir_all(&install.update_directory).unwrap();
        let log = install.update_directory.join(SWAP_LOG);
        Command::new("/bin/sh")
            .args(["-c", SWAP_SCRIPT, "test"])
            .arg(gone.id().to_string())
            .arg(&install.bundle)
            .arg(staged)
            .arg(&install.update_directory)
            .arg("true")
            .stdout(fs::File::create(&log).unwrap())
            .status()
            .unwrap();
        fs::read_to_string(log).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn the_swap_waits_for_the_process_then_replaces_the_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let install = install(directory.path());
        fs::create_dir_all(install.bundle.join("Contents")).unwrap();
        fs::write(install.bundle.join("Contents/old"), "old").unwrap();
        let staged = install.staged_directory().join("BradyTeams.app");
        fs::create_dir_all(staged.join("Contents")).unwrap();
        fs::write(staged.join("Contents/new"), "new").unwrap();
        fs::write(install.version_file(), "v1.0.4").unwrap();
        assert!(swap(&install, &staged).contains("installed"));
        assert!(install.bundle.join("Contents/new").exists());
        assert!(!install.bundle.join("Contents/old").exists());
        assert!(!install.bundle.with_extension("app.previous").exists());
        assert!(!install.version_file().exists());
        assert!(!staged.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_puts_the_old_bundle_back() {
        let directory = tempfile::tempdir().unwrap();
        let install = install(directory.path());
        fs::create_dir_all(install.bundle.join("Contents")).unwrap();
        fs::write(install.bundle.join("Contents/old"), "old").unwrap();
        let missing = install.staged_directory().join("BradyTeams.app");
        assert!(swap(&install, &missing).contains("restoring"));
        assert!(install.bundle.join("Contents/old").exists());
    }
}
