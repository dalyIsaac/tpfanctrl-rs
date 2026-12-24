//! Changing a file so that nothing can be lost, whatever goes wrong meanwhile.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform;

/// How long to wait for other programs that have the file open. The fan has to wait, too.
const PATIENCE: Duration = Duration::from_millis(500);

/// Either succeeds or leaves the old file as it is, even if the system crashes meanwhile.
pub fn replace_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    replace_with(
        path,
        contents,
        platform::replace_file,
        platform::is_file_busy,
    )
}

/// Brings the old file back if it got lost between the two steps of [`platform::replace_file`],
/// which takes a crash, or another program that has the file open for long.
pub fn restore(path: &Path) -> io::Result<()> {
    let backup = with_suffix(path, ".tmp-old");
    if is_missing(path) && !is_missing(&backup) {
        fs::rename(backup, path)?;
    }
    Ok(())
}

/// Like [`restore`], before a file is read, and reports whether that was necessary. Otherwise
/// removes the backup: it must not come back when the user deletes the file on purpose.
pub fn recover(path: &Path) -> io::Result<bool> {
    let was_missing = is_missing(path);
    restore(path)?;
    let restored = was_missing && !is_missing(path);
    if !was_missing {
        let _ = remove(&with_suffix(path, ".tmp-old"));
    }
    Ok(restored)
}

/// The file that a link refers to, even if that is missing, or `path` itself.
pub fn resolve(path: &Path) -> PathBuf {
    if let Ok(path) = fs::canonicalize(path) {
        return path;
    }
    let mut path = path.to_path_buf();
    // Links can refer to each other in a circle.
    for _ in 0..32 {
        let Ok(target) = fs::read_link(&path) else {
            break;
        };
        // An absolute target replaces the directory.
        path = path.parent().unwrap_or(Path::new("")).join(target);
    }
    path
}

/// `replace` puts its first argument in the place of the second. It may move that to the third.
fn replace_with(
    path: &Path,
    contents: &[u8],
    mut replace: impl FnMut(&Path, &Path, &Path) -> io::Result<()>,
    is_busy: impl Fn(&io::Error) -> bool,
) -> io::Result<()> {
    let permissions = fs::metadata(path)?.permissions();
    if permissions.readonly() {
        // This could be circumvented, but somebody wants the file to stay as it is.
        return Err(io::Error::other("the file is read-only"));
    }
    let temporary = with_suffix(path, ".tmp");
    let backup = with_suffix(path, ".tmp-old");
    let deadline = Instant::now() + PATIENCE;

    // The old file is there, so this one is not needed any more.
    retry(deadline, &is_busy, || remove(&backup))?;
    // Nothing that is there already is written to: it could be a link to another file.
    let mut file = retry(deadline, &is_busy, || {
        remove(&temporary)?;
        File::create_new(&temporary)
    })?;
    let write = || {
        file.write_all(contents)?;
        if cfg!(not(windows)) {
            file.set_permissions(permissions)?;
        }
        file.sync_all()
    };
    let written = write();
    drop(file); // Windows does not move open files
    let result = written.and_then(|()| {
        retry(deadline, &is_busy, || {
            restore(path)?;
            replace(&temporary, path, &backup).inspect_err(|_| {
                let _ = restore(path);
            })
        })
    });
    let Err(error) = result else {
        // If this fails, it is done the next time.
        let _ = retry(deadline, &is_busy, || remove(&backup));
        return Ok(());
    };
    let _ = remove(&temporary);
    if is_missing(path) && !is_missing(&backup) {
        let message = format!("{error}. The file is now {}", backup.display());
        return Err(io::Error::other(message));
    }
    Err(error)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = OsString::from(path);
    path.push(suffix);
    path.into()
}

