//! The middle stage's frame: a full-screen, click-through wallpaper shell with
//! a rounded hole for the stage (the system work area) and holes for the
//! floating menu bar. Anything that sits outside the stage — a window dragged
//! past its edge, a protruding shadow — slides behind this shell and is simply
//! not seen, as if the desktop were watched through a window.
//!
//! The shell sits in the topmost band, directly below the dock's visual
//! window, so Muelle's own bar and dock (and their hover growth) stay on top.
//! While a full-screen app is in front it hides completely.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
                BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateRoundRectRgn, DeleteDC,
                DeleteObject, DIB_RGB_COLORS, EndPaint, GetDC, HBITMAP, HDC, HGDIOBJ,
                InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetWindowRgn,
                StretchDIBits, UpdateWindow,
            },
            Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
                WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
            },
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            Shell::SHCreateMemStream,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW,
                FindWindowW, GetParent, GetWindowLongPtrW, GetWindowRect, HWND_BOTTOM, HWND_TOPMOST,
                IDC_ARROW, IsWindow, LoadCursorW, LWA_ALPHA, MA_NOACTIVATE,
                RegisterClassW, GWL_EXSTYLE, GWL_STYLE, SetLayeredWindowAttributes, SetParent,
                SetWindowLongPtrW, WS_CHILD, SPI_GETDESKWALLPAPER,
                SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOREDRAW, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
                SetWindowPos, SystemParametersInfoW, ULW_ALPHA, UpdateLayeredWindow,
                WINDOW_EX_STYLE, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::w,
};

use muelle_shell::system::primary_monitor;

pub(crate) const FRAME_CLASS: windows::core::PCWSTR = w!("MuelleStageFrame");

const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_NOACTIVATE.0,
);

/// Live frame window handle, so other shell pieces can settle it in z-order.
static FRAME_HWND: AtomicIsize = AtomicIsize::new(0);

/// Opaque frosted plate pixels painted by the glass window's WM_PAINT.
static GLASS_BITMAP: std::sync::Mutex<Option<(i32, i32, Vec<u32>)>> = std::sync::Mutex::new(None);

/// The glass plate's base opacity (of 255): frosted, not opaque.
const GLASS_ALPHA: u32 = 214;

/// Downsample factor of the wallpaper mip used for the Gaussian blur.
const MIP: u32 = 16;

/// Gaussian blur sigma in mip pixels (about 160 screen pixels — maximum blur).
const BLUR_SIGMA: f32 = 10.0;

#[derive(Clone, Copy, PartialEq)]
struct FrameKey {
    screen: RECT,
    stage: RECT,
    bar: RECT,
    radius: i32,
}

struct Frame {
    hwnd: HWND,
    key: Option<FrameKey>,
    shown: bool,
}

impl Drop for Frame {
    fn drop(&mut self) {
        FRAME_HWND.store(0, Ordering::Relaxed);
        // SAFETY: our own window on the thread that owns it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The frosted glass plate between the wallpaper and the desktop icons.
pub(crate) const GLASS_CLASS: windows::core::PCWSTR = w!("MuelleStageGlass");

const GLASS_EX_STYLE: WINDOW_EX_STYLE =
    WINDOW_EX_STYLE(WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0);

/// The static frosted-glass plate that fills the stage above the wallpaper
/// and underneath desktop icons, desk organizers and every app window.
struct Glass {
    hwnd: HWND,
    key: Option<FrameKey>,
}

impl Drop for Glass {
    fn drop(&mut self) {
        // SAFETY: our own window on the thread that owns it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl Glass {
    fn create() -> Result<Self> {
        // SAFETY: registers a lightweight popup class and creates one hidden
        // layered window on the dock UI thread (converted into a child of the
        // desktop host before first use).
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(glass_wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: GLASS_CLASS,
                ..Default::default()
            });
            CreateWindowExW(
                GLASS_EX_STYLE,
                GLASS_CLASS,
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
            )?
        };
        Ok(Self { hwnd, key: None })
    }
}

/// The wallpaper shell around the stage plus the frosted plate between the
/// wallpaper and the desktop icons.
#[derive(Default)]
pub struct WindowCorners {
    frame: Option<Frame>,
    glass: Option<Glass>,
    wallpaper: Option<Wallpaper>,
}

impl WindowCorners {
    /// Called from the dock's timer (about every 120 ms): keeps the shell
    /// above ordinary windows (below the dock's visual window) and rebuilds it
    /// when the stage, bar or screen geometry changes. It never hides for
    /// other apps: the stage's rounded outline is structural, not something a
    /// screenshot tool or a full-screen window may take away.
    pub fn tick(&mut self) {
        let Some(monitor) = primary_monitor() else {
            self.hide();
            return;
        };
        let stage = work_area();
        if stage.right <= stage.left || stage.bottom <= stage.top {
            self.hide();
            return;
        }
        let gap = (crate::stage::GAP_LOGICAL * monitor.scale).round() as i32;
        let bar = menubar_rect(monitor.screen, gap, monitor.scale);
        let radius = (crate::stage::STAGE_RADIUS_LOGICAL * monitor.scale)
            .round()
            .max(1.0) as i32;
        if self.frame.is_none() {
            match Frame::create() {
                Ok(frame) => {
                    FRAME_HWND.store(frame.hwnd.0 as isize, Ordering::Relaxed);
                    self.frame = Some(frame);
                }
                Err(_) => return,
            }
        }
        if self.wallpaper.is_none() {
            self.wallpaper = Wallpaper::load(monitor.screen);
        }
        let key = FrameKey {
            screen: monitor.screen,
            stage,
            bar,
            radius,
        };
        if let Some(frame) = self.frame.as_mut() {
            if frame.key != Some(key) {
                let Some(wallpaper) = self.wallpaper.as_ref() else {
                    return;
                };
                if paint_frame(frame.hwnd, &key, wallpaper).is_ok() {
                    frame.key = Some(key);
                } else {
                    return;
                }
            }
            if !frame.shown {
                show_below_dock(frame.hwnd, true);
                frame.shown = true;
            } else {
                show_below_dock(frame.hwnd, false);
            }
        }
        self.sync_glass(&key);
    }

