//! Tray > "Save diagnostics": one text file to send when a panel goes dark.
//!
//! The file holds, in this order: when it was made and which version is running, what each panel side
//! is doing now (connected on which port, or why it is missing), Windows' status for every Framework
//! USB device (working, or its Device Manager problem code), every serial port Windows lists, and the
//! end of the monitor's log (the older log file first, then the current one). It is written next to
//! the log, in %LOCALAPPDATA%\WhiteRabbit, and the tray then shows it in Explorer.
//!
//! `build` only joins text, so it is tested without Windows; `save` (Windows only) gathers the parts.

use std::path::{Path, PathBuf};

/// How many lines from the end of the log go into the file: about two weeks of normal use, and
/// small enough (well under 1 MB) to attach anywhere.
pub const LOG_LINES: usize = 4000;

/// The last `max` lines of the given files read as one log (older file first). Missing files are
/// skipped.
pub fn log_tail(files: &[PathBuf], max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for f in files {
        if let Ok(bytes) = std::fs::read(f) {
            lines.extend(String::from_utf8_lossy(&bytes).lines().map(str::to_string));
        }
    }
    let skip = lines.len().saturating_sub(max);
    lines.split_off(skip)
}

/// The whole diagnostics text. `when` and `version` go in the heading; `panels` is
/// `Panels::diagnostics` (or a note that the panels aren't set up yet); `log` is the log's last lines.
pub fn build(when: &str, version: &str, panels: &str, log: &[String]) -> String {
    let mut out = format!("White Rabbit diagnostics\nMade: {when}\nVersion: {version}\n\n");
    out.push_str("== LED panels ==\n");
    out.push_str(panels);
    out.push_str(&format!("\n== Log (last {} lines) ==\n", log.len()));
    for line in log {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// This copy's version, for the heading: the VERSION file next to the exe if there is one, else the
/// release version the build was given, else "test build".
fn version() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| std::fs::read_to_string(exe.with_file_name("VERSION")).ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| option_env!("WHITE_RABBIT_VERSION").filter(|v| !v.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "test build".to_string())
}

/// Writes the diagnostics file into `dir` and returns its path. `panels` is the panels' report.
pub fn save(dir: &Path, log_file: &Path, panels: &str) -> std::io::Result<PathBuf> {
    let now = chrono::Local::now();
    let old = wr_core::log::old_path(log_file);
    let log = log_tail(&[old, log_file.to_path_buf()], LOG_LINES);
    let text = build(&now.format("%Y-%m-%d %H:%M:%S").to_string(), &version(), panels, &log);
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("WhiteRabbit-diagnostics-{}.txt", now.format("%Y%m%d-%H%M%S")));
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Proves the log tail reads the old file before the current one and keeps only the last lines.
    #[test]
    fn log_tail_keeps_the_newest_lines_in_order() {
        let dir = std::env::temp_dir().join(format!("wr-diag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, cur) = (dir.join("a.log.1"), dir.join("a.log"));
        std::fs::write(&old, "1\n2\n3\n").unwrap();
        std::fs::write(&cur, "4\n5\n").unwrap();
        assert_eq!(log_tail(&[old.clone(), cur.clone()], 3), ["3", "4", "5"]);
        assert_eq!(log_tail(&[dir.join("missing"), cur], 10), ["4", "5"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Proves the file has its heading, the panels' report and the log, in that order.
    #[test]
    fn build_puts_the_parts_in_order() {
        let text = build("2026-11-30 13:59:31", "1.6", "The left panel is missing: x\n", &["line".to_string()]);
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s} missing from {text}"));
        assert!(at("Made: 2026-11-30 13:59:31") < at("== LED panels =="));
        assert!(at("The left panel is missing") < at("== Log (last 1 lines) =="));
        assert!(at("== Log") < at("line\n"));
    }
}
