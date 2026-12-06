//! Single-instance protection for the Gojo Desktop App.
//!
//! The desktop app (and its tray watcher) must run at most once per user
//! session. A Win32 named mutex serializes launch attempts; a second
//! instance signals the first via `FindWindowW` / `SetForegroundWindow`
//! and exits instead of spawning a duplicate window, tray icon, or
//! supervisor loop.
//!
//! One-shot CLI helpers (`--doctor`, `--setup`, `--update`, `--logs`,
//! `--help`) and the MCP stdio proxy (`--mcp` / piped stdin) are exempt —
//! they must stay usable while the desktop app is open.

#[cfg(windows)]
pub const INSTANCE_MUTEX_NAME: &str = r"Local\GojoDesktopApp.SingleInstance.v1";
#[cfg(not(windows))]
pub const INSTANCE_MUTEX_NAME: &str = "gojo-desktop-single-instance";

#[cfg(windows)]
pub struct MutexGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows_sys::Win32::System::Threading::ReleaseMutex(self.handle);
            let _ = windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Try to become the single desktop instance.
///
/// Returns `Ok(Some(_guard))` when this process owns the desktop slot and
/// must keep the guard alive for its lifetime. Returns `Ok(None)` when
/// another Gojo desktop instance is already running.
#[cfg(windows)]
pub fn acquire() -> Result<Option<MutexGuard>, String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let name: Vec<u16> = OsStr::new(INSTANCE_MUTEX_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return Err(format!(
                "CreateMutex failed (win32 error {})",
                GetLastError()
            ));
        }
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        if already {
            let _ = CloseHandle(handle);
            return Ok(None);
        }
        Ok(Some(MutexGuard { handle }))
    }
}

#[cfg(not(windows))]
pub fn acquire() -> Result<Option<()>, String> {
    Ok(Some(()))
}

/// Bring the already-running Gojo desktop window to the foreground.
/// Returns true when a window was found and activated.
#[cfg(windows)]
pub fn focus_existing_window() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, FindWindowW, GetWindowTextW, IsWindowVisible, SetForegroundWindow,
        ShowWindow, SW_RESTORE, SW_SHOW, WNDENUMPROC,
    };
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    // Try FindWindowW with the egui/winit class name eframe registers.
    // eframe uses class name derived from app id; fallback is EnumWindows.
    let class: Vec<u16> = OsStr::new("egui")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let h_title = OsStr::new("Gojo");
        let title: Vec<u16> = h_title.encode_wide().chain(std::iter::once(0)).collect();
        let hwnd: HWND = FindWindowW(class.as_ptr(), title.as_ptr());
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_RESTORE);
            ShowWindow(hwnd, SW_SHOW);
            if SetForegroundWindow(hwnd) != 0 {
                return true;
            }
        }
    }

    // EnumWindows fallback: match on window title prefix "Gojo"
    unsafe {
        struct Finder {
            found: HWND,
        }

        unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
            if len > 0 {
                let slice = &buf[..len as usize];
                let s = String::from_utf16_lossy(slice);
                if s.starts_with("Gojo") {
                    let finder = &mut *(lparam as *mut Finder);
                    finder.found = hwnd;
                    return 0; // stop
                }
            }
            1
        }

        let mut finder = Finder { found: std::ptr::null_mut() };
        let cb: WNDENUMPROC = Some(enum_cb);
        EnumWindows(cb, &mut finder as *mut Finder as LPARAM);
        if !finder.found.is_null() {
            ShowWindow(finder.found, SW_RESTORE);
            ShowWindow(finder.found, SW_SHOW);
            return SetForegroundWindow(finder.found) != 0;
        }
    }

    false
}

#[cfg(not(windows))]
pub fn focus_existing_window() -> bool {
    false
}

/// True when any Gojo desktop process is already running in this session.
/// Pure probe — does not take the slot.
#[cfg(windows)]
pub fn is_another_instance_running() -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let name: Vec<u16> = OsStr::new(INSTANCE_MUTEX_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        let already = GetLastError() == ERROR_ALREADY_EXISTS;
        let _ = CloseHandle(handle);
        already
    }
}

#[cfg(not(windows))]
pub fn is_another_instance_running() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_name_is_namespaced() {
        assert!(INSTANCE_MUTEX_NAME.contains("Gojo"));
        assert!(INSTANCE_MUTEX_NAME.contains("SingleInstance"));
    }
}
