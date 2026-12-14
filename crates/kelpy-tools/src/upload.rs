//! Placing a file a minion's client uploaded: any kind of file, binary included. Its bytes never pass through a
//! model: the client sends them to the minion over HTTP, which stages them in its `minion-uploads` folder with their
//! size and SHA-256, and the call names the staged file.
//!
//! Before approval Kelpy plans where it goes ([`plan`]), as for a file written whole: the folder must exist, links
//! are resolved, Kelpy's own data is refused, and replacing a file that may hold secrets, or one too large to back
//! up, always asks. Once approved ([`apply`]) the staged file is copied beside the target, its SHA-256 checked, then
//! put in the target's place, so that the file is never seen half written. A file replaced keeps its permissions
//! (and, on Unix, its owner), or is not replaced, and is backed up first when it is not too large. The staged file
//! is removed once placed.
//!
//! Stopped ([`crate::Output::stop`]), the copy ends where it is and nothing is replaced; once the file starts taking
//! its place, that ends first, and the result says so.
//!
//! The administrator puts back a backup that is not text the same way ([`Upload::from_backup`]): the backup is kept.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::{Output, ToolError, change, files, invalid};

/// The tool a minion's client places a file it uploaded with: offered by the minion only, never to Kelpy's model.
pub const UPLOAD_FILE: &str = "upload_file";

/// The folder, in the minion's data, where uploads wait to be placed: a staged file must be in a folder of this
/// name.
pub const STAGING: &str = "minion-uploads";

/// How much is copied at a time.
const CHUNK: usize = 1 << 20;

/// A file uploaded to place at `path`: as asked, then as Kelpy will place it once [`plan`]ned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub path: PathBuf,
    /// The file the minion staged; with [`Upload::from_backup`], the backup.
    pub staged: PathBuf,
    /// Its size in bytes, and its SHA-256 in lowercase hex, as the minion received it.
    pub size: u64,
    pub sha256: String,
    /// A backup in Kelpy's backups folder, put back by the administrator, rather than a minion's upload: kept once
    /// placed. Never set from a call.
    pub from_backup: bool,
    pub planned: Option<Planned>,
}

/// Where an upload goes, as Kelpy found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The path written: links resolved.
    pub real: PathBuf,
    /// The size of the file there now; `None` when there is none yet.
    pub before: Option<u64>,
    /// Why it waits for approval in every Approval mode, if it does.
    pub floor: Option<String>,
    /// Whether the file may hold secrets: a new one is readable by Kelpy's account only.
    pub secret: bool,
}

impl Upload {
    /// What its card says, once planned.
    pub fn notes(&self, planned: &Planned) -> Vec<String> {
        let mut notes = vec![
            format!("Size: {} ({} bytes).", shown_size(self.size), self.size),
            format!(
                "SHA-256: {}, checked once copied beside the file, before it takes its place.",
                self.sha256
            ),
        ];
        notes.push(match planned.before {
            None => "A new file: deleting it undoes the change.".to_owned(),
            Some(before) if before <= change::MAX_FILE => format!(
                "It replaces the file there now ({}), after a backup in Kelpy's backups folder; it keeps that \
                 file's {KEPT}.",
                shown_size(before)
            ),
            Some(before) => format!(
                "It replaces the file there now ({}), which is over {} MiB and so is not backed up: this cannot be \
                 undone. It keeps that file's {KEPT}.",
                shown_size(before),
                change::MAX_FILE >> 20
            ),
        });
        if planned.secret {
            notes.push(
                "The file may hold secrets: Kelpy never shows it, and a new one is readable by Kelpy's account only."
                    .to_owned(),
            );
        }
        notes
    }

    /// One line saying what it does, such as "Upload /srv/app/logo.png (1.2 MiB)".
    pub fn summary(&self) -> String {
        format!("Upload {} ({})", self.path.display(), shown_size(self.size))
    }
}