    /// Keeps the frosted glass plate sandwiched between the wallpaper and the
    /// desktop icons: parented to the desktop host (Progman / WorkerW) and
    /// inserted directly behind SHELLDLL_DefView, so desktop icons, desk
    /// organizers and every app window draw on top of the glass. Rebuilt only
    /// when the geometry changes; re-anchored every tick so Explorer restarts
    /// and virtual-desktop switches cannot lose it.
    fn sync_glass(&mut self, key: &FrameKey) {
        // If the desktop host (WorkerW / Progman) was recreated by Explorer,
        // Windows destroys our child window with it: create a fresh one.
        if let Some(existing) = self.glass.as_ref() {
            // SAFETY: read-only liveness check.
            let alive = unsafe { IsWindow(Some(existing.hwnd)).as_bool() };
            if !alive {
                self.glass = None;
            }
        }
        if self.glass.is_none() {
            match Glass::create() {
                Ok(glass) => self.glass = Some(glass),
                Err(_) => return,
            }
        }
        let stage = key.stage;
        let (width, height) = (stage.right - stage.left, stage.bottom - stage.top);
        if width <= 0 || height <= 0 {
            return;
        }
        let Some(glass) = self.glass.as_mut() else {
            return;
        };
        // If the desktop host changed (Explorer restart, virtual desktop
        // switch), re-attach and re-commit the bitmap.
        if let Some(layers) = desktop_layers() {
            // SAFETY: read-only parent check on our own window.
            let parented = unsafe { GetParent(glass.hwnd).ok() == Some(layers.host) };
            if !parented {
                glass.key = None;
            }
        }
        if glass.key != Some(*key) {
            let same_frame = glass.key.is_some_and(|k| {
                k.screen == key.screen
                    && k.stage.left == stage.left
                    && k.stage.top == stage.top
                    && k.stage.right == stage.right
                    && k.radius == key.radius
            });
            // The dock's measured height wobbles by a couple of pixels. Keep
            // painting the already-built plate when it still covers the stage
            // instead of rebuilding (and repainting) on every wobble.
            if same_frame && let Some(k) = glass.key
                && k.stage.bottom >= stage.bottom
            {
                let built = k.stage;
                place_glass(
                    glass.hwnd,
                    &built,
                    built.right - built.left,
                    built.bottom - built.top,
                );
                return;
            }
            // Grow-only bottom for the same horizontal geometry.
            let bottom = if same_frame {
                glass.key.map_or(stage.bottom, |k| k.stage.bottom.max(stage.bottom))
            } else {
                stage.bottom
            };
            let mut build_stage = stage;
            build_stage.bottom = bottom;
            let build_key = FrameKey {
                stage: build_stage,
                ..*key
            };
            if !attach_glass(glass.hwnd) {
                return;
            }
            let Some(wallpaper) = self.wallpaper.as_ref() else {
                return;
            };
            let pixels = build_glass(&build_key, wallpaper);
            if !commit_glass(
                glass.hwnd,
                build_stage.right - build_stage.left,
                build_stage.bottom - build_stage.top,
                key.radius,
                pixels,
            ) {
                return;
            }
            glass.key = Some(build_key);
            place_glass(
                glass.hwnd,
                &build_stage,
                build_stage.right - build_stage.left,
                build_stage.bottom - build_stage.top,
            );
            return;
        }
        place_glass(glass.hwnd, &stage, width, height);
    }

