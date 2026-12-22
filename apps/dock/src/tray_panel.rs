//! Glass grid panel opened from the fixed tray button beside Start on the Dock.
//! Shows every notification-area (tray) app icon; left click runs the icon's
//! default action, right click opens its native tray context menu.

use std::time::{Duration, Instant};

use anyhow::Result;
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionRoundedRectangleGeometry, CompositionStretch, ContainerVisual, ShapeVisual,
            Visual,
        },
    },
    Win32::{
        Foundation::{LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetDoubleClickTime, ReleaseCapture, SetCapture, VK_ESCAPE},
            WindowsAndMessaging::{
                DispatchMessageW, GetForegroundWindow, GetMessageW,
                GetWindowThreadProcessId, KillTimer, MSG, PostMessageW, PostQuitMessage,
                SW_SHOWNA, SWP_NOACTIVATE, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
                TranslateMessage, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
                WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONUP, WM_SYSKEYDOWN,
                WM_TIMER,
            },
        },
    },
    core::{Interface, w},
};

use windows_numerics::{Vector2, Vector3};

use crate::{appearance::Look, gfx::Gfx, menu, tray::Icon};

const COLS: usize = 6;
const MAX_ROWS: usize = 7;
const CELL: f32 = 40.0;
const ICON: f32 = 16.0;
const PAD: f32 = 14.0;
const HEADER: f32 = 34.0;
const FOOTER: f32 = 24.0;
const FOCUS_TIMER: usize = 1;
/// Closes the panel after a single click once the system double-click window
/// has passed without a second click on the same icon.
const CLICK_TIMER: usize = 2;

struct Panel {
    dark: bool,
    ink: crate::gfx::Ink,
    width: f32,
    height: f32,
    grid_left: f32,
    grid_top: f32,
    cell: f32,
    side: f32,
    rows: usize,
    visible_rows: usize,
    icons: Vec<Icon>,
    hover: ShapeVisual,
    hover_index: Option<usize>,
    cell_visuals: Vec<(Visual, f32, f32)>,
    footer_default: Vec<Visual>,
    footer_names: Vec<Visual>,
    scroll_y: f32,
    scroll_max: f32,
}

impl Panel {
    fn hit_at(&self, x: f32, y: f32) -> Option<usize> {
        if x < self.grid_left || x >= self.width - (self.grid_left - (self.width - self.grid_left - COLS as f32 * self.cell)) {
            return None;
        }
        let grid_w = COLS as f32 * self.cell;
        if x < self.grid_left || x >= self.grid_left + grid_w {
            return None;
        }
        let grid_h = self.visible_rows as f32 * self.cell;
        if y < self.grid_top || y >= self.grid_top + grid_h {
            return None;
        }
        let col = ((x - self.grid_left) / self.cell).floor() as usize;
        let row = ((y - self.grid_top + self.scroll_y) / self.cell).floor() as usize;
        if col >= COLS || row >= self.rows {
            return None;
        }
        let index = row * COLS + col;
        (index < self.icons.len()).then_some(index)
    }

    fn hover_rect(&self, index: usize) -> Option<(f32, f32, f32)> {
        let row = index / COLS;
        let col = index % COLS;
        if index >= self.icons.len() || row >= self.visible_rows {
            return None;
        }
        let inset = (self.cell * 0.08).round();
        let size = self.cell - inset * 2.0;
        Some((
            self.grid_left + col as f32 * self.cell + inset,
            self.grid_top + row as f32 * self.cell + inset - self.scroll_y,
            size,
        ))
    }

    fn set_hover(&mut self, index: Option<usize>) {
        let index = index.filter(|&i| i < self.icons.len());
        if self.hover_index == index {
            return;
        }
        self.hover_index = index;
        let _ = self.hover.SetIsVisible(index.is_some());
        if let Some(index) = index
            && let Some((x, y, size)) = self.hover_rect(index)
        {
            let _ = self.hover.SetSize(Vector2 { X: size, Y: size });
            let _ = self.hover.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 });
        }
        let default_visible = index.is_none();
        for visual in &self.footer_default {
            let _ = visual.SetIsVisible(default_visible);
        }
        for (i, visual) in self.footer_names.iter().enumerate() {
            let _ = visual.SetIsVisible(Some(i) == index);
        }
    }

    fn scroll_by(&mut self, delta: i16) {
        if self.scroll_max <= 0.0 || delta == 0 {
            return;
        }
        let step = self.cell * 2.0;
        self.scroll_y = (self.scroll_y - f32::from(delta) / 120.0 * step)
            .clamp(0.0, self.scroll_max);
        for (visual, x, base_y) in &self.cell_visuals {
            let _ = visual.SetOffset(Vector3 {
                X: *x,
                Y: *base_y - self.scroll_y,
                Z: 0.0,
            });
        }
        if let Some(index) = self.hover_index
            && let Some((x, y, _)) = self.hover_rect(index)
        {
            let _ = self.hover.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 });
        }
    }
}