/// What a file replaced keeps: Windows gives the new file the old one's permissions, not its owner.
const KEPT: &str = if cfg!(windows) {
    "permissions"
} else {
    "owner and permissions"
};

/// Why replacing a file too large to back up always asks.
pub(crate) const NO_BACKUP: &str = "Replacing a file over 20 MiB requires explicit approval, even in Auto mode: Kelpy \
                                    does not back it up, so this cannot be undone.";

/// A call's `sha256`: 64 hexadecimal digits, in lowercase.
pub(crate) fn sha256(text: &str) -> Result<String, ToolError> {
    let text = text.trim().to_ascii_lowercase();
    if text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(text)
    } else {
        Err(invalid("`sha256` must be 64 hexadecimal digits"))
    }
}

/// Checks that `staged` is a file the minion staged, of `size` bytes.
pub(crate) fn check_staged(staged: &Path, size: u64) -> Result<(), ToolError> {
    let gone = || {
        invalid(
            "the uploaded file is no longer waiting on the minion: it was used, it expired, or the minion \
             restarted. Upload it again",
        )
    };
    let metadata = std::fs::symlink_metadata(staged).map_err(|_| gone())?;
    let real = std::fs::canonicalize(staged).map_err(|_| gone())?;
    let in_staging = real
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|folder| folder == STAGING);
    if !metadata.is_file() || !in_staging {
        return Err(invalid(format!(
            "{} is not a file uploaded to the minion: only a minion's uploads can be placed",
            staged.display()
        )));
    }
    if metadata.len() != size {
        return Err(invalid(format!(
            "the uploaded file holds {} bytes, not the {size} said: upload it again",
            metadata.len()
        )));
    }
    Ok(())
}

/// Checks that `backup`, of `size` bytes, is a file in Kelpy's `backups` folder.
fn check_backup(backup: &Path, size: u64, backups: &Path) -> Result<(), ToolError> {
    let gone = || invalid("the backup is gone from Kelpy's backups folder");
    let metadata = std::fs::symlink_metadata(backup).map_err(|_| gone())?;
    let real = std::fs::canonicalize(backup).map_err(|_| gone())?;
    let folder = std::fs::canonicalize(backups).map_err(|_| gone())?;
    if !metadata.is_file() || !real.starts_with(&folder) {
        return Err(invalid(format!(
            "{} is not one of Kelpy's backups",
            backup.display()
        )));
    }
    if metadata.len() != size {
        return Err(invalid(
            "the backup changed after it was shown: look at the change again",
        ));
    }
    Ok(())
}

/// Checks the file `upload` places: staged by the minion, or one of Kelpy's `backups`.
fn check_source(upload: &Upload, backups: &Path) -> Result<(), ToolError> {
    if upload.from_backup {
        check_backup(&upload.staged, upload.size, backups)
    } else {
        check_staged(&upload.staged, upload.size)
    }
}