    fn hide(&mut self) {
        if let Some(frame) = self.frame.as_mut()
            && frame.shown
        {
            // SAFETY: our own live window.
            unsafe {
                let _ = SetWindowPos(
                    frame.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW,
                );
            }
            frame.shown = false;
        }
        if let Some(glass) = self.glass.as_mut()
            && glass.key.is_some()
        {
            // SAFETY: our own live window.
            unsafe {
                let _ = SetWindowPos(
                    glass.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_HIDEWINDOW,
                );
            }
            glass.key = None;
        }
    }
}

/// Puts the frame directly below the dock's visual window (keeping it topmost
/// and above every ordinary window) so the dock, its hover growth and the
/// menu bar are never covered; falls back to plain topmost when the dock
/// window is not known.
fn show_below_dock(hwnd: HWND, show: bool) {
    let dock_visual = crate::stage::dock_visual();
    let after = if dock_visual != 0 {
        HWND(dock_visual as *mut c_void)
    } else {
        HWND_TOPMOST
    };
    let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW;
    if show {
        flags |= SWP_SHOWWINDOW;
    }
    // SAFETY: our own window and a topmost window handle from this process.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags);
    }
}

/// Re-settles the frame below the dock visual window after z-order changes.
pub fn settle() {
    let raw = FRAME_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        show_below_dock(HWND(raw as *mut c_void), false);
    }
}

/// The desktop-layer windows the glass plate is sandwiched between.
struct DesktopLayers {
    /// Window hosting the desktop content (Progman, or a WorkerW).
    host: HWND,
    /// The icon/content view to sit directly behind (SHELLDLL_DefView).
    icons: Option<HWND>,
}

/// Finds the desktop content host and the icon view to insert behind.
fn desktop_layers() -> Option<DesktopLayers> {
    // SAFETY: read-only shell window lookups on this UI thread.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;
        if let Ok(defview) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) {
            // Windows 11 24H2+ layout: the icons stay inside Progman. Newer
            // builds also keep the wallpaper host WorkerW as a child of
            // Progman right below the icons — parent the plate to that
            // wallpaper host, so it paints above the wallpaper and below the
            // whole icon/desktop-organizer stack.
            if let Ok(worker) = FindWindowExW(Some(progman), None, w!("WorkerW"), None) {
                return Some(DesktopLayers {
                    host: worker,
                    icons: None,
                });
            }
            // Otherwise insert the layered child directly behind the icon
            // view inside Progman.
            return Some(DesktopLayers {
                host: progman,
                icons: Some(defview),
            });
        }
        // Classic layout: the icon view lives in a WorkerW; place the plate
        // behind that WorkerW instead.
        let mut after: Option<HWND> = None;
        loop {
            let Ok(worker) = FindWindowExW(None, after, w!("WorkerW"), None) else {
                break;
            };
            if FindWindowExW(Some(worker), None, w!("SHELLDLL_DefView"), None).is_ok() {
                return Some(DesktopLayers {
                    host: worker,
                    icons: None,
                });
            }
            after = Some(worker);
        }
        Some(DesktopLayers {
            host: progman,
            icons: None,
        })
    }
}

/// Turns the layered popup into a real child of the desktop host: a child
/// window is required for SetParent to put the plate into the desktop's own
/// z-order instead of floating above every desktop window.
fn attach_glass(hwnd: HWND) -> bool {
    // SAFETY: our own window and the shell's desktop window.
    unsafe {
        let Some(layers) = desktop_layers() else {
            return false;
        };
        if GetParent(hwnd).ok() != Some(layers.host) {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            let child_style = (style & !(WS_POPUP.0 as isize)) | (WS_CHILD.0 as isize);
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, child_style);
            if SetParent(hwnd, Some(layers.host)).is_err() {
                return false;
            }
        }
        // Windows 11 24H2+: a foreign child of the desktop host is only drawn
        // when it is a layered window.
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex & (WS_EX_LAYERED.0 as isize) == 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 as isize));
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        true
    }
}

/// Keeps the plate directly behind the icon view every tick: above the
/// wallpaper host WorkerW, below SHELLDLL_DefView (desktop icons and desk
/// organizers), and therefore below every app window as well.
fn place_glass(hwnd: HWND, stage: &RECT, width: i32, height: i32) {
    // SAFETY: our own window and shell sibling windows.
    unsafe {
        let Some(layers) = desktop_layers() else {
            return;
        };
        let after = layers.icons.unwrap_or(HWND_BOTTOM);
        let _ = SetWindowPos(
            hwnd,
            Some(after),
            stage.left,
            stage.top,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}
impl Frame {
    fn create() -> Result<Self> {
        // SAFETY: registers a lightweight popup class (harmlessly already
        // registered) and creates one hidden layered window on the dock UI thread.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(frame_wndproc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: FRAME_CLASS,
                ..Default::default()
            });
            CreateWindowExW(
                EX_STYLE,
                FRAME_CLASS,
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
            )?
        };
        Ok(Self {
            hwnd,
            key: None,
            shown: false,
        })
    }
}

