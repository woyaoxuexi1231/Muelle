//! Muelle's own calendar flyout, drawn with the same glass material as the
//! dock bar (DirectComposition, host backdrop, theme panel) and opened by
//! clicking the clock in the top bar. Replaces Windows' native calendar
//! flyout so the whole top bar stays in one visual language.

use std::time::{Duration, Instant};

use anyhow::Result;
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionRoundedRectangleGeometry, ContainerVisual, ShapeVisual,
        },
    },
    Win32::{
        Foundation::WPARAM,
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::SystemInformation::GetLocalTime,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{
                ReleaseCapture, SetCapture, VK_ESCAPE,
            },
            WindowsAndMessaging::{
                DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, MSG,
                PostMessageW, PostQuitMessage, SW_SHOWNA, SWP_NOACTIVATE, SetForegroundWindow,
                SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_KEYDOWN, WM_KEYUP,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NULL,
                WM_SYSKEYDOWN, WM_TIMER,
            },
        },
    },
    core::{Interface, w},
};

use windows_numerics::{Vector2, Vector3};

use crate::{
    appearance::Look,
    gfx::{Gfx, Ink},
    menu,
};

const WIDTH: f32 = 332.0;
const HEIGHT: f32 = 388.0;
const PAD: f32 = 14.0;
const HEADER_H: f32 = 46.0;
const WEEKDAY_H: f32 = 24.0;
const ROW_H: f32 = 43.0;
const GRID_ROWS: i32 = 6;
const TODAY_BTN: f32 = 46.0;
const ARROW_BTN: f32 = 26.0;
const FOCUS_TIMER: usize = 1;

const WEEKDAYS: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];
const WEEKDAYS_LONG: [&str; 7] = [
    "星期日",
    "星期一",
    "星期二",
    "星期三",
    "星期四",
    "星期五",
    "星期六",
];

#[derive(Clone, Copy)]
struct Today {
    year: i32,
    month: u32,
    day: u32,
    /// 0 = Sunday
    weekday: u32,
    hour: u16,
    minute: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Prev,
    Next,
    Today,
    Notifications,
    Day { year: i32, month: u32, day: u32, in_month: bool },
}

struct Calendar<'a> {
    gfx: &'a Gfx,
    scale: f32,
    look: Look,
    dark: bool,
    ink: Ink,
    today: Today,
    year: i32,
    month: u32,
    content: ContainerVisual,
    hits: Vec<(windows::Win32::Foundation::RECT, Hit)>,
    hover: ShapeVisual,
    hover_geom: CompositionRoundedRectangleGeometry,
    open_notifications: bool,
}