/// Plans where `upload` goes: the file's real path, the size of the one there now, and whether it always asks.
/// `held` are the files Kelpy wrote a secret into; `backups` is Kelpy's backups folder. The error says, for the
/// client, why it cannot be placed.
pub async fn plan(
    upload: &Upload,
    os: crate::Os,
    protected: &[PathBuf],
    held: &[PathBuf],
    backups: &Path,
) -> Result<Planned, ToolError> {
    check_source(upload, backups)?;
    let path = &upload.path;
    let exists = tokio::fs::symlink_metadata(path).await.is_ok();
    // The real path: a link to a protected file is just as protected, and the file it leads to is the one replaced.
    let real = if exists {
        tokio::fs::canonicalize(path)
            .await
            .map_err(|source| ToolError::Read {
                path: path.clone(),
                source,
            })?
    } else {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(invalid(format!("{} is not a file's path", path.display())));
        };
        let folder = tokio::fs::canonicalize(folder)
            .await
            .map_err(|_| invalid(format!("the folder {} does not exist", folder.display())))?;
        folder.join(name)
    };
    if protected.iter().any(|folder| real.starts_with(folder)) {
        return Err(ToolError::OwnData(path.clone()));
    }
    let real = change::plain(real);
    let before = if exists {
        let metadata = tokio::fs::metadata(&real)
            .await
            .map_err(|source| ToolError::Read {
                path: path.clone(),
                source,
            })?;
        if !metadata.is_file() {
            return Err(ToolError::NotRegularFile(path.clone()));
        }
        Some(metadata.len())
    } else {
        None
    };
    let secret = files::is_secret(&real) || held.contains(&real);
    // Replacing a file that may hold secrets tells nothing of it, but loses what it held: always asked, as for
    // write_file. Replacing one too large to back up cannot be undone: always asked too.
    let floor = change::floor(os, &real)
        .or_else(|| (secret && before.is_some()).then(|| change::BLIND.to_owned()))
        .or_else(|| {
            before
                .is_some_and(|before| before > change::MAX_FILE)
                .then(|| NO_BACKUP.to_owned())
        });
    Ok(Planned {
        real,
        before,
        floor,
        secret,
    })
}

/// Places a planned upload, writing what it does to `output`; the file replaced goes to `backups`, when it is not
/// too large. Returns where. Asked to stop before the file starts taking its place, it replaces nothing and returns
/// [`ToolError::Stopped`].
pub async fn apply(
    upload: &Upload,
    planned: &Planned,
    backups: &Path,
    output: &Output,
) -> Result<Option<PathBuf>, ToolError> {
    let real = &planned.real;
    output.set_phase("checking the upload");
    check_source(upload, backups)?;
    let now = match tokio::fs::metadata(real).await {
        Ok(metadata) if metadata.is_file() => Some(metadata.len()),
        Ok(_) => return Err(ToolError::NotRegularFile(real.clone())),
        Err(_) => None,
    };
    if now != planned.before {
        return Err(ToolError::ChangedMeanwhile(real.clone()));
    }
    if output.stopping() {
        return Err(ToolError::Stopped);
    }
    let saved = match now {
        Some(size) if size <= change::MAX_FILE => {
            output.set_phase("backing up the file");
            let unreadable = |source| ToolError::Read {
                path: real.clone(),
                source,
            };
            let before = tokio::fs::read(real).await.map_err(unreadable)?;
            let saved = change::backup(backups, real, &before)
                .await
                .map_err(|source| ToolError::Write {
                    path: backups.to_owned(),
                    source,
                })?;
            output.line(&format!("Backed up to {}.", saved.display()));
            Some(saved)
        }
        Some(_) => {
            output.line(&format!(
                "The file there now is over {} MiB: it was not backed up.",
                change::MAX_FILE >> 20
            ));
            None
        }
        None => None,
    };
    output.set_phase("copying the upload beside the file");
    let (staged, target, sha256, secret, told) = (
        upload.staged.clone(),
        real.clone(),
        upload.sha256.clone(),
        planned.secret,
        output.clone(),
    );
    let replacing = now.is_some();
    let placed = tokio::task::spawn_blocking(move || {
        place(&staged, &target, &sha256, (replacing, secret), &told)
    })
    .await
    .map_err(|error| ToolError::Write {
        path: real.clone(),
        source: io::Error::other(error),
    })?;
    match placed {
        Ok(()) => {}
        Err(Placing::Mismatch(found)) => {
            return Err(ToolError::Unverified(format!(
                "the copy of the upload has the SHA-256 {found}, not {}: nothing was replaced. Upload the file \
                 again",
                upload.sha256
            )));
        }
        Err(Placing::Taken) => return Err(ToolError::ChangedMeanwhile(real.clone())),
        Err(Placing::Stopped) => {
            output.line("Stopped while copying: nothing was replaced.");
            return Err(ToolError::Stopped);
        }
        Err(Placing::Io(source)) => {
            return Err(ToolError::Write {
                path: real.clone(),
                source,
            });
        }
    }
    // Placed: the staged file is not needed any more; a backup put back stays.
    if !upload.from_backup {
        let _ = tokio::fs::remove_file(&upload.staged).await;
    }
    if output.stopping() {
        output.line("Asked to stop once the file was already taking its place: it was placed.");
    }
    output.line(&format!(
        "Placed {} ({}, SHA-256 {}).",
        real.display(),
        shown_size(upload.size),
        upload.sha256
    ));
    Ok(saved)
}

