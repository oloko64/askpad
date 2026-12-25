//! Replacing files without leaving half of one behind.

use std::{
    fs::File,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use tempfile::NamedTempFile;

const ATTEMPTS: u32 = 10;
const PAUSE: Duration = Duration::from_millis(20);

/// Moves a finished temporary file to its place.
pub fn replace(mut file: NamedTempFile, path: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match file.persist(path) {
            Ok(_) => return Ok(()),
            // Windows refuses this while another program, such as a virus scanner,
            // has the old file open. That usually takes only a moment.
            Err(error)
                if cfg!(windows)
                    && error.error.kind() == ErrorKind::PermissionDenied
                    && attempt < ATTEMPTS =>
            {
                file = error.file;
                attempt += 1;
                thread::sleep(PAUSE);
            }
            Err(error) => return Err(error.error),
        }
    }
}

/// Makes sure that files survive a power failure. This can take seconds on a busy
/// disk, which must not freeze the window.
pub fn sync_later(paths: Vec<PathBuf>) {
    // Windows could not replace these files again while they are open here.
    if cfg!(windows) {
        return;
    }
    thread::spawn(move || {
        for path in paths {
            let _ = File::open(path).and_then(|file| file.sync_all());
        }
    });
}
