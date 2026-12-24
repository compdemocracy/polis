//! The probe's one scratch directory: where the reader writes the request
//! directories and the runner reads them, and which nothing outlives.
//!
//! The reader makes it (`--out`): a new directory, owner-only (`0700`),
//! whose parent belongs to the same user and is not writable by anyone else
//! (so never a shared directory such as `/tmp`), holding the mark
//! [`MARK`]. The request directories inside are readable by the container's
//! user (it reads them through its one mount), and by nobody else on the
//! host, who cannot enter the scratch. The reader clears the scratch on every
//! exit that hands no request over: a refusal, every run declined, a failure,
//! a caught signal.
//!
//! The runner takes only a request directory directly inside a marked,
//! owner-only scratch, and clears it on every exit after that (its line
//! written, a refusal, a failure, a caught signal); when the last request
//! directory is gone and the scratch holds nothing but its mark, the runner
//! removes the scratch too. So once every request has been run, nothing of
//! the run is left on disk.
//!
//! Shared with the probe's reader, which compiles this file into itself from
//! here (`polis-topic-probe-reader/src/shared.rs`).

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// The mark's name inside the scratch, and its bytes.
pub const MARK: &str = ".polis-topic-probe-scratch";
pub const MARK_TEXT: &str = "polis-topic-probe.scratch/1\n";
/// The scratch's own mode, and the request directories' and files' inside
/// it (the container's user reads them through the mount).
pub const SCRATCH_MODE: u32 = 0o700;
pub const DIR_MODE: u32 = 0o755;
pub const FILE_MODE: u32 = 0o644;

/// Why a directory cannot be the scratch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The path is already there.
    Exists,
    /// The parent is not a directory of the same user, or others may write
    /// in it.
    SharedParent,
    /// It could not be made.
    Unmade,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Exists => "the scratch directory already exists; give a new one",
            Refusal::SharedParent => {
                "the scratch directory's parent is not a directory of the same user that only that user may write in"
            }
            Refusal::Unmade => "the scratch directory could not be made",
        }
    }
}

/// Makes the scratch at `path`: owner-only, with its mark, in a parent of
/// the same user that no one else may write in. Nothing is left if it is
/// refused.
pub fn create(path: &Path) -> Result<(), Refusal> {
    if fs::symlink_metadata(path).is_ok() {
        return Err(Refusal::Exists);
    }
    let parent = match path.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => return Err(Refusal::SharedParent),
    };
    let Ok(above) = fs::metadata(parent) else {
        return Err(Refusal::SharedParent);
    };
    match DirBuilder::new().mode(SCRATCH_MODE).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(Refusal::Exists),
        Err(_) => return Err(Refusal::Unmade),
    }
    let made = (|| {
        let own = fs::symlink_metadata(path).map_err(|_| Refusal::Unmade)?;
        // The new directory is the user's own: its parent must be too.
        if !above.is_dir() || above.uid() != own.uid() || above.mode() & 0o022 != 0 {
            return Err(Refusal::SharedParent);
        }
        // The mode asked for, whatever the umask.
        fs::set_permissions(path, fs::Permissions::from_mode(SCRATCH_MODE))
            .map_err(|_| Refusal::Unmade)?;
        write_file(&path.join(MARK), MARK_TEXT.as_bytes(), 0o600).map_err(|_| Refusal::Unmade)
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(path);
    }
    made
}

/// A new file with `mode`, whatever the umask.
pub fn write_file(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// A new directory with `mode`, whatever the umask.
pub fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(mode).create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Whether `dir` is a scratch: an owner-only directory holding the mark.
pub fn is_scratch(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    let mark = dir.join(MARK);
    meta.is_dir()
        && meta.mode() & 0o077 == 0
        && fs::symlink_metadata(&mark).is_ok_and(|m| m.is_file())
        && fs::read(&mark).is_ok_and(|b| b == MARK_TEXT.as_bytes())
}

/// Whether `request` is a directory directly inside a scratch (the only
/// kind of directory the runner takes, and clears).
pub fn holds_request(request: &Path) -> bool {
    fs::symlink_metadata(request).is_ok_and(|m| m.is_dir())
        && request.parent().is_some_and(is_scratch)
}

/// Removes the scratch whole. True when it is gone.
pub fn clear(dir: &Path) -> bool {
    let _ = fs::remove_dir_all(dir);
    fs::symlink_metadata(dir).is_err()
}

/// Removes one request directory of a scratch, then the scratch itself if
/// it holds nothing else but its mark. True when the request directory is
/// gone.
pub fn clear_request(request: &Path) -> bool {
    let _ = fs::remove_dir_all(request);
    let gone = fs::symlink_metadata(request).is_err();
    if let Some(scratch) = request.parent()
        && is_scratch(scratch)
        && fs::read_dir(scratch).is_ok_and(|entries| {
            entries
                .filter_map(Result::ok)
                .all(|e| e.file_name() == MARK)
        })
    {
        let _ = fs::remove_file(scratch.join(MARK));
        let _ = fs::remove_dir(scratch);
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn place(test: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("scratch-{test}-{}-{nanos}", std::process::id()));
        match make_dir(&dir, 0o700) {
            Ok(()) => dir,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn a_scratch_is_owner_only_and_marked_and_its_last_request_takes_it_away() {
        let base = place("made");
        let scratch = base.join("out");
        assert_eq!(create(&scratch), Ok(()));
        assert_eq!(create(&scratch), Err(Refusal::Exists));
        let mode = fs::metadata(&scratch)
            .map(|m| m.mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o700);
        assert!(is_scratch(&scratch));
        for name in ["a", "b"] {
            assert!(make_dir(&scratch.join(name), DIR_MODE).is_ok());
            assert!(holds_request(&scratch.join(name)));
        }
        assert!(clear_request(&scratch.join("a")));
        assert!(scratch.exists(), "one request is still there");
        assert!(clear_request(&scratch.join("b")));
        assert!(!scratch.exists(), "the scratch outlived its last request");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_shared_parent_or_an_unmarked_directory_is_never_a_scratch() {
        let base = place("shared");
        let shared = base.join("shared");
        assert!(make_dir(&shared, 0o777).is_ok());
        assert_eq!(create(&shared.join("out")), Err(Refusal::SharedParent));
        assert!(!shared.join("out").exists(), "a refused scratch was left");
        let plain = base.join("plain");
        assert!(make_dir(&plain, 0o700).is_ok());
        assert!(make_dir(&plain.join("r"), DIR_MODE).is_ok());
        assert!(!holds_request(&plain.join("r")));
        let _ = fs::remove_dir_all(&base);
    }
}
