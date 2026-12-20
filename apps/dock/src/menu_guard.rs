//! One-shot guard for tray-icon context menus.
//!
//! Muelle's shell windows are topmost and the dock re-asserts that on every
//! composition commit. Context menus owned by tray applications can therefore
//! end up underneath the top bar / stage / dock. Right-clicking a tray icon
//! starts a short-lived worker that snapshots visible top-level windows before
//! the menu is requested, looks for the newly shown menu, raises it above the
//! shell and keeps the shell stack anchored below it until the menu closes.
//! When no tray menu is open there are no timers, threads or hooks.

use std::{
    collections::HashSet,
    sync::atomic::{AtomicIsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM},
        System::Threading::GetCurrentProcessId,
        UI::WindowsAndMessaging::{
            EnumWindows, GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, GetClassNameW,
            GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
            HWND_TOPMOST, IsWindow, IsWindowVisible, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_CAPTION, WS_EX_TRANSPARENT,
        },
    },
    core::BOOL,
};

/// HWND of the tray context menu currently owning the top of the shell stack.
static ACTIVE_MENU: AtomicIsize = AtomicIsize::new(0);
/// The menu the shell stack must stay below, if one is open and visible.
pub(crate) fn top_anchor() -> Option<HWND> {
    let raw = ACTIVE_MENU.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: Both calls accept arbitrary window handles and only query state.
    if unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() } {
        Some(hwnd)
    } else {
        None
    }
}

/// Whether a guarded tray context menu is currently on screen.
pub(crate) fn active_menu() -> bool {
    top_anchor().is_some()
}

/// Call immediately before asking a tray button to show its context menu.
pub(crate) fn begin() {
    let before = visible_top_level();
    // A single short worker per right-click. It exits as soon as the menu
    // closes (or after 1.5 s if the app never shows one).
    let _ = thread::Builder::new()
        .name("muelle-tray-menu".into())
        .spawn(move || guard(before));
}

fn visible_top_level() -> HashSet<isize> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` points to the HashSet owned by the caller below.
        let set = unsafe { &mut *(data.0 as *mut HashSet<isize>) };
        // SAFETY: Read-only query on a live HWND supplied by EnumWindows.
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            set.insert(hwnd.0 as isize);
        }
        BOOL(1)
    }
    let mut set = HashSet::with_capacity(64);
    // SAFETY: The callback only touches `set`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut set as *mut _ as isize));
    }
    set
}

fn guard(before: HashSet<isize>) {
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut found = None;
    while Instant::now() < deadline {
        if let Some(menu) = find_new_menu(&before) {
            // SAFETY: Cross-process z-order change with no activation/size move.
            unsafe {
                let _ = SetWindowPos(
                    menu,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            ACTIVE_MENU.store(menu.0 as isize, Ordering::Release);
            found = Some(menu);
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    let Some(menu) = found else {
        return;
    };
    loop {
        thread::sleep(Duration::from_millis(80));
        // SAFETY: Read-only lifetime/visibility queries on the menu handle.
        let alive = unsafe { IsWindow(Some(menu)).as_bool() && IsWindowVisible(menu).as_bool() };
        if !alive {
            break;
        }
        if shell_above(menu) {
            // SAFETY: Same cross-process topmost raise as above.
            unsafe {
                let _ = SetWindowPos(
                    menu,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }
    let _ = ACTIVE_MENU.compare_exchange(
        menu.0 as isize,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

/// Whether any visible Muelle window sits above `menu` in the topmost band.
fn shell_above(menu: HWND) -> bool {
    let me = unsafe { GetCurrentProcessId() };
    let mut current = menu;
    loop {
        // SAFETY: Z-order traversal from a live HWND; GW_HWNDPREV ends in an error.
        let Ok(previous) = (unsafe { GetWindow(current, GW_HWNDPREV) }) else {
            return false;
        };
        if previous.0.is_null() {
            return false;
        }
        // SAFETY: Read-only queries on another live top-level window.
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(previous, Some(&mut pid));
        }
        if pid == me && unsafe { IsWindowVisible(previous).as_bool() } {
            return true;
        }
        current = previous;
    }
}

fn find_new_menu(before: &HashSet<isize>) -> Option<HWND> {
    struct Lookup<'a> {
        before: &'a HashSet<isize>,
        me: u32,
        screen_w: i32,
        screen_h: i32,
        system_menu: Option<HWND>,
        other: Option<HWND>,
    }
    unsafe extern "system" fn inspect(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` points to Lookup owned by find_new_menu below.
        let lookup = unsafe { &mut *(data.0 as *mut Lookup<'_>) };
        // SAFETY: Read-only queries on an HWND supplied by EnumWindows.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || lookup.before.contains(&(hwnd.0 as isize)) {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == lookup.me {
                return BOOL(1);
            }
            let mut class_buf = [0u16; 128];
            let class_len = GetClassNameW(hwnd, &mut class_buf) as usize;
            let class = String::from_utf16_lossy(&class_buf[..class_len]);
            if matches!(
                class.as_str(),
                "tooltips_class32"
                    | "SysShadow"
                    | "ForegroundStaging"
                    | "Windows.UI.Core.CoreWindow"
                    | "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "TaskListThumbnailWnd"
                    | "XamlExplorerHostIslandWindow"
                    | "MultitaskingViewFrame"
                    | "Default IME"
                    | "MSCTFIME UI"
            ) {
                return BOOL(1);
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let exstyle = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            // Menus are borderless popups: no caption, not click-through and not
            // a full-screen shell overlay.
            if style & WS_CAPTION.0 == WS_CAPTION.0
                || exstyle & WS_EX_TRANSPARENT.0 != 0
            {
                return BOOL(1);
            }
            let mut rect = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return BOOL(1);
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width < 40
                || height < 16
                || width as i64 * height as i64
                    > lookup.screen_w as i64 * lookup.screen_h as i64 * 6 / 10
            {
                return BOOL(1);
            }
            if class == "#32768" {
                if lookup.system_menu.is_none() {
                    lookup.system_menu = Some(hwnd);
                }
            } else if lookup.other.is_none() {
                lookup.other = Some(hwnd);
            }
        }
        BOOL(1)
    }
    let mut lookup = Lookup {
        before,
        me: unsafe { GetCurrentProcessId() },
        screen_w: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1),
        screen_h: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1),
        system_menu: None,
        other: None,
    };
    // SAFETY: The callback only touches `lookup`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(inspect), LPARAM(&mut lookup as *mut _ as isize));
    }
    lookup.system_menu.or(lookup.other)
}