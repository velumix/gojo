use std::path::PathBuf;
use std::process::{Child, Command};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns a Command configured to run hidden without flashing a console window on Windows.
pub fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Returns true when stdin is connected to an anonymous/named pipe (for example
/// when an MCP host like Claude, Cursor, Antigravity, or Codex launches gojo.exe).
pub fn is_stdin_pipe() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};

        unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return false;
            }
            GetFileType(h) == FILE_TYPE_PIPE
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Returns true if a Windows standard handle is already valid (pipe, disk file, or char/console).
#[cfg(windows)]
fn is_valid_std_handle(std_id: u32) -> bool {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows_sys::Win32::System::Console::GetStdHandle;

    unsafe {
        let h = GetStdHandle(std_id);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return false;
        }
        GetFileType(h) != FILE_TYPE_UNKNOWN
    }
}

/// Attaches a `#![windows_subsystem = "windows"]` process to its parent console
/// for interactive CLI commands, while preserving any redirected pipe/file handles.
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            AttachConsole, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        };

        let out_valid = is_valid_std_handle(STD_OUTPUT_HANDLE);
        let err_valid = is_valid_std_handle(STD_ERROR_HANDLE);
        if out_valid && err_valid {
            return;
        }
        unsafe {
            // If parent has a console and stdout/stderr weren't already redirected,
            // AttachConsole makes Rust's std::io::stdout()/stderr() write to it.
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Fast, zero-subprocess Windows check for whether a process with `process_name`
/// (case-insensitive, e.g. `"RobloxStudioBeta.exe"`) is currently running.
pub fn is_process_running(process_name: &str) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };

        let target = process_name.to_ascii_lowercase();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

            let mut found = false;
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let len = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    if exe.to_ascii_lowercase() == target {
                        found = true;
                        break;
                    }
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            found
        }
    }
    #[cfg(not(windows))]
    {
        let _ = process_name;
        false
    }
}

/// Terminates a child process and its entire process tree on Windows.
pub fn stop_process_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(windows)]
    {
        use std::process::Stdio;
        let _ = hidden_command("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Returns `%LOCALAPPDATA%\Gojo\gojo.log`.
pub fn log_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("Gojo").join("gojo.log"))
}

/// Opens a file, folder, or URL with the default OS handler.
pub fn open_with_shell(target: &str) -> Result<(), String> {
    if target.trim().is_empty() {
        return Err("empty target path".into());
    }
    open::that(target).map_err(|e| e.to_string())
}

/// Copies UTF-8 text to the system clipboard.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("open clipboard: {e}"))?;
    cb.set_text(text.to_owned())
        .map_err(|e| format!("set clipboard: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_check_finds_current_process() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().to_string();
        assert!(is_process_running(&name));
        assert!(!is_process_running("definitely_not_running_gojo_99999.exe"));
    }

    #[test]
    fn log_file_path_ends_with_gojo_log() {
        if let Some(p) = log_file_path() {
            assert_eq!(p.file_name().unwrap().to_string_lossy(), "gojo.log");
        }
    }
}