fn weekday_of(year: i32, month: u32, day: u32) -> u32 {
    // Sakamoto's algorithm, 1 January 1 AD = Monday in the proleptic calendar
    // shifted so Sunday = 0.
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    let m = month as usize;
    if m < 3 {
        y -= 1;
    }
    let w = (y + y / 4 - y / 100 + y / 400 + T[m - 1] + day as i32).rem_euclid(7);
    w as u32
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

fn add_round_shape(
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

impl Calendar<'_> {
    fn rebuild(&mut self) -> Result<()> {
        let gfx = self.gfx;
        let scale = self.scale;
        let px = |logical: f32| (logical * scale).round();
        let width = px(WIDTH);
        let height = px(HEIGHT);
        let children = self.content.Children()?;
        children.RemoveAll()?;
        self.hits.clear();

        let ink = self.ink;
        let c = &gfx.compositor;
        let dim_text = |text: &str, size: f32, bold: bool, ink: Ink, opacity: f32| -> Result<()> {
            let brush = gfx.text_brush_sized(text, scale, size, bold, ink)?;
            let group = c.CreateContainerVisual()?;
            menu::add_sprite(
                &group.Children()?,
                brush.brush.cast()?,
                0.0,
                0.0,
                brush.width,
                brush.height,
            )?;
            group.SetOpacity(opacity)?;
            children.InsertAtTop(&group)?;
            Ok(())
        };
        let _ = dim_text;

        // Header: month title.
        let title = format!("{}年{}月", self.year, self.month);
        let title_brush = gfx.text_brush_sized(&title, scale, 16.0, true, ink)?;
        menu::add_sprite(
            &children,
            title_brush.brush.cast()?,
            px(PAD),
            px(12.0),
            title_brush.width,
            title_brush.height,
        )?;

        // Header buttons: [今天] [‹] [›]
        let top = px(9.0);
        let btn_h = px(28.0);
        let next_x = px(WIDTH - PAD - ARROW_BTN);
        let prev_x = px(WIDTH - PAD - ARROW_BTN - 4.0 - ARROW_BTN);
        let today_w = px(TODAY_BTN);
        let today_x = prev_x - px(6.0) - today_w;
        let hover_fill = if self.dark {
            menu::rgba(255, 255, 255, 26)
        } else {
            menu::rgba(0, 0, 0, 16)
        };
        let button_fill = if self.dark {
            menu::rgba(255, 255, 255, 16)
        } else {
            menu::rgba(0, 0, 0, 12)
        };
        add_round_shape(&children, today_x, top, today_w, btn_h, px(8.0), button_fill)?;
        let today_label = gfx.text_brush_sized("今天", scale, 12.5, false, ink)?;
        menu::add_sprite(
            &children,
            today_label.brush.cast()?,
            today_x + (today_w - today_label.width) / 2.0,
            top + (btn_h - today_label.height) / 2.0,
            today_label.width,
            today_label.height,
        )?;
        self.hits.push((
            windows::Win32::Foundation::RECT {
                left: today_x as i32,
                top: top as i32,
                right: (today_x + today_w) as i32,
                bottom: (top + btn_h) as i32,
            },
            Hit::Today,
        ));
        for (glyph, x, hit) in [("‹", prev_x, Hit::Prev), ("›", next_x, Hit::Next)] {
            add_round_shape(&children, x, top, px(ARROW_BTN), btn_h, px(8.0), hover_fill)?;
            let brush = gfx.text_brush_sized(glyph, scale, 19.0, false, ink)?;
            menu::add_sprite(
                &children,
                brush.brush.cast()?,
                x + (px(ARROW_BTN) - brush.width) / 2.0,
                top + (btn_h - brush.height) / 2.0 - px(1.0),
                brush.width,
                brush.height,
            )?;
            self.hits.push((
                windows::Win32::Foundation::RECT {
                    left: x as i32,
                    top: top as i32,
                    right: (x + px(ARROW_BTN)) as i32,
                    bottom: (top + btn_h) as i32,
                },
                hit,
            ));
        }

        // Weekday header.
        let col_w = (width - px(PAD) * 2.0) / 7.0;
        let grid_left = px(PAD);
        let weekday_top = px(HEADER_H);
        for (index, name) in WEEKDAYS.iter().enumerate() {
            let brush = gfx.text_brush_sized(name, scale, 11.0, false, ink)?;
            let cx = grid_left + col_w * (index as f32 + 0.5);
            let group = c.CreateContainerVisual()?;
            menu::add_sprite(
                &group.Children()?,
                brush.brush.cast()?,
                cx - brush.width / 2.0,
                weekday_top + (px(WEEKDAY_H) - brush.height) / 2.0,
                brush.width,
                brush.height,
            )?;
            group.SetOpacity(0.6)?;
            children.InsertAtTop(&group)?;
        }

        // Day grid: 6 weeks starting from the Sunday on/before the 1st.
        let grid_top = px(HEADER_H + WEEKDAY_H);
        let row_h = px(ROW_H);
        let cell = px(36.0);
        let first_weekday = weekday_of(self.year, self.month, 1) as i32;
        let prev_month = if self.month == 1 {
            (self.year - 1, 12)
        } else {
            (self.year, self.month - 1)
        };
        let next_month = if self.month == 12 {
            (self.year + 1, 1)
        } else {
            (self.year, self.month + 1)
        };
        let accent = menu::accent();
        for row in 0..GRID_ROWS {
            for col in 0..7 {
                let index = row * 7 + col - first_weekday;
                let (cy, cm, cd, in_month);
                if index < 0 {
                    cm = prev_month.1;
                    cy = prev_month.0;
                    cd = (days_in_month(cy, cm) as i32 + index + 1) as u32;
                    in_month = false;
                } else {
                    let dim = days_in_month(self.year, self.month) as i32;
                    if index >= dim {
                        cy = next_month.0;
                        cm = next_month.1;
                        cd = (index - dim + 1) as u32;
                        in_month = false;
                    } else {
                        cy = self.year;
                        cm = self.month;
                        cd = index as u32 + 1;
                        in_month = true;
                    }
                }
                let cell_x = grid_left + col_w * col as f32 + (col_w - cell) / 2.0;
                let cell_y = grid_top + row_h * row as f32 + (row_h - cell) / 2.0;
                let cx = cell_x + cell / 2.0;
                let cy_center = cell_y + cell / 2.0;
                let is_today = cy == self.today.year
                    && cm == self.today.month
                    && cd == self.today.day;
                if is_today {
                    add_round_shape(
                        &children, cell_x, cell_y, cell, cell, cell / 2.0, accent,
                    )?;
                }
                let text_ink = if is_today {
                    Ink::Light
                } else {
                    ink
                };
                let brush =
                    gfx.text_brush_sized(&cd.to_string(), scale, 13.5, is_today, text_ink)?;
                let group = c.CreateContainerVisual()?;
                menu::add_sprite(
                    &group.Children()?,
                    brush.brush.cast()?,
                    cx - brush.width / 2.0,
                    cy_center - brush.height / 2.0,
                    brush.width,
                    brush.height,
                )?;
                if !in_month && !is_today {
                    group.SetOpacity(0.32)?;
                }
                children.InsertAtTop(&group)?;
                self.hits.push((
                    windows::Win32::Foundation::RECT {
                        left: (grid_left + col_w * col as f32) as i32,
                        top: (grid_top + row_h * row as f32) as i32,
                        right: (grid_left + col_w * (col as f32 + 1.0)) as i32,
                        bottom: (grid_top + row_h * (row as f32 + 1.0)) as i32,
                    },
                    Hit::Day {
                        year: cy,
                        month: cm,
                        day: cd,
                        in_month,
                    },
                ));
            }
        }

        // Footer: a "通知中心" button (restores notification access that the
        // clock click used to provide), today's date, and the clock.
        let line_y = px(HEIGHT - 48.0);
        menu::add_sprite(
            &children,
            c.CreateColorBrushWithColor(if self.dark {
                menu::rgba(255, 255, 255, 30)
            } else {
                menu::rgba(0, 0, 0, 24)
            })?
            .cast()?,
            px(PAD),
            line_y,
            width - px(PAD) * 2.0,
            scale.max(1.0).floor(),
        )?;
        let notice_label = gfx.text_brush_sized("通知中心", scale, 12.0, false, ink)?;
        let btn_w = notice_label.width + px(18.0);
        let btn_h = px(24.0);
        let btn_x = px(PAD);
        let btn_y = px(HEIGHT - 36.0);
        add_round_shape(
            &children,
            btn_x,
            btn_y,
            btn_w,
            btn_h,
            px(8.0),
            button_fill,
        )?;
        menu::add_sprite(
            &children,
            notice_label.brush.cast()?,
            btn_x + (btn_w - notice_label.width) / 2.0,
            btn_y + (btn_h - notice_label.height) / 2.0,
            notice_label.width,
            notice_label.height,
        )?;
        self.hits.push((
            windows::Win32::Foundation::RECT {
                left: btn_x as i32,
                top: btn_y as i32,
                right: (btn_x + btn_w) as i32,
                bottom: (btn_y + btn_h) as i32,
            },
            Hit::Notifications,
        ));
        let date_text = format!(
            "{}月{}日 {}",
            self.today.month,
            self.today.day,
            WEEKDAYS_LONG[self.today.weekday as usize % 7]
        );
        let date_brush = gfx.text_brush_sized(&date_text, scale, 12.0, false, ink)?;
        let date_x = btn_x + btn_w + px(12.0);
        menu::add_sprite(
            &children,
            date_brush.brush.cast()?,
            date_x,
            px(HEIGHT - 32.0),
            date_brush.width,
            date_brush.height,
        )?;
        let time_text = format!("{:02}:{:02}", self.today.hour, self.today.minute);
        let time_brush = gfx.text_brush_sized(&time_text, scale, 12.0, false, ink)?;
        menu::add_sprite(
            &children,
            time_brush.brush.cast()?,
            width - px(PAD) - time_brush.width,
            px(HEIGHT - 32.0),
            time_brush.width,
            time_brush.height,
        )?;        let _ = height;
        Ok(())
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<(windows::Win32::Foundation::RECT, Hit)> {
        self.hits
            .iter()
            .find(|(rect, _)| {
                x >= rect.left as f32
                    && x < rect.right as f32
                    && y >= rect.top as f32
                    && y < rect.bottom as f32
            })
            .copied()
    }

    fn set_hover(&self, hit: Option<(windows::Win32::Foundation::RECT, Hit)>) {
        let Some((rect, kind)) = hit else {
            let _ = self.hover.SetIsVisible(false);
            return;
        };
        let scale = self.scale;
        let cell = (36.0 * scale).round();
        let (x, y, w, h, radius) = match kind {
            Hit::Day { .. } => {
                let cx = (rect.left as f32 + rect.right as f32) / 2.0;
                let cy = (rect.top as f32 + rect.bottom as f32) / 2.0;
                (cx - cell / 2.0, cy - cell / 2.0, cell, cell, cell / 2.0)
            }
            _ => {
                let margin = (3.0 * scale).round();
                (
                    rect.left as f32 + margin * 0.35,
                    rect.top as f32 + margin,
                    (rect.right - rect.left) as f32 - margin * 0.7,
                    (rect.bottom - rect.top) as f32 - margin * 2.0,
                    8.0 * scale,
                )
            }
        };
        let _ = self.hover_geom.SetSize(Vector2 { X: w, Y: h });
        let _ = self.hover_geom.SetCornerRadius(Vector2 { X: radius, Y: radius });
        let _ = self.hover.SetSize(Vector2 { X: w, Y: h });
        let _ = self.hover.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 });
        let _ = self.hover.SetIsVisible(true);
    }

    fn click(&mut self, hit: Option<Hit>) -> Result<bool> {
        match hit {
            Some(Hit::Notifications) => {
                self.open_notifications = true;
                return Ok(false);
            }
            Some(Hit::Prev) => {
                if self.month == 1 {
                    self.month = 12;
                    self.year -= 1;
                } else {
                    self.month -= 1;
                }
                self.rebuild()?;
            }
            Some(Hit::Next) => {
                if self.month == 12 {
                    self.month = 1;
                    self.year += 1;
                } else {
                    self.month += 1;
                }
                self.rebuild()?;
            }
            Some(Hit::Today) => {
                self.year = self.today.year;
                self.month = self.today.month;
                self.rebuild()?;
            }
            Some(Hit::Day {
                year,
                month,
                in_month: false,
                ..
            }) => {
                self.year = year;
                self.month = month;
                self.rebuild()?;
            }
            _ => {}
        }
        Ok(true)
    }
}