/// Why placing an upload failed.
enum Placing {
    /// The copy's SHA-256, unlike the one expected.
    Mismatch(String),
    /// A file appeared where there was none.
    Taken,
    /// Asked to stop before the file started taking its place.
    Stopped,
    Io(io::Error),
}

impl From<io::Error> for Placing {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A name beside `target` no file has, such as `.app.bin.kelpy-upload-1a2b3c4d5e6f` for `what` "upload".
fn beside(target: &Path, what: &str) -> io::Result<PathBuf> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let mut random = [0u8; 6];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(target.with_file_name(format!(".{name}.kelpy-{what}-{random}")))
}

/// Copies `staged` beside `target`, checking that its SHA-256 is `sha256`, then puts it in place of `target`: a
/// file it is `replacing` keeps its permissions, or is not replaced; a new one gets the folder's defaults, or is
/// readable by Kelpy's account only when it may hold a `secret`. Asked to stop on `output` before the file starts
/// taking its place, it replaces nothing.
fn place(
    staged: &Path,
    target: &Path,
    sha256: &str,
    (replacing, secret): (bool, bool),
    output: &Output,
) -> Result<(), Placing> {
    let copy = beside(target, "upload")?;
    let placed = (|| {
        // Readable by Kelpy's account only from its first byte when it replaces a file, whose permissions it takes
        // only once in its place, or may hold a secret: the folder may let others read what it holds. A new file
        // otherwise gets the folder's defaults, as one written by any program.
        let mut file = if replacing || secret {
            crate::private::create_new(&copy)?
        } else {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o666);
            options.open(&copy)?
        };
        let found = copy_hashing(&mut std::fs::File::open(staged)?, &mut file, || {
            output.stopping()
        })?;
        file.sync_all()?;
        drop(file);
        if found != sha256 {
            return Err(Placing::Mismatch(found));
        }
        // The last moment it can stop: from here the file takes its place, and that ends first.
        if output.stopping() {
            return Err(Placing::Stopped);
        }
        output.set_phase("putting the upload in place of the file");
        if replacing {
            replace(&copy, target)?;
        } else {
            // Planned as a new file: one that appeared meanwhile is not replaced unseen.
            if std::fs::symlink_metadata(target).is_ok() {
                return Err(Placing::Taken);
            }
            std::fs::rename(&copy, target)?;
        }
        Ok(())
    })();
    if placed.is_err() {
        let _ = std::fs::remove_file(&copy);
    }
    placed
}