/// Not merely inaccessible.
fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn retry<T>(
    deadline: Instant,
    is_busy: impl Fn(&io::Error) -> bool,
    mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    loop {
        match attempt() {
            Err(error) if is_busy(&error) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A folder with a file in it.
    struct Fixture {
        dir: PathBuf,
        file: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let n = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("tpfanctrl-replace-{}-{n}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("a.ini");
            fs::write(&file, "old").unwrap();
            Self { dir, file }
        }

        /// The file has these contents, and there is no other.
        #[track_caller]
        fn check(&self, contents: &str) {
            assert_eq!(fs::read_to_string(&self.file).unwrap(), contents);
            let names: Vec<_> = fs::read_dir(&self.dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, ["a.ini"]);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn busy() -> io::Error {
        io::ErrorKind::ResourceBusy.into()
    }

    fn is_busy(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::ResourceBusy
    }

    #[test]
    fn replaces_and_leaves_nothing_behind() {
        let f = Fixture::new();
        for new in ["new", "", "longer than before"] {
            replace_file(&f.file, new.as_bytes()).unwrap();
            f.check(new);
        }
    }

    #[test]
    fn leftovers_do_not_matter() {
        let f = Fixture::new();
        fs::write(f.dir.join("a.ini.tmp"), "a longer leftover").unwrap();
        fs::write(f.dir.join("a.ini.tmp-old"), "older").unwrap();
        replace_file(&f.file, b"new").unwrap();
        f.check("new");
    }

    #[cfg(unix)]
    #[test]
    fn does_not_write_through_a_planted_link() {
        let f = Fixture::new();
        let other = Fixture::new();
        for name in ["a.ini.tmp", "a.ini.tmp-old"] {
            std::os::unix::fs::symlink(&other.file, f.dir.join(name)).unwrap();
        }
        replace_file(&f.file, b"new").unwrap();
        f.check("new");
        other.check("old");
    }

    #[test]
    fn a_folder_is_not_replaced() {
        let f = Fixture::new();
        let folder = f.dir.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file"), "").unwrap();
        replace_file(&folder, b"new").unwrap_err();
        assert!(folder.join("file").exists());
        fs::remove_dir_all(folder).unwrap();
        f.check("old");
    }

    #[test]
    fn a_read_only_file_stays() {
        let f = Fixture::new();
        let writable = fs::metadata(&f.file).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&f.file, read_only).unwrap();
        let error = replace_file(&f.file, b"new").unwrap_err();
        assert!(error.to_string().contains("read-only"), "{error}");
        f.check("old");
        assert!(fs::metadata(&f.file).unwrap().permissions().readonly());
        fs::set_permissions(&f.file, writable).unwrap();
    }

    #[test]
    fn waits_for_other_programs_but_not_for_long() {
        let f = Fixture::new();
        let mut attempts = 0;
        let replace = |new: &Path, path: &Path, _: &Path| {
            attempts += 1;
            if attempts < 4 {
                return Err(busy());
            }
            fs::rename(new, path)
        };
        replace_with(&f.file, b"new", replace, is_busy).unwrap();
        f.check("new");

        let start = Instant::now();
        replace_with(&f.file, b"newer", |_, _, _| Err(busy()), is_busy).unwrap_err();
        let waited = start.elapsed();
        assert!(waited >= PATIENCE, "{waited:?}");
        assert!(waited < Duration::from_secs(3), "{waited:?}");
        f.check("new");
    }

    #[test]
    fn other_errors_are_final() {
        let f = Fixture::new();
        let mut attempts = 0;
        let replace = |_: &Path, _: &Path, _: &Path| {
            attempts += 1;
            Err(io::ErrorKind::StorageFull.into())
        };
        replace_with(&f.file, b"new", replace, is_busy).unwrap_err();
        assert_eq!(attempts, 1);
        f.check("old");
    }

    /// `ReplaceFileW` can fail after it has moved the old file away.
    #[test]
    fn the_old_file_comes_back_if_only_the_first_step_works() {
        let f = Fixture::new();
        let mut attempts = 0;
        let mut replace = |new: &Path, path: &Path, backup: &Path| {
            attempts += 1;
            assert_eq!(fs::read(path).unwrap(), b"old", "attempt {attempts}");
            fs::rename(path, backup)?;
            if attempts % 2 == 1 {
                return Err(busy());
            }
            fs::rename(new, path)
        };
        replace_with(&f.file, b"new", &mut replace, |_| false).unwrap_err();
        f.check("old");
        attempts = 0;
        let replace = |new: &Path, path: &Path, backup: &Path| {
            attempts += 1;
            fs::rename(path, backup)?;
            if attempts == 1 {
                return Err(busy());
            }
            fs::rename(new, path)
        };
        replace_with(&f.file, b"new", replace, is_busy).unwrap();
        f.check("new");
    }

    #[test]
    fn an_old_backup_does_not_come_back() {
        let f = Fixture::new();
        let backup = f.dir.join("a.ini.tmp-old");
        fs::write(&backup, "older").unwrap();
        assert!(!recover(&f.file).unwrap());
        assert!(!backup.exists());
        fs::rename(&f.file, &backup).unwrap();
        assert!(recover(&f.file).unwrap());
        fs::remove_file(&f.file).unwrap();
        assert!(!recover(&f.file).unwrap());
        assert!(!f.file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn resolves_links_to_missing_files() {
        let f = Fixture::new();
        let link = f.dir.join("link.ini");
        std::os::unix::fs::symlink("a.ini", &link).unwrap();
        assert_eq!(resolve(&link), fs::canonicalize(&f.file).unwrap());
        let second = f.dir.join("second.ini");
        std::os::unix::fs::symlink("link.ini", &second).unwrap();
        fs::remove_file(&f.file).unwrap();
        assert_eq!(resolve(&link), f.file);
        assert_eq!(resolve(&second), f.file);
        assert_eq!(resolve(&f.file), f.file);
    }

    #[test]
    fn restores_a_file_only_if_it_is_missing() {
        let f = Fixture::new();
        let backup = f.dir.join("a.ini.tmp-old");
        restore(&f.file).unwrap();
        f.check("old");
        fs::write(&backup, "older").unwrap();
        restore(&f.file).unwrap();
        assert_eq!(fs::read(&f.file).unwrap(), b"old");
        fs::rename(&f.file, &backup).unwrap();
        restore(&f.file).unwrap();
        f.check("old");
        fs::remove_file(&f.file).unwrap();
        restore(&f.file).unwrap();
        assert!(!f.file.exists());
    }

    #[cfg(windows)]
    mod windows {
        use super::*;
        use std::os::windows::fs::OpenOptionsExt;
        use std::process::Command;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        fn icacls(file: &Path, arguments: &[&str]) -> String {
            let output = Command::new("icacls")
                .arg(file)
                .args(arguments)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            // The first entry is in the same line as the path.
            String::from_utf8_lossy(&output.stdout).replace(&*file.to_string_lossy(), "")
        }

        #[test]
        fn keeps_permissions_and_streams() {
            let f = Fixture::new();
            // "Anonymous logon", which no folder mentions by itself.
            icacls(&f.file, &["/grant", "*S-1-5-7:(R)"]);
            let mut stream = OsString::from(&f.file);
            stream.push(":note");
            fs::write(&stream, "kept").unwrap();
            let explicit = |text: &str| -> Vec<String> {
                let lines = text.lines().map(str::trim);
                let entries = lines.filter(|l| l.contains(":(") && !l.contains("(I)"));
                entries.map(String::from).collect()
            };
            let before = explicit(&icacls(&f.file, &[]));
            assert!(!before.is_empty());

            replace_file(&f.file, b"new").unwrap();
            f.check("new");
            let after = explicit(&icacls(&f.file, &[]));
            assert!(
                before.iter().all(|e| after.contains(e)),
                "{before:?} {after:?}"
            );
            assert_eq!(fs::read(&stream).unwrap(), b"kept");
        }

        /// Without permission to delete, as some programs do.
        fn hold(file: &Path) -> File {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(file)
                .unwrap()
        }

        #[test]
        fn waits_until_the_file_is_closed() {
            let f = Fixture::new();
            let held = hold(&f.file);
            let holder = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                drop(held);
            });
            replace_file(&f.file, b"new").unwrap();
            holder.join().unwrap();
            f.check("new");
        }

        #[test]
        fn gives_up_if_the_file_stays_open() {
            let f = Fixture::new();
            let held = hold(&f.file);
            let start = Instant::now();
            replace_file(&f.file, b"new").unwrap_err();
            assert!(start.elapsed() < Duration::from_secs(3));
            f.check("old");
            drop(held);
            replace_file(&f.file, b"new").unwrap();
            f.check("new");
        }
    }
}