fn rounded(
    layers: &windows::UI::Composition::VisualCollection,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    color: Color,
) -> Result<ShapeVisual> {
    let c = layers.Compositor()?;
    let geom = c.CreateRoundedRectangleGeometry()?;
    geom.SetSize(Vector2 { X: w, Y: h })?;
    geom.SetCornerRadius(Vector2 {
        X: radius,
        Y: radius,
    })?;
    let shape = c.CreateSpriteShapeWithGeometry(&geom)?;
    shape.SetFillBrush(&c.CreateColorBrushWithColor(color)?)?;
    let visual = c.CreateShapeVisual()?;
    visual.Shapes()?.Append(&shape)?;
    visual.SetSize(Vector2 { X: w, Y: h })?;
    visual.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
    layers.InsertAtTop(&visual)?;
    Ok(visual)
}

fn shorten(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("托盘应用");
    let count = line.chars().count();
    if count <= max {
        line.to_owned()
    } else {
        let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Shows the tray-apps glass panel above `anchor` (the centre of the Dock's
/// tray button). Left clicks invoke `on_click` immediately while the panel
/// stays open long enough for a double-click; right clicks call `on_context`.
pub fn show(
    gfx: &Gfx,
    owner: windows::Win32::Foundation::HWND,
    anchor: POINT,
    look: Look,
    icons: &[Icon],
    on_click: &mut dyn FnMut(u64),
    on_context: &mut dyn FnMut(u64),
) {
    if let Err(error) = run(gfx, owner, anchor, look, icons, on_click, on_context) {
        muelle_shell::log::line(&format!("panel de bandeja: {error:#}"));
    }
}

/// After a native context menu closes, Windows leaves the menu owner in the
/// foreground. Attach to its input queue briefly so SetForegroundWindow and
/// mouse capture come back to the panel, keeping it interactive and closeable.
unsafe fn reclaim_input(hwnd: windows::Win32::Foundation::HWND) {
    // SAFETY: Only queries live window/thread ids and restores our live panel.
    unsafe {
        let front = GetForegroundWindow();
        if front != hwnd && !front.0.is_null() {
            let mut pid = 0u32;
            let other = GetWindowThreadProcessId(front, Some(&mut pid));
            let ours = GetCurrentThreadId();
            if other != 0 && other != ours {
                let _ = AttachThreadInput(ours, other, true);
                let _ = SetForegroundWindow(hwnd);
                let _ = AttachThreadInput(ours, other, false);
            } else {
                let _ = SetForegroundWindow(hwnd);
            }
        }
        let _ = SetCapture(hwnd);
    }
}

fn run(
    gfx: &Gfx,
    owner: windows::Win32::Foundation::HWND,
    anchor: POINT,
    look: Look,
    icons: &[Icon],
    on_click: &mut dyn FnMut(u64),
    on_context: &mut dyn FnMut(u64),
) -> Result<()> {
    let scale = muelle_shell::system::monitor_at(anchor)
        .map(|monitor| monitor.scale)
        .unwrap_or_else(|| {
            // SAFETY: Read-only query on the owner window.
            unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0
        });
    let px = |logical: f32| (logical * scale).round();

    let rows = icons.len().div_ceil(COLS).max(1);
    let visible_rows = rows.min(MAX_ROWS);
    let grid_w = px(CELL) * COLS as f32;
    let grid_h = px(CELL) * visible_rows as f32;
    let header_h = px(HEADER);
    let footer_h = px(FOOTER);
    let pad = px(PAD);
    let empty = icons.is_empty();
    let width = grid_w + pad * 2.0;
    let height = pad + header_h + if empty { px(46.0) } else { grid_h } + footer_h + pad;

    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `monitor` is a valid structure with its size set.
    unsafe {
        let _ = GetMonitorInfoW(
            MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        );
    }
    let screen = monitor.rcMonitor;
    let margin = px(6.0) as i32;
    let w = width as i32;
    let h = height as i32;
    let left = (anchor.x - w / 2).clamp(
        screen.left + margin,
        (screen.right - margin - w).max(screen.left + margin),
    );
    let top = (anchor.y - h - px(8.0) as i32).clamp(
        screen.top + margin,
        (screen.bottom - margin - h).max(screen.top + margin),
    );

    let c = &gfx.compositor;
    let dark = !look.light;
    let ink = if dark {
        crate::gfx::Ink::Light
    } else {
        crate::gfx::Ink::Dark
    };
    let dim_ink = if dark {
        crate::gfx::Ink::Light
    } else {
        crate::gfx::Ink::Dark
    };

    let root = c.CreateContainerVisual()?;
    root.SetSize(Vector2 {
        X: width,
        Y: height,
    })?;
    let layers = root.Children()?;
    menu::draw_popup_background(gfx, &layers, look, width, height, scale)?;

    // Header: section name + count.
    let title = gfx.text_brush_sized("托盘应用", scale, 14.0, true, ink)?;
    menu::add_sprite(
        &layers,
        title.brush.cast()?,
        pad,
        pad + (header_h - title.height) / 2.0,
        title.width,
        title.height,
    )?;
    let count_text = if icons.is_empty() {
        String::new()
    } else {
        format!("{} 个", icons.len())
    };
    if !count_text.is_empty() {
        let count = gfx.text_brush_sized(&count_text, scale, 11.0, false, ink)?;
        let group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &group.Children()?,
            count.brush.cast()?,
            width - pad - count.width,
            pad + (header_h - count.height) / 2.0,
            count.width,
            count.height,
        )?;
        group.SetOpacity(0.55)?;
        layers.InsertAtTop(&group)?;
    }
    let divider_y = pad + header_h - px(4.0);
    rounded(
        &layers,
        pad,
        divider_y,
        width - pad * 2.0,
        (scale).max(1.0),
        0.0,
        if dark {
            menu::rgba(255, 255, 255, 20)
        } else {
            menu::rgba(0, 0, 0, 16)
        },
    )?;

    let grid_top = pad + header_h;
    let grid_left = pad;
    let cell = px(CELL);
    let side = px(ICON);
    let mut panel = Panel {
        dark,
        ink,
        width,
        height,
        grid_left,
        grid_top,
        cell,
        side,
        rows,
        visible_rows,
        icons: icons.to_vec(),
        hover: c.CreateShapeVisual()?,
        hover_index: None,
        cell_visuals: Vec::new(),
        footer_default: Vec::new(),
        footer_names: Vec::new(),
        scroll_y: 0.0,
        scroll_max: ((rows.saturating_sub(visible_rows)) as f32 * cell).max(0.0),
    };

    // Glass grid container, clipped to the visible rows.
    let grid = c.CreateContainerVisual()?;
    let clip_geom = c.CreateRectangleGeometry()?;
    clip_geom.SetSize(Vector2 {
        X: grid_w,
        Y: grid_h,
    })?;
    clip_geom.SetOffset(Vector2 {
        X: grid_left,
        Y: grid_top,
    })?;
    grid.SetClip(&c.CreateGeometricClipWithGeometry(&clip_geom)?)?;
    layers.InsertAtTop(&grid)?;
    let grid_layers = grid.Children()?;

    // Hover tile behind the icons.
    let hover_geom = c.CreateRoundedRectangleGeometry()?;
    hover_geom.SetSize(Vector2 {
        X: cell * 0.88,
        Y: cell * 0.88,
    })?;
    hover_geom.SetCornerRadius(Vector2 {
        X: px(10.0),
        Y: px(10.0),
    })?;
    let hover_shape = c.CreateSpriteShapeWithGeometry(&hover_geom)?;
    hover_shape.SetFillBrush(&c.CreateColorBrushWithColor(if dark {
        menu::rgba(255, 255, 255, 28)
    } else {
        menu::rgba(0, 0, 0, 18)
    })?)?;
    let hover = c.CreateShapeVisual()?;
    hover.Shapes()?.Append(&hover_shape)?;
    hover.SetSize(Vector2 {
        X: cell * 0.88,
        Y: cell * 0.88,
    })?;
    hover.SetIsVisible(false)?;
    grid_layers.InsertAtTop(&hover)?;
    panel.hover = hover;

    if empty {
        let label = gfx.text_brush_sized("暂无托盘应用", scale, 12.0, false, dim_ink)?;
        let group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &group.Children()?,
            label.brush.cast()?,
            (width - label.width) / 2.0,
            grid_top + (px(46.0) - label.height) / 2.0,
            label.width,
            label.height,
        )?;
        group.SetOpacity(0.55)?;
        layers.InsertAtTop(&group)?;
    } else {
        for (index, icon) in icons.iter().enumerate() {
            let row = index / COLS;
            let col = index % COLS;
            let x = grid_left + col as f32 * cell + (cell - side) / 2.0;
            let base_y = grid_top + row as f32 * cell + (cell - side) / 2.0;
            let brush = gfx.icon_brush(&icon.image, side as u32)?;
            brush.SetStretch(CompositionStretch::Uniform)?;
            let sprite = c.CreateSpriteVisual()?;
            sprite.SetBrush(&brush)?;
            sprite.SetSize(Vector2 {
                X: side,
                Y: side,
            })?;
            sprite.SetOffset(Vector3 {
                X: x,
                Y: base_y,
                Z: 0.0,
            })?;
            grid_layers.InsertAtTop(&sprite)?;
            panel.cell_visuals.push((sprite.cast()?, x, base_y));
        }
    }

    // Footer: default hint, or the hovered icon's name.
    let footer_top = grid_top
        + if empty { px(46.0) } else { grid_h }
        + (footer_h - px(16.0)) / 2.0;
    for text in ["单击/双击打开 · 右键更多操作"] {
        let brush = gfx.text_brush_sized(text, scale, 10.5, false, dim_ink)?;
        let group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &group.Children()?,
            brush.brush.cast()?,
            (width - brush.width) / 2.0,
            footer_top,
            brush.width,
            brush.height,
        )?;
        group.SetOpacity(0.55)?;
        layers.InsertAtTop(&group)?;
        panel.footer_default.push(group.cast()?);
    }
    for icon in icons {
        let name = shorten(&icon.name, 22);
        let brush = gfx.text_brush_sized(&name, scale, 10.5, false, dim_ink)?;
        let group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &group.Children()?,
            brush.brush.cast()?,
            (width - brush.width) / 2.0,
            footer_top,
            brush.width,
            brush.height,
        )?;
        group.SetOpacity(0.82)?;
        group.SetIsVisible(false)?;
        layers.InsertAtTop(&group)?;
        panel.footer_names.push(group.cast()?);
    }

    let hwnd = menu::create_window(w!("MuelleTrayPanel"), true)?;
    // SAFETY: `hwnd` is the live window created above and belongs to this thread.
    let target = unsafe {
        gfx.compositor
            .cast::<windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop>()?
            .CreateDesktopWindowTarget(hwnd, true)?
    };
    target.SetRoot(&root)?;

    menu::reset_dismissed();
    // SAFETY: Our own window; the previous foreground is restored on close.
    let previous = unsafe {
        let previous = GetForegroundWindow();
        SetWindowPos(hwnd, None, left, top, w, h, SWP_NOACTIVATE)?;
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = SetForegroundWindow(hwnd);
        SetCapture(hwnd);
        SetTimer(Some(hwnd), FOCUS_TIMER, 250, None);
        previous
    };
    let opened = Instant::now();
    // SAFETY: Read-only system setting query.
    let double_click = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }.max(200)));
    let mut armed = false;
    let mut last_click: Option<(u64, Instant)> = None;
    let mut context_pending = false;
    let mut context_saw_menu = false;
    let mut context_since = Instant::now();
    let mut msg = MSG::default();
    loop {
        if menu::dismissed() && !context_pending {
            break;
        }
        // SAFETY: Standard message retrieval into a valid MSG; dispatched below.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            if got.0 == 0 {
                // SAFETY: Re-posts the quit request on this thread.
                unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            }
            break;
        }
        let own = msg.hwnd == hwnd;
        let x = (msg.lParam.0 & 0xFFFF) as i16 as f32;
        let y = ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as f32;
        let mut handled = true;
        match msg.message {
            WM_TIMER if own && msg.wParam.0 == FOCUS_TIMER => {
                // A native context menu takes foreground while open. Keep the
                // panel alive underneath until the guarded menu is gone (or
                // no menu appeared within the guard window), then take input
                // back so outside clicks close the panel normally again.
                // SAFETY: Read-only query.
                let front = unsafe { GetForegroundWindow() };
                if context_pending {
                    if crate::menu_guard::active_menu() {
                        context_saw_menu = true;
                    } else if context_saw_menu
                        || context_since.elapsed() > Duration::from_millis(1600)
                    {
                        context_pending = false;
                        context_saw_menu = false;
                        menu::reset_dismissed();
                        // SAFETY: Our own live window on this thread.
                        unsafe {
                            reclaim_input(hwnd);
                            SetTimer(Some(hwnd), FOCUS_TIMER, 250, None);
                        }
                    }
                } else if front != hwnd && opened.elapsed() > Duration::from_millis(300) {
                    // Normally focus loss and capture loss arrive as
                    // WM_ACTIVATE/WM_CAPTURECHANGED (handled by menu::dismissed).
                    // Do not race a just-closed native menu here.
                }
            }
            WM_TIMER if own && msg.wParam.0 == CLICK_TIMER => {
                break;
            }
            WM_MOUSEMOVE if own => {
                panel.set_hover(panel.hit_at(x, y));
            }
            WM_MOUSEWHEEL if own => {
                let delta = (msg.wParam.0 >> 16) as i16;
                panel.scroll_by(delta);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if own => {
                if context_pending {
                    context_pending = false;
                    context_saw_menu = false;
                    menu::reset_dismissed();
                    // SAFETY: Our own live window on this thread.
                    unsafe {
                        reclaim_input(hwnd);
                        SetTimer(Some(hwnd), FOCUS_TIMER, 250, None);
                    }
                }
                if x < 0.0 || y < 0.0 || x >= width || y >= height {
                    break;
                }
                // Blank space inside the glass panel is inert, not a dismiss
                // target: keep the panel open; only outside clicks and Esc
                // close it.
                armed = panel.hit_at(x, y).is_some();
            }
            WM_LBUTTONUP if own => {
                let was_armed = armed;
                armed = false;
                if was_armed {
                    let inside = x >= 0.0 && y >= 0.0 && x < width && y < height;
                    if !inside {
                        break;
                    }
                    if let Some(index) = panel.hit_at(x, y)
                        && let Some(icon) = icons.get(index)
                    {
                        let now = Instant::now();
                        let double = last_click.is_some_and(|(id, at)| {
                            id == icon.id && now.saturating_duration_since(at) <= double_click
                        });
                        on_click(icon.id);
                        if double {
                            // A double-click is complete: the tray app has been
                            // invoked twice and the panel can close now.
                            break;
                        }
                        last_click = Some((icon.id, now));
                        // Stay open briefly so the second click of a double-click
                        // still lands on this panel instead of dismissing it.
                        // SAFETY: Our own live window on this thread.
                        unsafe {
                            SetTimer(
                                Some(hwnd),
                                CLICK_TIMER,
                                double_click.as_millis() as u32 + 40,
                                None,
                            );
                        }
                    }
                }
            }
            WM_RBUTTONUP if own => {
                if let Some(index) = panel.hit_at(x, y)
                    && let Some(icon) = icons.get(index)
                {
                    on_context(icon.id);
                    last_click = None;
                    context_pending = true;
                    context_saw_menu = false;
                    context_since = Instant::now();
                    menu::reset_dismissed();
                    // SAFETY: Our own live window; poll the guard a little
                    // faster while a native context menu is coming and going.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), CLICK_TIMER);
                        SetTimer(Some(hwnd), FOCUS_TIMER, 120, None);
                    }
                }
            }
            WM_MOUSEACTIVATE if own => {
                handled = false;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if own => {
                if msg.wParam.0 == VK_ESCAPE.0 as usize {
                    break;
                }
            }
            WM_KEYUP if own => {}
            _ => handled = false,
        }
        if !handled {
            // SAFETY: Dispatching the message retrieved above.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    // SAFETY: Our own window, captured and owning the timer above.
    unsafe {
        let foreground = GetForegroundWindow();
        let restore = foreground == hwnd || foreground == owner;
        let _ = KillTimer(Some(hwnd), FOCUS_TIMER);
        let _ = KillTimer(Some(hwnd), CLICK_TIMER);
        let _ = ReleaseCapture();
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        if restore {
            let _ = SetForegroundWindow(previous);
        }
    }
    Ok(())
}