fn local_today() -> Today {
    // SAFETY: GetLocalTime returns the current local time by value.
    let now = unsafe { GetLocalTime() };
    Today {
        year: i32::from(now.wYear),
        month: u32::from(now.wMonth),
        day: u32::from(now.wDay),
        weekday: u32::from(now.wDayOfWeek),
        hour: now.wHour,
        minute: now.wMinute,
    }
}

/// Shows the calendar below `anchor` (the centre of the clock on the bar).
/// Runs a modal loop that keeps dispatching other windows' messages so the
/// dock stays alive.
pub fn show(gfx: &Gfx, owner: windows::Win32::Foundation::HWND, anchor: windows::Win32::Foundation::POINT, look: Look) -> bool {
    match run(gfx, owner, anchor, look) {
        Ok(open_notifications) => open_notifications,
        Err(error) => {
            muelle_shell::log::line(&format!("calendario: {error:#}"));
            false
        }
    }
}

fn run(
    gfx: &Gfx,
    owner: windows::Win32::Foundation::HWND,
    anchor: windows::Win32::Foundation::POINT,
    look: Look,
) -> Result<bool> {
    let scale = muelle_shell::system::monitor_at(anchor)
        .map(|monitor| monitor.scale)
        .unwrap_or_else(|| {
            // SAFETY: Read-only query on the owner window.
            unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0
        });
    let px = |logical: f32| (logical * scale).round();
    let width = px(WIDTH);
    let height = px(HEIGHT);
    let w = width as i32;
    let h = height as i32;
    let margin = px(6.0) as i32;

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
    let left = (anchor.x - w / 2).clamp(
        screen.left + margin,
        (screen.right - margin - w).max(screen.left + margin),
    );
    let top = if crate::fork::stage::MENUBAR_AT_BOTTOM {
        anchor.y - h
    } else {
        anchor.y
    }
    .clamp(
        screen.top + margin,
        (screen.bottom - margin - h).max(screen.top + margin),
    );

    let c = &gfx.compositor;
    let dark = !look.light;
    let ink = if dark { Ink::Light } else { Ink::Dark };
    let root = c.CreateContainerVisual()?;
    root.SetSize(Vector2 {
        X: width,
        Y: height,
    })?;
    let layers = root.Children()?;
    menu::draw_popup_background(gfx, &layers, look, width, height, scale)?;

    let content = c.CreateContainerVisual()?;
    content.SetSize(Vector2 {
        X: width,
        Y: height,
    })?;
    layers.InsertAtTop(&content)?;

    // Hover spot shared by every clickable cell/button.
    let hover_geom = c.CreateRoundedRectangleGeometry()?;
    hover_geom.SetSize(Vector2 { X: 1.0, Y: 1.0 })?;
    let hover_shape = c.CreateSpriteShapeWithGeometry(&hover_geom)?;
    hover_shape.SetFillBrush(&c.CreateColorBrushWithColor(if dark {
        menu::rgba(255, 255, 255, 26)
    } else {
        menu::rgba(0, 0, 0, 16)
    })?)?;
    let hover = c.CreateShapeVisual()?;
    hover.Shapes()?.Append(&hover_shape)?;
    hover.SetSize(Vector2 { X: 1.0, Y: 1.0 })?;
    hover.SetIsVisible(false)?;
    layers.InsertAtTop(&hover)?;

    let today = local_today();
    let mut calendar = Calendar {
        gfx,
        scale,
        look,
        dark,
        ink,
        today,
        year: today.year,
        month: today.month,
        content,
        hits: Vec::new(),
        hover: hover.clone(),
        hover_geom,
        open_notifications: false,
    };
    calendar.rebuild()?;

    let hwnd = menu::create_window(w!("MuelleMenu"), true)?;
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
    let mut armed = false;
    let mut msg = MSG::default();
    loop {
        if menu::dismissed() {
            break;
        }
        // SAFETY: Standard message retrieval into a valid MSG; dispatch below.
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
                // SAFETY: Read-only query.
                let front = unsafe { GetForegroundWindow() };
                if front != hwnd && opened.elapsed() > Duration::from_millis(300) {
                    break;
                }
            }
            WM_MOUSEMOVE if own => {
                calendar.set_hover(calendar.hit_at(x, y));
            }
            WM_LBUTTONDOWN if own => {
                if x < 0.0 || y < 0.0 || x >= width || y >= height {
                    break;
                }
                armed = true;
            }
            WM_LBUTTONUP if own => {
                if armed {
                    let hit = calendar.hit_at(x, y).map(|(_, hit)| hit);
                    let inside = x >= 0.0 && y >= 0.0 && x < width && y < height;
                    if !inside {
                        break;
                    }
                    if !calendar.click(hit)? {
                        break;
                    }
                    calendar.set_hover(calendar.hit_at(x, y));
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
        let _ = ReleaseCapture();
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), windows::Win32::Foundation::LPARAM(0));
        if restore {
            let _ = SetForegroundWindow(previous);
        }
    }
    Ok(calendar.open_notifications)
}