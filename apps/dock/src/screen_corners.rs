//! Rounded screen-corner overlays.
//!
//! While Muelle runs, its menu bar and dock own the topmost band, so a
//! separate screen-corner utility (like Roundly) is covered by them. The dock
//! therefore paints the masks itself: four tiny layered popup windows, one per
//! screen corner, each carrying an anti-aliased quarter-circle mask committed
//! with `UpdateLayeredWindow`. They are click-through, never take focus, and
//! are raised together with the dock's own topmost stack.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, DIB_RGB_COLORS, GetDC,
            HBITMAP, HDC, HGDIOBJ, ReleaseDC, SelectObject,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW,
            LoadCursorW, MA_NOACTIVATE, RegisterClassW, SWP_HIDEWINDOW, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ULW_ALPHA,
            UpdateLayeredWindow, WINDOW_EX_STYLE, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
        },
    },
    core::w,
};

const CORNER_CLASS: windows::core::PCWSTR = w!("MuelleScreenCorner");

/// Match the three-zone shell radius so screen corners and stage corners
/// share the same angle.
const RADIUS_LOGICAL: f32 = super::stage::STAGE_RADIUS_LOGICAL;

const CORNER_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_NOACTIVATE.0,
);

const CORNERS: usize = 4;

/// Raw handles of the live corner masks, so other modules of the dock (the
/// menu bar's own `place`) can keep them above their topmost windows without
/// reaching into the `App` state.
static CORNER_HWNDS: [AtomicIsize; CORNERS] = [const { AtomicIsize::new(0) }; CORNERS];

/// Re-asserts every live corner mask at the top of the topmost band. Safe to
/// call from any code running on the dock UI thread.
pub fn raise_above() {
    // The capture overlay owns the topmost band while it is active; raising
    // the corner masks above it would leave dark dots over the screenshot UI.
    let capture = muelle_shell::tracker::foreground_is_capture_overlay();
    if !capture {
        for slot in &CORNER_HWNDS {
            let raw = slot.load(Ordering::Relaxed);
            if raw == 0 {
                continue;
            }
            let hwnd = HWND(raw as *mut c_void);
            // SAFETY: the handle was stored by `ScreenCorners::create` on this
            // thread and cleared on drop; SWP_NOREDRAW keeps the mask content.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW,
                );
            }
        }
    }
    crate::three_panel::settle();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    const ALL: [Corner; CORNERS] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    /// Centre of the rounding arc in the mask window's own coordinates: the
    /// corner of the window farthest from the screen corner it covers.
    fn arc_center(self, side: f32) -> (f32, f32) {
        match self {
            Corner::TopLeft => (side, side),
            Corner::TopRight => (0.0, side),
            Corner::BottomLeft => (side, 0.0),
            Corner::BottomRight => (0.0, 0.0),
        }
    }
}

/// Four layered corner masks owned by the dock UI thread.
pub struct ScreenCorners {
    windows: [HWND; CORNERS],
    /// Physical side of the masks the windows currently carry; 0 before the first paint.
    side: i32,
    screen: RECT,
    shown: bool,
}

