//! Three-panel desktop layout shared by the shell pieces: the floating menu
//! bar on top, the rounded stage in the middle where windows live, and the
//! dock below. This module owns the panel geometry constants and the side
//! gutter reservations; rendering and lifecycle live in `three_panel`.
//!
//! The stage is the system work area. The menu bar and the dock already
//! reserve their strips through AppBars; this module reserves the narrow
//! strips on the left and right screen edges so windows maximize inside the
//! inset rounded stage instead of touching the screen edges.

use std::sync::atomic::{AtomicIsize, Ordering};

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, IDC_ARROW, IsWindowVisible, LoadCursorW,
            RegisterClassW, RegisterWindowMessageW, WINDOW_EX_STYLE, WNDCLASSW, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_POPUP,
        },
    },
    core::w,
};

use muelle_shell::appbar::{AppBar, Edge};

/// Gap between the screen edge, the floating bar / stage / dock, in logical
/// pixels at 96 DPI (8 DIP = 12 px at 150%).
pub const GAP_LOGICAL: f32 = 8.0;

/// Shared corner radius of the three floating panels (menu bar, stage, dock),
/// in logical pixels at 96 DPI. The dock computes its glass radius from this
/// same value so all three read as one family.
pub const SHELL_RADIUS_LOGICAL: f32 = 16.0;

/// The stage's corner radius, in logical pixels at 96 DPI.
pub const STAGE_RADIUS_LOGICAL: f32 = SHELL_RADIUS_LOGICAL;

const EDGE_CLASS: windows::core::PCWSTR = w!("MuelleStageEdge");

/// The dock's visual window handle: the wallpaper frame settles directly
/// below it in z-order so the dock and its hover growth stay on top.
static DOCK_VISUAL: AtomicIsize = AtomicIsize::new(0);
/// The primary status bar window. The dock stack is kept below it so the
/// bottom status bar wins hit-testing where the dock's invisible room overlaps it.
static MENUBAR: AtomicIsize = AtomicIsize::new(0);

/// Live multi-window preview window, kept above the menubar/dock stack.
static PREVIEW: AtomicIsize = AtomicIsize::new(0);


/// Records the dock's visual window handle (0 when gone).
pub fn set_dock_visual(hwnd: isize) {
    DOCK_VISUAL.store(hwnd, Ordering::Relaxed);
}

/// The dock's visual window handle, 0 while unknown.
pub fn dock_visual() -> isize {
    DOCK_VISUAL.load(Ordering::Relaxed)
}

/// Reserves the left and right stage gutters with two lightweight AppBar
/// windows. Dropping it releases both strips.
pub struct StageEdges {
    left_hwnd: HWND,
    right_hwnd: HWND,
    left: Option<AppBar>,
    right: Option<AppBar>,
}

impl StageEdges {
    /// Creates the two helper windows and reserves the side gutters.
    pub fn create(screen: RECT, scale: f32) -> Result<Self> {
        // SAFETY: creates two hidden tool windows on the dock UI thread.
        let (left_hwnd, right_hwnd) = unsafe { (create_edge_window()?, create_edge_window()?) };
        let mut edges = Self {
            left_hwnd,
            right_hwnd,
            left: None,
            right: None,
        };
        edges.ensure(screen, scale);
        Ok(edges)
    }

    /// (Re)applies the side gutters on `screen`. Cheap when nothing changed:
    /// `AppBar::reserve` skips the system call for an identical strip.
    pub fn ensure(&mut self, screen: RECT, scale: f32) {
        let thickness = ((GAP_LOGICAL * scale).round() as i32).max(1);
        let callback = edge_callback();
        if self.left.is_none() {
            self.left = AppBar::register(self.left_hwnd, callback);
        }
        if self.right.is_none() {
            self.right = AppBar::register(self.right_hwnd, callback);
        }
        if let Some(bar) = &mut self.left {
            bar.reserve(Edge::Left, screen, thickness);
        }
        if let Some(bar) = &mut self.right {
            bar.reserve(Edge::Right, screen, thickness);
        }
    }

    /// Forgets both cached reservations, so a work-area repair re-applies the
    /// side gutters even when their requested strips are unchanged.
    pub fn invalidate(&mut self) {
        if let Some(bar) = &mut self.left {
            bar.invalidate();
        }
        if let Some(bar) = &mut self.right {
            bar.invalidate();
        }
    }

    /// The left and right AppBar reservations, for work-area verification.
    pub fn appbars(&self) -> impl Iterator<Item = &muelle_shell::appbar::AppBar> {
        self.left.iter().chain(self.right.iter())
    }

    /// Drops cached strips and reserves them again against `screen`.
    pub fn reassert(&mut self, screen: RECT, scale: f32) {
        self.invalidate();
        self.ensure(screen, scale);
    }
}

impl Drop for StageEdges {
    fn drop(&mut self) {
        // Removing the AppBars first gives the work area back.
        self.left = None;
        self.right = None;
        // SAFETY: our own helper windows on the thread that owns them.
        unsafe {
            let _ = DestroyWindow(self.left_hwnd);
            let _ = DestroyWindow(self.right_hwnd);
        }
    }
}

fn edge_callback() -> u32 {
    // SAFETY: registering a private message name is side-effect free.
    unsafe { RegisterWindowMessageW(w!("MuelleStageAppBar")) }
}

unsafe fn create_edge_window() -> Result<HWND> {
    // SAFETY: registers a tiny hidden popup class and creates one window.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(edge_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: EDGE_CLASS,
            ..Default::default()
        });
        Ok(CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
            EDGE_CLASS,
            w!("MuelleStage"),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?)
    }
}

unsafe extern "system" fn edge_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: forwards everything (including AppBar notifications) to DefWindowProc.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
/// Records the primary status bar window handle (0 when gone).
pub fn set_menubar(hwnd: isize) {
    MENUBAR.store(hwnd, Ordering::Relaxed);
}

/// The primary status bar window handle, if it exists.
pub fn menubar_hwnd() -> Option<HWND> {
    let raw = MENUBAR.load(Ordering::Relaxed);
    (raw != 0).then(|| HWND(raw as *mut core::ffi::c_void))
}
/// Records the live preview window handle (0 when closed).
pub fn set_preview(hwnd: isize) {
    PREVIEW.store(hwnd, Ordering::Relaxed);
}

/// The live preview window handle, if one is open and visible.
pub fn preview_hwnd() -> Option<HWND> {
    let raw = PREVIEW.load(Ordering::Relaxed);
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: read-only liveness/visibility query on our own window handle.
    unsafe { IsWindowVisible(hwnd).as_bool() }.then_some(hwnd)
}