/// Click-through: the shell never activates or takes the mouse.
unsafe extern "system" fn frame_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: forwards every other message to the default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn work_area() -> RECT {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a valid output buffer for SPI_GETWORKAREA.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut rect).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    rect
}

/// The floating menu bar's current window rect; falls back to the standard
/// inset capsule geometry when the bar window is not found.
fn menubar_rect(screen: RECT, gap: i32, scale: f32) -> RECT {
    // SAFETY: read-only lookup of a window class owned by this app.
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("MuelleMenuBar"), None) {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok()
                && rect.right > rect.left
                && rect.bottom > rect.top
                && rect.bottom - rect.top <= (120.0 * scale) as i32
            {
                return rect;
            }
        }
    }
    let height = (28.0 * scale).round() as i32;
    RECT {
        left: screen.left + gap,
        top: screen.top + gap,
        right: screen.right - gap,
        bottom: screen.top + gap + height,
    }
}

/// Builds the full-screen frame bitmap and commits it to the layered window.
fn paint_frame(hwnd: HWND, key: &FrameKey, wallpaper: &Wallpaper) -> Result<()> {
    let screen = key.screen;
    let width = (screen.right - screen.left) as usize;
    let height = (screen.bottom - screen.top) as usize;
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        anyhow::bail!("screen size out of range: {width}x{height}");
    }
    let stage = key.stage;
    let bar = key.bar;
    let radius = key.radius as f32;
    let mut pixels = vec![0u32; width * height];
    const SAMPLES: usize = 4;
    for y in 0..height {
        let sy = screen.top + y as i32;
        for x in 0..width {
            let sx = screen.left + x as i32;
            let index = y * width + x;
            // Inside the menu bar's rounded capsule: leave the bar's own
            // window visible (it draws the capsule itself).
            if sx >= bar.left && sx < bar.right && sy >= bar.top && sy < bar.bottom {
                if inside_capsule(sx - bar.left, sy - bar.top, bar.right - bar.left, bar.bottom - bar.top) {
                    continue;
                }
                pixels[index] = opaque(wallpaper.sample(sx, sy));
                continue;
            }
            if sx >= stage.left && sx < stage.right && sy >= stage.top && sy < stage.bottom {
                // Stage interior stays clear, except for the anti-aliased
                // rounded corners where the wallpaper shows through outside
                // the arc (a maximized window's rounded corner).
                let on_left = sx - stage.left < key.radius;
                let on_right = stage.right - sx <= key.radius;
                let on_top = sy - stage.top < key.radius;
                let on_bottom = stage.bottom - sy <= key.radius;
                if !(on_left || on_right) || !(on_top || on_bottom) {
                    continue;
                }
                // The arc's centre in screen coordinates: `radius` inside the
                // stage from both edges that meet at this corner.
                let centre_x = if on_left {
                    stage.left as f32 + radius
                } else {
                    stage.right as f32 - radius
                };
                let centre_y = if on_top {
                    stage.top as f32 + radius
                } else {
                    stage.bottom as f32 - radius
                };
                let mut outside = 0usize;
                for sample_y in 0..SAMPLES {
                    for sample_x in 0..SAMPLES {
                        let px =
                            sx as f32 + (sample_x as f32 + 0.5) / SAMPLES as f32;
                        let py =
                            sy as f32 + (sample_y as f32 + 0.5) / SAMPLES as f32;
                        let (dx, dy) = (px - centre_x, py - centre_y);
                        if dx * dx + dy * dy > radius * radius {
                            outside += 1;
                        }
                    }
                }
                if outside == 0 {
                    continue;
                }
                let alpha = ((outside * 255 + (SAMPLES * SAMPLES) / 2) / (SAMPLES * SAMPLES)) as u32;
                pixels[index] = premultiplied(wallpaper.sample(sx, sy), alpha);
                continue;
            }
            pixels[index] = opaque(wallpaper.sample(sx, sy));
        }
    }
    commit_bitmap(hwnd, width as i32, height as i32, &pixels)
}

