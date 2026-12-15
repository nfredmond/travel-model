//! One copy of the app per data folder.
//!
//! Two copies (two windows, or a window and `--serve`) that share a state
//! and cache folder would overwrite each other's settings and could write
//! the same partial download. The first copy to start takes an exclusive
//! lock on `<state folder>/instance.lock` and holds it until the process
//! ends; a later copy finds the lock taken and stays away from the folder.
//! The operating system releases the lock when the file closes, so a crash
//! or an ended process never leaves a stale lock behind.
//!
//! `--self-test` does not take the lock, so it works while the app runs.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

/// The lock file's name in the state folder.
pub const LOCK_FILE: &str = "instance.lock";

/// The held lock. Keep it for the life of the process.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Why the lock was not taken.
#[derive(Debug)]
pub enum LockError {
    /// Another process holds it.
    Held,
    /// The folder or the lock file could not be created or locked.
    Io(io::Error),
}

/// Kept as app state in a window that found the folder in use, so every
/// command answers with the message instead of touching the folder.
pub struct Busy(pub String);

/// Takes the lock for `state_dir`, creating the folder and the lock file if
/// needed. An existing lock file is opened without changing it.
pub fn acquire(state_dir: &Path) -> Result<InstanceLock, LockError> {
    std::fs::create_dir_all(state_dir).map_err(LockError::Io)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir.join(LOCK_FILE))
        .map_err(LockError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(LockError::Held),
        Err(TryLockError::Error(e)) => Err(LockError::Io(e)),
    }
}

/// What a planner sees when another copy holds the folder.
pub fn busy_message(state_dir: &Path) -> String {
    format!(
        "Another copy of the app is already using this data folder ({}). \
         Close it, or end the travel-model process, then start the app again.",
        state_dir.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-instance-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_second_lock_fails_while_the_first_is_held() {
        let dir = scratch("second").join("state");
        let first = acquire(&dir).expect("the first lock is taken");
        assert!(dir.join(LOCK_FILE).is_file());
        assert!(matches!(acquire(&dir), Err(LockError::Held)));
        // Still refused on a second try: the refusal does not disturb the lock.
        assert!(matches!(acquire(&dir), Err(LockError::Held)));
        drop(first);
        let again = acquire(&dir).expect("the lock is free after the first is dropped");
        drop(again);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn different_folders_do_not_block_each_other() {
        let root = scratch("separate");
        let a = acquire(&root.join("a")).unwrap();
        let b = acquire(&root.join("b")).unwrap();
        drop((a, b));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_existing_lock_file_is_left_as_it_is() {
        let dir = scratch("existing").join("state");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LOCK_FILE), b"left by an earlier run").unwrap();
        let lock = acquire(&dir).unwrap();
        drop(lock);
        assert_eq!(
            std::fs::read(dir.join(LOCK_FILE)).unwrap(),
            b"left by an earlier run"
        );
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn the_message_names_the_folder() {
        let m = busy_message(Path::new(r"C:\data\state"));
        assert!(m.contains(r"(C:\data\state)"), "{m}");
        assert!(m.starts_with("Another copy of the app is already using this data folder"));
        assert!(!m.contains('\u{2014}'));
    }
}
