//! Plain-text record of transfers. Best-effort: a logging failure never fails a transfer.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub fn default_path() -> Option<PathBuf> {
    // Unit tests must never touch the user's real log.
    if cfg!(test) {
        return None;
    }
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("XDG_STATE_HOME")
        .or_else(|| var("HOME").map(|h| h.join(".local/state")))
        .or_else(|| var("LOCALAPPDATA"))
        .map(|dir| dir.join("copyzer/transfers.log"))
}

// An unplugged cable fails every remaining file; the first failures show the cause.
const MAX_FAIL_LINES: usize = 100;

pub struct TransferLog {
    file: Option<File>,
    failures: usize,
}

impl TransferLog {
    pub fn open(path: Option<&Path>) -> Self {
        let file = path.and_then(|path| {
            fs::create_dir_all(path.parent()?).ok()?;
            trim(path);
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(path).ok()
        });
        Self { file, failures: 0 }
    }

    pub fn fail(&mut self, message: &str) {
        self.failures += 1;
        if self.failures <= MAX_FAIL_LINES {
            self.line(&format!("FAIL {message}"));
        } else if self.failures == MAX_FAIL_LINES + 1 {
            self.line("further failures not listed");
        }
    }

    /// Appends one line and syncs it, so it survives a crash or power loss.
    pub fn line(&mut self, message: &str) {
        let Some(file) = &mut self.file else { return };
        // File names and tool output must not be able to forge extra log lines.
        let clean = message.replace(|c: char| c.is_control(), " ");
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = file.write_all(format!("{now} {clean}\n").as_bytes());
        let _ = file.sync_data();
    }
}

/// Keeps the newest half once the log passes the size limit.
fn trim(path: &Path) {
    if !fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        return;
    }
    if let Ok(bytes) = fs::read(path) {
        let tail = &bytes[bytes.len() - (MAX_LOG_BYTES / 2) as usize..];
        let start = tail.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
        let _ = fs::write(path, &tail[start..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_failures_keeping_the_first_and_the_end() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.log");
        let mut log = TransferLog::open(Some(&path));
        for i in 0..500 {
            log.fail(&format!("file{i}"));
        }
        log.line("END");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), MAX_FAIL_LINES + 2);
        assert!(text.contains("FAIL file0\n") && text.trim_end().ends_with("END"));
    }

    #[test]
    fn trims_and_keeps_one_line_per_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("t.log");
        fs::write(&path, "old line\n".repeat(200_000)).unwrap();
        TransferLog::open(Some(&path)).line("FAIL a\nEND forged");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.len() < MAX_LOG_BYTES as usize);
        assert!(text.ends_with("FAIL a END forged\n"));
        assert!(text.starts_with("old line\n"));
    }
}
