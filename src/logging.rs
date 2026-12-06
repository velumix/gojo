use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};

use crate::platform;

const MAX_RING_LINES: usize = 500;

struct LogState {
    to_stderr: bool,
    ring: VecDeque<String>,
}

static STATE: OnceLock<Mutex<LogState>> = OnceLock::new();

fn state() -> &'static Mutex<LogState> {
    STATE.get_or_init(|| {
        Mutex::new(LogState {
            to_stderr: false,
            ring: VecDeque::with_capacity(MAX_RING_LINES),
        })
    })
}

pub fn configure(to_stderr: bool) {
    if let Ok(mut guard) = state().lock() {
        guard.to_stderr = to_stderr;
    }
}

pub fn log_line(msg: impl AsRef<str>) {
    let ts = Local::now().format("%Y/%m/%d %H:%M:%S");
    let formatted = format!("{ts} {}", msg.as_ref());

    let to_stderr = if let Ok(mut guard) = state().lock() {
        if guard.ring.len() >= MAX_RING_LINES {
            guard.ring.pop_front();
        }
        guard.ring.push_back(formatted.clone());
        guard.to_stderr
    } else {
        false
    };

    if to_stderr {
        let _ = writeln!(std::io::stderr(), "{formatted}");
    }

    if let Some(path) = platform::log_file_path() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{formatted}");
        }
    }
}

pub fn recent_memory_lines() -> Vec<String> {
    if let Ok(guard) = state().lock() {
        guard.ring.iter().cloned().collect()
    } else {
        Vec::new()
    }
}

pub fn read_tail_lines(limit: usize) -> Result<(String, Vec<String>), String> {
    let path = platform::log_file_path().ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
    let path_str = path.display().to_string();
    let data = fs::read_to_string(&path)
        .map_err(|e| format!("Log file {path_str} could not be read: {e}"))?;
    let mut lines: Vec<String> = data
        .replace("\r\n", "\n")
        .lines()
        .map(|s| s.to_string())
        .collect();
    if limit > 0 && lines.len() > limit {
        lines = lines.split_off(lines.len() - limit);
    }
    Ok((path_str, lines))
}
