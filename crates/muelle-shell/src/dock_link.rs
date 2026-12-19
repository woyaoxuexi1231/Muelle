//! How other Muelle processes talk to the running dock.

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            FindWindowW, IsIconic, PostMessageW, RegisterWindowMessageW, SPI_SETDESKWALLPAPER,
            WM_SETTINGCHANGE,
        },
    },
    core::{PCWSTR, w},
};

pub const DOCK_WINDOW_CLASS: PCWSTR = w!("MuelleWindow");
/// Name of the registered window message meaning "the configuration file changed".
pub const CONFIG_CHANGED: PCWSTR = w!("Muelle.ConfigChanged");
/// A direct selection in Settings requests a finite preview after reloading.
pub const PREVIEW_MASCOT: usize = 1;
/// `true` if a dock is running in this session.
#[must_use]
pub fn is_running() -> bool {
    // SAFETY: Read-only window lookup.
    unsafe { FindWindowW(DOCK_WINDOW_CLASS, None).is_ok() }
}

/// Tells the dock, if it is running, to reload its configuration. A window
/// message instead of a file watcher: the dock spends nothing while idle.
pub fn notify_config_changed() {
    notify_config_changed_with_preview(false);
}

/// Like `notify_config_changed`, with an explicit selection preview. No
/// character or pointer crosses processes; the saved config stays authoritative.
pub fn notify_config_changed_with_preview(preview_mascot: bool) {
    // SAFETY: Looks up a window and posts a message without associated data.
    unsafe {
        if let Ok(dock) = FindWindowW(DOCK_WINDOW_CLASS, None) {
            let message = RegisterWindowMessageW(CONFIG_CHANGED);
            let _ = PostMessageW(
                Some(dock),
                message,
                WPARAM(if preview_mascot { PREVIEW_MASCOT } else { 0 }),
                LPARAM(0),
            );
        }
    }
}

/// Name of the registered message asking the dock to activate a window (one
/// HWND per message in `lParam`). The launcher/search process uses it so an
/// app opened from there restores minimized windows with the same genie flight
/// as a click on its Dock icon.
pub const ACTIVATE_WINDOW: PCWSTR = w!("Muelle.ActivateWindow");

/// Asks the running dock to activate `windows` (front to back). Returns false
/// when no dock answered so callers can fall back to direct activation.
pub fn activate_windows(windows: &[isize]) -> bool {
    // SAFETY: Window handles are session-wide; no pointers cross processes.
    unsafe {
        let target = windows
            .iter()
            .copied()
            .find(|&window| !IsIconic(HWND(window as *mut _)).as_bool())
            .or_else(|| windows.first().copied());
        let Some(target) = target else {
            return false;
        };
        let Ok(dock) = FindWindowW(DOCK_WINDOW_CLASS, None) else {
            return false;
        };
        let message = RegisterWindowMessageW(ACTIVATE_WINDOW);
        PostMessageW(Some(dock), message, WPARAM(0), LPARAM(target)).is_ok()
    }
}
/// Refreshes Muelle's backdrop after a successful wallpaper change. Posting
/// only to our window neither waits for nor wakes unrelated applications.
pub fn notify_wallpaper_changed() {
    // SAFETY: No pointers or borrowed data cross the process boundary.
    unsafe {
        if let Ok(dock) = FindWindowW(DOCK_WINDOW_CLASS, None) {
            let _ = PostMessageW(
                Some(dock),
                WM_SETTINGCHANGE,
                WPARAM(SPI_SETDESKWALLPAPER.0 as usize),
                LPARAM(0),
            );
        }
    }
}