impl ScreenCorners {
    pub fn create() -> Result<Self> {
        let mut windows = [HWND::default(); CORNERS];
        // SAFETY: registers a lightweight popup class once per process and
        // creates four owned, hidden layered windows on the dock UI thread.
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(corner_wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: CORNER_CLASS,
                ..Default::default()
            });
            for slot in &mut windows {
                let hwnd = CreateWindowExW(
                    CORNER_EX_STYLE,
                    CORNER_CLASS,
                    w!("Muelle"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )?;
                *slot = hwnd;
            }
            for (slot, hwnd) in CORNER_HWNDS.iter().zip(windows) {
                slot.store(hwnd.0 as isize, Ordering::Relaxed);
            }
        }
        Ok(Self {
            windows,
            side: 0,
            screen: RECT::default(),
            shown: false,
        })
    }

    /// Places the four masks on the corners of `screen` (physical pixels).
    /// Hides them while `visible` is false (for example under a full-screen app).
    pub fn sync(&mut self, screen: RECT, scale: f32, visible: bool) -> Result<()> {
        if !visible {
            if self.shown {
                for hwnd in &self.windows {
                    // SAFETY: our live windows on the dock UI thread.
                    unsafe {
                        let _ = SetWindowPos(
                            *hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW,
                        );
                    }
                }
                self.shown = false;
            }
            return Ok(());
        }
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let screen_width = (screen.right - screen.left).max(1);
        let screen_height = (screen.bottom - screen.top).max(1);
        let side = ((RADIUS_LOGICAL * scale).round() as i32)
            .max(4)
            .min(screen_width)
            .min(screen_height);
        let side_changed = side != self.side;
        if side_changed {
            for (hwnd, corner) in self.windows.iter().zip(Corner::ALL) {
                paint_corner(*hwnd, side, corner)?;
            }
            self.side = side;
        }
        // Already placed at this geometry/visibility: avoid re-raising four
        // layered windows on every Dock refresh (measured ~190 ms when many
        // apps are busy), which would starve roster animations.
        if self.shown && self.screen == screen && !side_changed {
            return Ok(());
        }
        let spots = [
            (screen.left, screen.top),
            (screen.right - side, screen.top),
            (screen.left, screen.bottom - side),
            (screen.right - side, screen.bottom - side),
        ];
        let zorder = if muelle_shell::tracker::foreground_is_capture_overlay() {
            SWP_NOZORDER
        } else {
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
        };
        for (hwnd, (x, y)) in self.windows.iter().zip(spots) {
            // SAFETY: our live layered windows on the dock UI thread.
            unsafe {
                SetWindowPos(
                    *hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    side,
                    side,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | zorder,
                )?;
            }
        }
        self.screen = screen;
        self.shown = true;
        Ok(())
    }

    /// Re-asserts the masks above the rest of the topmost stack.
    pub fn raise(&self) {
        if !self.shown {
            return;
        }
        raise_above();
    }
}

impl Drop for ScreenCorners {
    fn drop(&mut self) {
        for slot in &CORNER_HWNDS {
            slot.store(0, Ordering::Relaxed);
        }
        for hwnd in &self.windows {
            // SAFETY: our own live windows, destroyed on the thread that owns them.
            unsafe {
                let _ = DestroyWindow(*hwnd);
            }
        }
    }
}

/// Click-through masks never activate or take the mouse.
unsafe extern "system" fn corner_wndproc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: forwards every other message to the default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// Paints the black, premultiplied-alpha mask (everything outside the
/// quarter circle centred on `corner`'s arc centre) and commits it to `hwnd`.
fn paint_corner(hwnd: HWND, side: i32, corner: Corner) -> Result<()> {
    debug_assert!(side > 0);
    let width = side as usize;
    let mut pixels = vec![0u32; width * width];
    let (cx, cy) = corner.arc_center(side as f32);
    let radius = side as f32;
    const SAMPLES: usize = 4;
    for y in 0..width {
        for x in 0..width {
            let mut outside = 0usize;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    let (dx, dy) = (px - cx, py - cy);
                    if dx * dx + dy * dy > radius * radius {
                        outside += 1;
                    }
                }
            }
            let alpha = ((outside * 255 + (SAMPLES * SAMPLES) / 2) / (SAMPLES * SAMPLES)) as u32;
            // 0xAARRGGBB; colour is black, so premultiplied RGB stays zero.
            pixels[y * width + x] = alpha << 24;
        }
    }
    // SAFETY: every GDI object and pointer below is used only inside this block
    // and released before returning; `pixels` outlives the bitmap copy.
    unsafe {
        let screen_dc: HDC = GetDC(None);
        if screen_dc.is_invalid() {
            anyhow::bail!("GetDC returned no window DC");
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            anyhow::bail!("CreateCompatibleDC returned no DC");
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: -side, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let dib = CreateDIBSection(Some(screen_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let dib: HBITMAP = match dib {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return Err(error.into());
            }
        };
        ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u32>(), pixels.len());
        let old = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let size = SIZE { cx: side, cy: side };
        let source = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let result = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            None,
            Some(&size),
            Some(mem_dc),
            Some(&source),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        result?;
    }
    Ok(())
}