fn opaque([b, g, r]: [u8; 3]) -> u32 {
    (0xFF << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

fn premultiplied([b, g, r]: [u8; 3], alpha: u32) -> u32 {
    let pb = (u32::from(b) * alpha / 255) & 0xFF;
    let pg = (u32::from(g) * alpha / 255) & 0xFF;
    let pr = (u32::from(r) * alpha / 255) & 0xFF;
    (alpha << 24) | (pr << 16) | (pg << 8) | pb
}

/// Whether `(x, y)` inside a bar of `width`×`height` lies in its capsule
/// (stadium) shape of radius `height / 2`.
fn inside_capsule(x: i32, y: i32, width: i32, height: i32) -> bool {
    if x < 0 || y < 0 || x >= width || y >= height {
        return false;
    }
    let r = height as f32 / 2.0;
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    if px >= r && px <= width as f32 - r {
        true
    } else {
        let cx = if px < r { r } else { width as f32 - r };
        let cy = r;
        (px - cx).powi(2) + (py - cy).powi(2) <= r * r
    }
}

fn commit_bitmap(hwnd: HWND, width: i32, height: i32, pixels: &[u32]) -> Result<()> {
    // SAFETY: every GDI object below is released before returning; `pixels`
    // outlives the bitmap copy.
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
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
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
        let size = SIZE { cx: width, cy: height };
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

/// Signature of Windows' fitted wallpaper file; changes whenever the
/// desktop wallpaper (or Spotlight / slideshow frame) changes.
fn wallpaper_signature() -> Option<(u128, u64)> {
    let appdata = std::env::var_os("APPDATA")?;
    let path = std::path::PathBuf::from(appdata)
        .join("Microsoft/Windows/Themes/TranscodedWallpaper");
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((modified, meta.len()))
}
/// Decoded desktop wallpaper, sampled in screen coordinates. Per-axis lookup
/// tables keep the frame's full-border resampling fast; a coarse mip of the
/// image provides the heavy blur behind the stage's frosted glass.
struct Wallpaper {
    width: u32,
    bgra: Vec<u8>,
    monitor: RECT,
    /// For every screen column: source column pair and 0..=256 blend weight.
    cols: Vec<(u32, u32, u32)>,
    /// For every screen row: source row pair and 0..=256 blend weight.
    rows: Vec<(u32, u32, u32)>,
    /// Screen-to-image linear mapping kept for blurred mip lookups.
    ax: f32,
    bx: f32,
    ay: f32,
    by: f32,
    mip_w: u32,
    mip_h: u32,
    /// Packed 0x00RRGGBB coarse image (MIP × MIP box averages).
    mip: Vec<u32>,
}

/// Linear source mapping `u = a * i + b` for one screen axis, clamped to the
/// image, as lookup entries `(index0, index1, weight)`.
fn axis_table(screen_len: i32, image_len: u32, a: f32, b: f32) -> Vec<(u32, u32, u32)> {
    let max = image_len.saturating_sub(1) as f32;
    (0..screen_len.max(1))
        .map(|i| {
            let u = (a * i as f32 + b).clamp(0.0, max);
            let i0 = u.floor() as u32;
            let i1 = (i0 + 1).min(image_len.saturating_sub(1));
            let frac = ((u - i0 as f32) * 256.0).round().clamp(0.0, 256.0) as u32;
            (i0, i1, frac)
        })
        .collect()
}

/// Coarse box-averaged copy of the wallpaper (every `MIP`ths pixel), then
/// smoothed with a separable Gaussian kernel — the blur behind the stage.
fn build_mip(width: u32, height: u32, bgra: &[u8]) -> (u32, u32, Vec<u32>) {
    let mw = (width + MIP - 1) / MIP;
    let mh = (height + MIP - 1) / MIP;
    let mut acc = vec![[0u32; 4]; (mw * mh) as usize];
    let mut y = 0;
    while y < height {
        let my = (y / MIP) as usize;
        let mut x = 0;
        while x < width {
            let mx = (x / MIP) as usize;
            let index = my * mw as usize + mx;
            let p = ((y * width + x) * 4) as usize;
            let a = &mut acc[index];
            a[0] += u32::from(bgra[p]);
            a[1] += u32::from(bgra[p + 1]);
            a[2] += u32::from(bgra[p + 2]);
            a[3] += 1;
            x += 2;
        }
        y += 2;
    }
    let mip: Vec<u32> = acc
        .iter()
        .map(|a| {
            let count = a[3].max(1);
            ((a[2] / count) << 16) | ((a[1] / count) << 8) | (a[0] / count)
        })
        .collect();
    let blurred = gaussian_blur_mip(mw as usize, mh as usize, &mip, BLUR_SIGMA);
    (mw, mh, blurred)
}

/// Separable Gaussian blur over a packed RGB mip image.
fn gaussian_blur_mip(width: usize, height: usize, mip: &[u32], sigma: f32) -> Vec<u32> {
    let radius = (sigma * 3.0).ceil().max(1.0) as i32;
    let mut kernel = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut sum = 0.0f32;
    for i in -radius..=radius {
        let v = (-(i * i) as f32 / (2.0 * sigma * sigma)).exp();
        kernel.push(v);
        sum += v;
    }
    for v in &mut kernel {
        *v /= sum;
    }
    // Horizontal pass -> float RGB rows.
    let mut temp = vec![[0.0f32; 3]; width * height];
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (k, weight) in kernel.iter().enumerate() {
                let sx = (x as i32 + k as i32 - radius).clamp(0, width as i32 - 1) as usize;
                let p = mip[row + sx];
                acc[0] += ((p >> 16) & 0xFF) as f32 * weight;
                acc[1] += ((p >> 8) & 0xFF) as f32 * weight;
                acc[2] += (p & 0xFF) as f32 * weight;
            }
            temp[row + x] = acc;
        }
    }
    // Vertical pass -> packed RGB.
    let mut out = vec![0u32; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut acc = [0.0f32; 3];
            for (k, weight) in kernel.iter().enumerate() {
                let sy = (y as i32 + k as i32 - radius).clamp(0, height as i32 - 1) as usize;
                let p = temp[sy * width + x];
                acc[0] += p[0] * weight;
                acc[1] += p[1] * weight;
                acc[2] += p[2] * weight;
            }
            let r = acc[0].round().clamp(0.0, 255.0) as u32;
            let g = acc[1].round().clamp(0.0, 255.0) as u32;
            let b = acc[2].round().clamp(0.0, 255.0) as u32;
            out[y * width + x] = (r << 16) | (g << 8) | b;
        }
    }
    out
}
impl Wallpaper {
    #[allow(clippy::too_many_arguments)]
    fn new(
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        monitor: RECT,
        ax: f32,
        bx: f32,
        ay: f32,
        by: f32,
    ) -> Self {
        let cols = axis_table(monitor.right - monitor.left, width, ax, bx);
        let rows = axis_table(monitor.bottom - monitor.top, height, ay, by);
        let (mip_w, mip_h, mip) = build_mip(width, height, &bgra);
        Self {
            width,
            bgra,
            monitor,
            cols,
            rows,
            ax,
            bx,
            ay,
            by,
            mip_w,
            mip_h,
            mip,
        }
    }
    fn load(monitor: RECT) -> Option<Self> {
        // SAFETY: initializes COM on this UI thread if it was not yet; a
        // different existing apartment is fine for the WIC factory.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let monitor_w = (monitor.right - monitor.left).max(1) as f32;
        let monitor_h = (monitor.bottom - monitor.top).max(1) as f32;
        let mut decoded = None;
        // Windows keeps the already-fitted wallpaper in TranscodedWallpaper.
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let path = std::path::PathBuf::from(appdata)
                .join("Microsoft/Windows/Themes/TranscodedWallpaper");
            if let Some((width, height, bgra)) = read_and_decode(&path) {
                let image_ratio = width as f32 / height.max(1) as f32;
                let monitor_ratio = monitor_w / monitor_h;
                if ((image_ratio - monitor_ratio) / monitor_ratio).abs() < 0.02 {
                    decoded = Some(Self::new(
                        width,
                        height,
                        bgra,
                        monitor,
                        width as f32 / monitor_w,
                        0.0,
                        height as f32 / monitor_h,
                        0.0,
                    ));
                }
            }
        }
        if decoded.is_none() {
            // Fall back to the configured wallpaper file, treated as a fill.
            let mut buffer = [0u16; 520];
            // SAFETY: `buffer` is a valid UTF-16 output buffer of the documented size.
            let ok = unsafe {
                SystemParametersInfoW(
                    SPI_GETDESKWALLPAPER,
                    buffer.len() as u32,
                    Some(buffer.as_mut_ptr().cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            };
            if ok.is_ok() {
                let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                if len > 0 {
                    let path = std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
                    if let Some((width, height, bgra)) = read_and_decode(&path) {
                        let scale = (monitor_w / width as f32).max(monitor_h / height as f32);
                        let inv = 1.0 / scale;
                        let off_x = (monitor_w - width as f32 * scale) / 2.0;
                        let off_y = (monitor_h - height as f32 * scale) / 2.0;
                        decoded = Some(Self::new(
                            width,
                            height,
                            bgra,
                            monitor,
                            inv,
                            -off_x * inv,
                            inv,
                            -off_y * inv,
                        ));
                    }
                }
            }
        }
        decoded
    }
    /// Bilinear wallpaper pixel at screen coordinate `(sx, sy)` as `[B, G, R]`.
    fn sample(&self, sx: i32, sy: i32) -> [u8; 3] {
        let col_index = (sx - self.monitor.left).clamp(0, self.cols.len() as i32 - 1) as usize;
        let row_index = (sy - self.monitor.top).clamp(0, self.rows.len() as i32 - 1) as usize;
        let (x0, x1, fx) = self.cols[col_index];
        let (y0, y1, fy) = self.rows[row_index];
        let w = self.width as usize;
        let row0 = y0 as usize * w;
        let row1 = y1 as usize * w;
        let fx = fx as u32;
        let fy = fy as u32;
        let mut out = [0u8; 3];
        for channel in 0..3 {
            let p00 = u32::from(self.bgra[(row0 + x0 as usize) * 4 + channel]);
            let p10 = u32::from(self.bgra[(row0 + x1 as usize) * 4 + channel]);
            let p01 = u32::from(self.bgra[(row1 + x0 as usize) * 4 + channel]);
            let p11 = u32::from(self.bgra[(row1 + x1 as usize) * 4 + channel]);
            let top = p00 * (256 - fx) + p10 * fx;
            let bottom = p01 * (256 - fx) + p11 * fx;
            out[channel] = ((top * (256 - fy) + bottom * fy + 32768) >> 16) as u8;
        }
        out
    }

    /// Heavily blurred wallpaper colour at screen coordinate `(sx, sy)`, from
    /// the coarse mip (bilinear). Returns `[B, G, R]`.
    fn sample_frosted(&self, sx: i32, sy: i32) -> [u8; 3] {
        let mip = MIP as f32;
        let u = (self.ax * (sx - self.monitor.left) as f32 + self.bx) / mip - 0.5;
        let v = (self.ay * (sy - self.monitor.top) as f32 + self.by) / mip - 0.5;
        let u = u.clamp(0.0, (self.mip_w - 1) as f32);
        let v = v.clamp(0.0, (self.mip_h - 1) as f32);
        let x0 = u.floor() as u32;
        let y0 = v.floor() as u32;
        let x1 = (x0 + 1).min(self.mip_w - 1);
        let y1 = (y0 + 1).min(self.mip_h - 1);
        let fx = u - x0 as f32;
        let fy = v - y0 as f32;
        let texel = |x: u32, y: u32| self.mip[(y * self.mip_w + x) as usize];
        let (p00, p10, p01, p11) = (
            texel(x0, y0),
            texel(x1, y0),
            texel(x0, y1),
            texel(x1, y1),
        );
        let mut out = [0u8; 3];
        for channel in 0..3 {
            let shift = channel * 8;
            let c00 = f32::from(((p00 >> shift) & 0xFF) as u8);
            let c10 = f32::from(((p10 >> shift) & 0xFF) as u8);
            let c01 = f32::from(((p01 >> shift) & 0xFF) as u8);
            let c11 = f32::from(((p11 >> shift) & 0xFF) as u8);
            let top = c00 + (c10 - c00) * fx;
            let bottom = c01 + (c11 - c01) * fx;
            out[channel] = (top + (bottom - top) * fy).round().clamp(0.0, 255.0) as u8;
        }
        out
    }
}

/// Frost treatment of one blurred wallpaper sample: a little desaturated,
/// lifted and tinted cool white, so the plate reads as frosted glass instead
/// of as raw wallpaper. Packed `0x00RRGGBB`.
fn frost_tint(colour: [u8; 3], sheen: f32) -> u32 {
    let (b, g, r) = (
        f32::from(colour[0]),
        f32::from(colour[1]),
        f32::from(colour[2]),
    );
    let luma = 0.114 * b + 0.587 * g + 0.299 * r;
    let r = r * 0.84 + luma * 0.16;
    let g = g * 0.84 + luma * 0.16;
    let b = b * 0.84 + luma * 0.16;
    let lift = 1.08;
    let r = (r * lift + 12.0 + sheen).clamp(0.0, 255.0) as u32;
    let g = (g * lift + 14.0 + sheen).clamp(0.0, 255.0) as u32;
    let b = (b * lift + 20.0 + sheen).clamp(0.0, 255.0) as u32;
    (r << 16) | (g << 8) | b
}

/// Builds the stage plate: the sharp wallpaper with the liquid-glass
/// treatment — cool frost tint and diagonal sheen, fine grain, a bright rim
/// light, soft inner glow and a slight bottom shade (no blur) — clipped to the
/// stage rectangle. Opaque 0x00RRGGBB pixels; corners cut by window region.
fn build_glass(key: &FrameKey, wallpaper: &Wallpaper) -> Vec<u32> {
    let stage = key.stage;
    let w = (stage.right - stage.left).max(0) as usize;
    let h = (stage.bottom - stage.top).max(0) as usize;
    let radius = key.radius as f32;
    let (fw, fh) = (w as f32, h as f32);
    let cols = &wallpaper.cols;
    let rows = &wallpaper.rows;
    let x_start = stage.left - wallpaper.monitor.left;
    let y_start = stage.top - wallpaper.monitor.top;
    let x_axis: Vec<(u32, u32, u32)> = (0..w)
        .map(|i| {
            let idx = (x_start + i as i32).clamp(0, cols.len() as i32 - 1) as usize;
            cols[idx]
        })
        .collect();
    let y_axis: Vec<(u32, u32, u32)> = (0..h)
        .map(|i| {
            let idx = (y_start + i as i32).clamp(0, rows.len() as i32 - 1) as usize;
            rows[idx]
        })
        .collect();
    let image_w = wallpaper.width as usize;
    let stride = image_w * 4;
    let src = &wallpaper.bgra;
    let mut pixels = vec![0u32; w * h];
    for y in 0..h {
        let (y0, y1, fy) = y_axis[y];
        let fy0 = 256 - fy;
        let row0 = y0 as usize * stride;
        let row1 = y1 as usize * stride;
        for x in 0..w {
            let (x0, x1, fx) = x_axis[x];
            let fx0 = 256 - fx;
            let i00 = row0 + x0 as usize * 4;
            let i10 = row0 + x1 as usize * 4;
            let i01 = row1 + x0 as usize * 4;
            let i11 = row1 + x1 as usize * 4;
            let mut base = [0u8; 3];
            for channel in 0..3 {
                let p00 = u32::from(src[i00 + channel]);
                let p10 = u32::from(src[i10 + channel]);
                let p01 = u32::from(src[i01 + channel]);
                let p11 = u32::from(src[i11 + channel]);
                let top = p00 * fx0 + p10 * fx;
                let bottom = p01 * fx0 + p11 * fx;
                base[channel] = (((top * fy0 + bottom * fy + 32768) >> 16) & 0xFF) as u8;
            }
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let sheen = (1.0 - (px / fw) * 0.85 - (py / fh) * 0.65).max(0.0).powi(2) * 18.0;
            let tinted = frost_tint(base, sheen);
            let hash = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
            let grain = ((hash >> 27) & 7) as i32 - 4;
            let r = ((((tinted >> 16) & 0xFF) as i32 + grain).clamp(0, 255)) as u32;
            let g = ((((tinted >> 8) & 0xFF) as i32 + grain).clamp(0, 255)) as u32;
            let b = (((tinted & 0xFF) as i32 + grain).clamp(0, 255)) as u32;
            let edge_distance = x.min(w - 1 - x).min(y.min(h - 1 - y));
            if edge_distance >= 22 {
                pixels[y * w + x] = (r << 16) | (g << 8) | b;
                continue;
            }
            // Edge and corner pixels: rounded-rect SDF, bright rim light,
            // soft inner glow and a slight shade at the bottom.
            let qx = (px - fw / 2.0).abs() - (fw / 2.0 - radius);
            let qy = (py - fh / 2.0).abs() - (fh / 2.0 - radius);
            let sdf = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt()
                + qx.max(qy).min(0.0)
                - radius;
            let depth = -sdf;
            let coverage = (depth + 0.5).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                pixels[y * w + x] = (r << 16) | (g << 8) | b;
                continue;
            }
            let top_weight = (1.0 - py / fh).clamp(0.0, 1.0);
            let inner = depth.max(0.0);
            let rim = (1.0 - inner / 2.0).clamp(0.0, 1.0) * (52.0 + 112.0 * top_weight);
            let glow = (1.0 - (inner / 18.0).min(1.0)).powi(2) * (18.0 + 22.0 * top_weight);
            let highlight = ((rim + glow) / 255.0).clamp(0.0, 1.0) * coverage;
            let shade = 1.0 - 0.14 * ((py - (fh - 30.0)) / 30.0).clamp(0.0, 1.0);
            let base_a = coverage * (GLASS_ALPHA as f32 / 255.0);
            let sr = r as f32 * shade;
            let sg = g as f32 * shade;
            let sb = b as f32 * shade;
            let out_r = (255.0 * highlight + sr * base_a * (1.0 - highlight)).clamp(0.0, 255.0) as u32;
            let out_g = (255.0 * highlight + sg * base_a * (1.0 - highlight)).clamp(0.0, 255.0) as u32;
            let out_b = (255.0 * highlight + sb * base_a * (1.0 - highlight)).clamp(0.0, 255.0) as u32;
            pixels[y * w + x] = (out_r << 16) | (out_g << 8) | out_b;
        }
    }
    pixels
}
/// Stores the plate pixels and repaints the glass window. The window keeps a
/// rounded region matching the stage corners.
fn commit_glass(hwnd: HWND, width: i32, height: i32, radius: i32, pixels: Vec<u32>) -> bool {
    if let Ok(mut slot) = GLASS_BITMAP.lock() {
        *slot = Some((width, height, pixels));
    } else {
        return false;
    }
    // SAFETY: our own window and GDI objects used on this UI thread.
    unsafe {
        let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius * 2, radius * 2);
        let _ = SetWindowRgn(hwnd, Some(region), true);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);
    }
    true
}

/// Window proc of the frosted glass plate: paints the cached opaque plate.
unsafe extern "system" fn glass_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        0x000F => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Ok(slot) = GLASS_BITMAP.lock()
                && let Some((width, height, pixels)) = slot.as_ref()
            {
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: *width,
                        biHeight: -*height,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let _ = StretchDIBits(
                    hdc,
                    0,
                    0,
                    *width,
                    *height,
                    0,
                    0,
                    *width,
                    *height,
                    Some(pixels.as_ptr().cast()),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        0x0014 => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Reads a local image file (bounded) and decodes it to full-size BGRA.
fn read_and_decode(path: &std::path::Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
        return None;
    }
    // SAFETY: input bytes and all WIC objects remain alive until CopyPixels completes.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = SHCreateMemStream(Some(&bytes))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 80_000_000 {
            return None;
        }
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
        converter
            .CopyPixels(ptr::null(), width * 4, &mut bgra)
            .ok()?;
        Some((width, height, bgra))
    }
}