/// The SHA-256 of the file at `path`, in lowercase hex, read a piece at a time.
pub async fn file_sha256(path: &Path) -> io::Result<String> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        match copy_hashing(&mut std::fs::File::open(&path)?, &mut io::sink(), || false) {
            Ok(sha256) => Ok(sha256),
            Err(Placing::Io(error)) => Err(error),
            Err(_) => Err(io::Error::other("stopped")),
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// Copies `from` to `to`, returning the SHA-256 of what was copied, in lowercase hex; ends as soon as `stopping`.
fn copy_hashing(
    from: &mut impl Read,
    to: &mut impl Write,
    stopping: impl Fn() -> bool,
) -> Result<String, Placing> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        if stopping() {
            return Err(Placing::Stopped);
        }
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        hash.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Unix: the copy is given the old file's owner and mode, then renamed over it.
#[cfg(unix)]
fn replace(copy: &Path, target: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(target)?;
    std::os::unix::fs::chown(copy, Some(metadata.uid()), Some(metadata.gid()))?;
    std::fs::set_permissions(copy, metadata.permissions())?;
    std::fs::rename(copy, target)
}

/// Windows: the copy takes the old file's place with `ReplaceFileW`, which gives it the old file's permissions (its
/// ACL) and attributes, or fails: merge errors are not ignored. The old file is moved aside under a name of its own
/// rather than deleted, so that a replacement that fails half way leaves it where it was; once replaced, it is
/// deleted.
#[cfg(windows)]
fn replace(copy: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT_2;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide = |path: &Path| -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let aside = beside(target, "replaced")?;
    let (wide_target, wide_copy, wide_aside) = (wide(target), wide(copy), wide(&aside));
    // SAFETY: the three paths are NUL-terminated and live through the call; the reserved pointers are null.
    let replaced = unsafe {
        ReplaceFileW(
            wide_target.as_ptr(),
            wide_copy.as_ptr(),
            wide_aside.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        let error = io::Error::last_os_error();
        // The old file was moved aside but the copy could not take its name: the old file goes back.
        if error.raw_os_error() == i32::try_from(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2).ok() {
            let _ = std::fs::rename(&aside, target);
        }
        return Err(error);
    }
    let _ = std::fs::remove_file(&aside);
    Ok(())
}

/// A size as people read it: bytes, KiB, MiB or GiB.
pub fn shown_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let size = bytes as f64;
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..0x10_0000 => format!("{:.1} KiB", size / 1024.0),
        0x10_0000..0x4000_0000 => format!("{:.1} MiB", size / f64::from(1 << 20)),
        _ => format!("{:.1} GiB", size / f64::from(1 << 30)),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{Executor, Os, Secrets, Tools};

    /// Bytes no text file holds.
    const BINARY: &[u8] = &[
        0x89, b'P', b'N', b'G', 0, 0xff, 0xfe, 0x00, 0x80, b'\n', 0xc3,
    ];

    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// `bytes` staged as the minion stages them, under `dir`.
    fn stage(dir: &Path, bytes: &[u8]) -> PathBuf {
        let staging = dir.join("data").join(STAGING);
        fs::create_dir_all(&staging).unwrap();
        let staged = staging.join(format!("{:x}", fs::read_dir(&staging).unwrap().count() + 1));
        fs::write(&staged, bytes).unwrap();
        staged
    }

    fn call(path: &Path, staged: &Path, size: u64, sha256: &str) -> String {
        serde_json::json!({
            "reason": "To put the logo in place",
            "path": path,
            "staged": staged,
            "size": size,
            "sha256": sha256,
        })
        .to_string()
    }

    async fn planned(arguments: &str) -> Result<crate::Prepared, ToolError> {
        let executor = Executor::local(Vec::new(), PathBuf::from("backups"));
        let mut prepared = Tools::new(Os::current()).prepare(UPLOAD_FILE, arguments)?;
        executor.plan(&mut prepared, &Secrets::new()).await?;
        Ok(prepared)
    }

    async fn run(prepared: &crate::Prepared, backups: &Path) -> Result<crate::Ran, ToolError> {
        Executor::local(Vec::new(), backups.to_owned())
            .run(prepared, &Secrets::new(), &Output::new())
            .await
    }

    #[tokio::test]
    async fn an_upload_is_planned_shown_and_placed_whole() {
        let dir = tempfile::tempdir().unwrap();
        let staged = stage(dir.path(), BINARY);
        let target = dir.path().join("logo.png");
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        assert_eq!(
            prepared.summary,
            format!("Upload {} (11 bytes)", target.display())
        );
        assert!(prepared.changes() && !prepared.always_asks());
        assert_eq!(prepared.command_line(), None);
        let card = prepared.card().unwrap();
        assert!(card.diff.is_empty());
        assert!(card.notes.iter().any(|note| note.contains(&hex(BINARY))));
        assert!(card.notes.iter().any(|note| note.contains("A new file")));
        assert_eq!(
            card.path.unwrap().file_name(),
            Some(std::ffi::OsStr::new("logo.png"))
        );

        let backups = tempfile::tempdir().unwrap();
        let ran = run(&prepared, backups.path()).await.unwrap();
        assert_eq!(fs::read(&target).unwrap(), BINARY);
        assert!(ran.output.contains("Placed"), "{}", ran.output);
        assert_eq!(ran.backup, None);
        // Placed, the staged file is gone, and nothing is left beside the target.
        assert!(!staged.exists());
        let beside: Vec<_> = fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(beside.len(), 2, "{beside:?}");
    }

    #[tokio::test]
    async fn replacing_a_file_backs_it_up_and_keeps_its_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("app.bin");
        fs::write(&target, b"old version").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        }
        let staged = stage(dir.path(), BINARY);
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        let card = prepared.card().unwrap();
        assert!(
            card.notes
                .iter()
                .any(|note| note.contains("replaces the file there now (11 bytes)")),
            "{:?}",
            card.notes
        );
        let backups = tempfile::tempdir().unwrap();
        let ran = run(&prepared, backups.path()).await.unwrap();
        assert_eq!(fs::read(&target).unwrap(), BINARY);
        let backup = ran.backup.unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"old version");
        assert!(
            ran.output
                .contains(&format!("Backed up to {}", backup.display()))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640, "{mode:o}");
        }
    }

    #[tokio::test]
    async fn a_copy_that_is_not_what_was_uploaded_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("app.bin");
        fs::write(&target, b"old version").unwrap();
        let staged = stage(dir.path(), BINARY);
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(b"other")))
            .await
            .unwrap();
        let backups = tempfile::tempdir().unwrap();
        let error = run(&prepared, backups.path()).await.unwrap_err();
        assert!(matches!(error, ToolError::Unverified(_)), "{error}");
        assert!(
            error.to_string().contains("nothing was replaced"),
            "{error}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"old version");
        // Nothing left beside it but the file and the staging.
        let beside = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(beside, 2);
    }

    #[tokio::test]
    async fn only_a_staged_upload_of_the_size_said_goes_to_a_folder_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let staged = stage(dir.path(), BINARY);
        let (size, sha) = (BINARY.len() as u64, hex(BINARY));
        let refused =
            |arguments: String| async move { planned(&arguments).await.unwrap_err().to_string() };

        let nowhere = dir.path().join("no").join("such.bin");
        assert!(
            refused(call(&nowhere, &staged, size, &sha))
                .await
                .contains("does not exist")
        );
        assert!(
            refused(call(&dir.path().join("a.bin"), &staged, size + 1, &sha))
                .await
                .contains("not the 12 said")
        );
        // Any other file is not an upload, whatever its size.
        let elsewhere = dir.path().join("elsewhere.bin");
        fs::write(&elsewhere, BINARY).unwrap();
        assert!(
            refused(call(&dir.path().join("a.bin"), &elsewhere, size, &sha))
                .await
                .contains("not a file uploaded to the minion")
        );
        let gone = staged.with_file_name("ff");
        assert!(
            refused(call(&dir.path().join("a.bin"), &gone, size, &sha))
                .await
                .contains("Upload it again")
        );
        assert!(
            refused(call(&dir.path().join("a.bin"), &staged, size, "abc"))
                .await
                .contains("64 hexadecimal digits")
        );
        // A relative path, as for every file.
        assert!(
            Tools::new(Os::current())
                .prepare(UPLOAD_FILE, &call(Path::new("a.bin"), &staged, size, &sha))
                .is_err()
        );
        // Kelpy's own data.
        let executor = Executor::local(vec![dir.path().to_owned()], PathBuf::from("backups"));
        let mut own = Tools::new(Os::current())
            .prepare(
                UPLOAD_FILE,
                &call(&dir.path().join("a.bin"), &staged, size, &sha),
            )
            .unwrap();
        assert!(matches!(
            executor.plan(&mut own, &Secrets::new()).await,
            Err(ToolError::OwnData(_))
        ));
    }

    #[tokio::test]
    async fn stopped_before_the_file_takes_its_place_an_upload_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("app.bin");
        fs::write(&target, b"old version").unwrap();
        let staged = stage(dir.path(), BINARY);
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        assert!(prepared.stops_itself());
        let backups = tempfile::tempdir().unwrap();
        let output = Output::new();
        output.stop();
        let stopped = Executor::local(Vec::new(), backups.path().to_owned())
            .run(&prepared, &Secrets::new(), &output)
            .await
            .unwrap_err();
        assert!(matches!(stopped, ToolError::Stopped), "{stopped}");
        assert_eq!(fs::read(&target).unwrap(), b"old version");
        // Nothing left beside it, and the upload still waits.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        assert!(staged.exists());

        // Stopped while copying: the copy beside it goes, and the file stays.
        let told = Output::new();
        let reads = std::cell::Cell::new(0);
        let copied = copy_hashing(&mut &vec![0u8; 3 * CHUNK][..], &mut io::sink(), || {
            reads.set(reads.get() + 1);
            reads.get() > 2
        });
        assert!(matches!(copied, Err(Placing::Stopped)));
        told.stop();
        let placed = place(&staged, &target, &hex(BINARY), (true, false), &told);
        assert!(matches!(placed, Err(Placing::Stopped)));
        assert_eq!(fs::read(&target).unwrap(), b"old version");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    /// The access list of the security `descriptor`, as SDDL: well-known accounts by their short names, such as `LA`.
    #[cfg(windows)]
    fn sddl(descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR) -> String {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: `descriptor` is valid; the text the system allocates is freed below.
        unsafe {
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    std::ptr::null_mut(),
                ),
                0
            );
            let length = (0..).take_while(|&index| *text.add(index) != 0).count();
            let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            sddl
        }
    }

    /// The access list of the file at `path`, as SDDL.
    #[cfg(windows)]
    fn dacl(path: &Path) -> String {
        use std::os::windows::ffi::OsStrExt;

        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; the descriptor the system allocates is freed below.
        unsafe {
            let status = GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            );
            assert_eq!(status, 0);
            let text = sddl(descriptor);
            LocalFree(descriptor);
            text
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn on_windows_a_file_replaced_keeps_its_access_list_and_a_new_secret_one_is_kelpys_alone()
    {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("app.bin");
        fs::write(&target, b"old version").unwrap();
        let before = dacl(&target);
        let backups = tempfile::tempdir().unwrap();
        let staged = stage(dir.path(), BINARY);
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        run(&prepared, backups.path()).await.unwrap();
        assert_eq!(fs::read(&target).unwrap(), BINARY);
        // The same grants: who, and what. Whether an entry is inherited or was copied as one of the file's own
        // (Windows may do either), and the list's own flags such as "auto-inherited", grant nothing more.
        let grants = |sddl: &str| -> std::collections::BTreeSet<String> {
            sddl.split('(')
                .skip(1)
                .map(|entry| {
                    let fields: Vec<&str> = entry.trim_end_matches(')').split(';').collect();
                    let flags = fields
                        .get(1)
                        .map_or_else(String::new, |flags| flags.replace("ID", ""));
                    let mut fields: Vec<String> =
                        fields.iter().map(|field| (*field).to_owned()).collect();
                    if let Some(field) = fields.get_mut(1) {
                        *field = flags;
                    }
                    fields.join(";")
                })
                .collect()
        };
        let after = dacl(&target);
        assert_eq!(grants(&after), grants(&before), "{after} after {before}");
        assert!(!after.contains("D:P"), "{after}");

        let env = dir.path().join(".env");
        let staged = stage(dir.path(), b"KEY=new\n");
        let prepared = planned(&call(&env, &staged, 8, &hex(b"KEY=new\n")))
            .await
            .unwrap();
        run(&prepared, backups.path()).await.unwrap();
        // Kelpy's account alone, written as Windows writes it (the built-in Administrator is `LA`, for one).
        let alone = crate::private::OwnerOnly::new(false).unwrap();
        assert_eq!(dacl(&env), sddl(alone.as_ptr()));
        assert!(dacl(&env).starts_with("D:P(A;;FA;;;"), "{}", dacl(&env));
    }

    #[tokio::test]
    async fn replacing_a_file_too_large_to_back_up_always_asks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("disk.img");
        let file = fs::File::create(&target).unwrap();
        file.set_len(change::MAX_FILE + 1).unwrap();
        drop(file);
        let staged = stage(dir.path(), BINARY);
        let prepared = planned(&call(&target, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        assert_eq!(prepared.floor(), Some(NO_BACKUP));
        assert!(prepared.always_asks());
        // A file it may back up asks as any other.
        let small = dir.path().join("small.img");
        fs::write(&small, b"small").unwrap();
        let prepared = planned(&call(&small, &staged, BINARY.len() as u64, &hex(BINARY)))
            .await
            .unwrap();
        assert_eq!(prepared.floor(), None);
    }

    #[tokio::test]
    async fn replacing_a_file_that_may_hold_secrets_always_asks() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        let staged = stage(dir.path(), b"KEY=new\n");
        let arguments = call(&env, &staged, 8, &hex(b"KEY=new\n"));
        // A new one asks as any file does.
        let new = planned(&arguments).await.unwrap();
        assert_eq!(new.floor(), None);
        fs::write(&env, "KEY=old\n").unwrap();
        let replacing = planned(&arguments).await.unwrap();
        assert_eq!(replacing.floor(), Some(change::BLIND));
        assert!(replacing.always_asks());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_file_that_may_hold_secrets_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let (env, plain) = (dir.path().join(".env"), dir.path().join("plain.bin"));
        let backups = tempfile::tempdir().unwrap();
        for target in [&env, &plain] {
            let staged = stage(dir.path(), b"KEY=new\n");
            let prepared = planned(&call(target, &staged, 8, &hex(b"KEY=new\n")))
                .await
                .unwrap();
            run(&prepared, backups.path()).await.unwrap();
        }
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&env), 0o600);
        // Another new file gets the default permissions, as one written by any program.
        let reference = dir.path().join("reference");
        fs::write(&reference, "x").unwrap();
        assert_eq!(mode(&plain), mode(&reference));
    }

    #[test]
    fn a_plan_cannot_hold_an_upload() {
        let dir = tempfile::tempdir().unwrap();
        let staged = stage(dir.path(), BINARY);
        let plan = serde_json::json!({ "reason": "r", "goal": "g", "steps": [{ "tool": UPLOAD_FILE, "arguments": {
            "path": dir.path().join("a.bin"), "staged": staged, "size": BINARY.len(), "sha256": hex(BINARY) } }] });
        let error = Tools::new(Os::current())
            .prepare("propose_plan", &plan.to_string())
            .unwrap_err()
            .to_string();
        assert!(error.contains("only for a minion's clients"), "{error}");
        // Nor is it among the tools Kelpy's model gets.
        assert!(
            Tools::new(Os::current())
                .list()
                .iter()
                .all(|tool| tool.name != UPLOAD_FILE)
        );
    }

    #[test]
    fn sizes_read_as_people_say_them() {
        assert_eq!(shown_size(11), "11 bytes");
        assert_eq!(shown_size(1536), "1.5 KiB");
        assert_eq!(shown_size(1_258_291), "1.2 MiB");
        assert_eq!(shown_size(3 << 30), "3.0 GiB");
    }
}
