//! Muelle's own notification center, drawn with the same glass material as
//! the dock bar and the calendar flyout. It replaces Windows' Notification
//! Center flyout (which the hidden taskbar cannot open) and lists the active
//! toasts Windows keeps in its notification database.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use anyhow::Result;
use chrono::{Datelike, Local, TimeZone, Timelike};
use muelle_shell::{
    app_badges::{Toast, load_toasts},
    icons::{IconImage, load_icon},
};
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionRoundedRectangleGeometry, ContainerVisual, ShapeVisual,
        },
    },
    Win32::{
        Foundation::{HWND, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE},
            WindowsAndMessaging::{
                DestroyWindow, DispatchMessageW, GetForegroundWindow, GetMessageW, KillTimer, MSG,
                PostMessageW, PostQuitMessage, SW_SHOWNA, SWP_NOACTIVATE, SetForegroundWindow,
                SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_KEYDOWN, WM_KEYUP,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
                WM_NULL, WM_SYSKEYDOWN, WM_TIMER,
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

const WIDTH: f32 = 376.0;
const PAD: f32 = 12.0;
const HEADER_H: f32 = 46.0;
const FOOTER_H: f32 = 44.0;
const CARD_H: f32 = 72.0;
const CARD_GAP: f32 = 8.0;
const MAX_ROWS: usize = 4;
const MAX_TOASTS: usize = 60;
const FOCUS_TIMER: usize = 1;
const SCROLL_TIMER: usize = 2;
const SCROLL_TICK_MS: u32 = 15;
const BELL_GLYPH: char = '\u{EA8F}';

/// What the panel asks the caller to do after it closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CenterAction {
    None,
    /// Mark the bell as read and close the panel.
    MarkRead,
    /// Open Windows' notification settings page.
    OpenSettings,
    /// Open the notification's app, preferring `target` and falling back to
    /// `fallback`.
    Open { target: String, fallback: String },
}

#[derive(Clone, Debug)]
struct ToastView {
    toast: Toast,
    app_name: String,
    icon: Option<IconImage>,
    target: String,
    fallback: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Card(usize),
    MarkRead,
    Settings,
}

struct Panel {
    scale: f32,
    width: f32,
    height: f32,
    list_top: f32,
    list_h: f32,
    card_h: f32,
    list: ContainerVisual,
    hover: ShapeVisual,
    hover_geom: CompositionRoundedRectangleGeometry,
    card_tops: Vec<f32>,
    views: Vec<ToastView>,
    fixed_hits: Vec<(RECT, Hit)>,
    scroll: f32,
    scroll_target: f32,
    max_scroll: f32,
    scroll_thumb: Option<(ShapeVisual, f32)>,
}

fn px(scale: f32, logical: f32) -> f32 {
    (logical * scale).round()
}

fn add_round_shape(
    layers: &windows::UI::Composition::VisualCollection,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    color: Color,
) -> Result<(ShapeVisual, CompositionRoundedRectangleGeometry)> {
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
    Ok((visual, geom))
}

fn app_parsing_name(app_id: &str) -> String {
    if app_id.starts_with("shell:")
        || app_id.contains('\\')
        || app_id.contains(":\\")
        || app_id.ends_with(".exe")
    {
        app_id.to_owned()
    } else {
        format!("shell:AppsFolder\\{app_id}")
    }
}

fn app_display_name(app_id: &str) -> String {
    if app_id.is_empty() {
        return "通知".to_owned();
    }
    let parsing = app_parsing_name(app_id);
    if let Some(name) = muelle_shell::names::shell_display_name(&parsing)
        && !name.trim().is_empty()
    {
        return name;
    }
    if parsing != app_id
        && let Some(name) = muelle_shell::names::shell_display_name(app_id)
        && !name.trim().is_empty()
    {
        return name;
    }
    let fallback = crate::assets::fallback_name(app_id);
    if fallback.trim().is_empty() {
        "通知".to_owned()
    } else {
        fallback
    }
}

fn load_app_icon(app_id: &str, side: u32) -> Option<IconImage> {
    if app_id.is_empty() {
        return None;
    }
    let parsing = app_parsing_name(app_id);
    load_icon(&parsing, side)
        .ok()
        .or_else(|| (parsing != app_id).then(|| load_icon(app_id, side).ok()).flatten())
}

fn open_targets(app_id: &str, launch: &str) -> (String, String) {
    let target = launch.trim();
    let target = if target.is_empty() {
        app_parsing_name(app_id)
    } else {
        target.to_owned()
    };
    let fallback = app_parsing_name(app_id);
    (target, fallback)
}

fn format_time(unix: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let Some(when) = Local.timestamp_opt(unix, 0).single() else {
        return String::new();
    };
    let now = Local::now();
    let day = when.date_naive();
    let today = now.date_naive();
    if day == today {
        format!("{:02}:{:02}", when.hour(), when.minute())
    } else if day == today - chrono::Duration::days(1) {
        format!("昨天 {:02}:{:02}", when.hour(), when.minute())
    } else if when.year() == now.year() {
        format!(
            "{}月{}日 {:02}:{:02}",
            when.month(),
            when.day(),
            when.hour(),
            when.minute()
        )
    } else {
        format!("{}年{}月{}日", when.year(), when.month(), when.day())
    }
}

fn load_views(scale: f32) -> Vec<ToastView> {
    let toasts = load_toasts();
    let mut cache: HashMap<String, (String, Option<IconImage>)> = HashMap::new();
    let side = px(scale, 32.0) as u32;
    let mut views = Vec::new();
    for toast in toasts.into_iter().take(MAX_TOASTS) {
        let (app_name, icon) = cache
            .entry(toast.app_id.clone())
            .or_insert_with(|| {
                (
                    app_display_name(&toast.app_id),
                    load_app_icon(&toast.app_id, side),
                )
            })
            .clone();
        let (target, fallback) = open_targets(&toast.app_id, &toast.launch);
        views.push(ToastView {
            toast,
            app_name,
            icon,
            target,
            fallback,
        });
    }
    views
}

impl Panel {
    fn set_hover(&self, hit: Option<Hit>) {
        let Some(hit) = hit else {
            self.hover.SetIsVisible(false).ok();
            return;
        };
        let rect = match hit {
            Hit::Card(index) => {
                let Some(&top) = self.card_tops.get(index) else {
                    self.hover.SetIsVisible(false).ok();
                    return;
                };
                let y = self.list_top + top - self.scroll;
                if y < self.list_top - 0.5 || y + self.card_h > self.list_top + self.list_h + 0.5 {
                    self.hover.SetIsVisible(false).ok();
                    return;
                }
                (
                    px(self.scale, PAD),
                    y,
                    self.width - px(self.scale, PAD) * 2.0,
                    self.card_h,
                    px(self.scale, 12.0),
                )
            }
            Hit::MarkRead | Hit::Settings => {
                let Some((rect, _)) = self.fixed_hits.iter().find(|(_, h)| *h == hit) else {
                    self.hover.SetIsVisible(false).ok();
                    return;
                };
                let margin = px(self.scale, 2.0);
                (
                    rect.left as f32 + margin,
                    rect.top as f32 + margin,
                    (rect.right - rect.left) as f32 - margin * 2.0,
                    (rect.bottom - rect.top) as f32 - margin * 2.0,
                    px(self.scale, 8.0),
                )
            }
        };
        let _ = self.hover_geom.SetSize(Vector2 {
            X: rect.2,
            Y: rect.3,
        });
        let _ = self
            .hover_geom
            .SetCornerRadius(Vector2 { X: rect.4, Y: rect.4 });
        let _ = self.hover.SetSize(Vector2 {
            X: rect.2,
            Y: rect.3,
        });
        let _ = self
            .hover
            .SetOffset(Vector3 { X: rect.0, Y: rect.1, Z: 0.0 });
        let _ = self.hover.SetIsVisible(true);
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<Hit> {
        if x < 0.0 || y < 0.0 || x >= self.width || y >= self.height {
            return None;
        }
        for (rect, hit) in &self.fixed_hits {
            if x >= rect.left as f32
                && x < rect.right as f32
                && y >= rect.top as f32
                && y < rect.bottom as f32
            {
                return Some(*hit);
            }
        }
        if y < self.list_top || y >= self.list_top + self.list_h {
            return None;
        }
        let card_left = px(self.scale, PAD);
        if x < card_left || x >= self.width - card_left {
            return None;
        }
        let content_y = y - self.list_top + self.scroll;
        self.card_tops
            .iter()
            .enumerate()
            .find_map(|(index, &top)| {
                (content_y >= top && content_y < top + self.card_h).then_some(Hit::Card(index))
            })
    }

    fn apply_scroll(&self) -> Result<()> {
        self.list.SetOffset(Vector3 {
            X: 0.0,
            Y: self.list_top - self.scroll,
            Z: 0.0,
        })?;
        if let Some((thumb, thumb_h)) = &self.scroll_thumb {
            let travel = (self.list_h - thumb_h).max(0.0);
            let fraction = if self.max_scroll > 0.0 {
                (self.scroll / self.max_scroll).clamp(0.0, 1.0)
            } else {
                0.0
            };
            thumb.SetOffset(Vector3 {
                X: 0.0,
                Y: self.list_top + travel * fraction,
                Z: 0.0,
            })?;
        }
        Ok(())
    }
}

fn build_panel(
    gfx: &Gfx,
    scale: f32,
    width: f32,
    height: f32,
    list_top: f32,
    list_h: f32,
    card_h: f32,
    stride: f32,
    content: &ContainerVisual,
    look: Look,
    views: Vec<ToastView>,
) -> Result<Panel> {
    let dark = !look.light;
    let ink = if dark { Ink::Light } else { Ink::Dark };
    let c = &gfx.compositor;
    let children = content.Children()?;
    let count = views.len();

    // Header.
    let title = gfx.text_brush_sized("通知中心", scale, 17.0, true, ink)?;
    menu::add_sprite(
        &children,
        title.brush.cast()?,
        px(scale, PAD),
        px(scale, 12.0),
        title.width,
        title.height,
    )?;
    let subtitle_text = if count == 0 {
        "暂无通知".to_owned()
    } else {
        format!("{count} 条")
    };
    let subtitle = gfx.text_brush_sized(&subtitle_text, scale, 11.5, false, ink)?;
    let subtitle_group = c.CreateContainerVisual()?;
    menu::add_sprite(
        &subtitle_group.Children()?,
        subtitle.brush.cast()?,
        px(scale, PAD) + title.width + px(scale, 8.0),
        px(scale, 18.0),
        subtitle.width,
        subtitle.height,
    )?;
    subtitle_group.SetOpacity(0.58)?;
    children.InsertAtTop(&subtitle_group)?;

    let button_fill = if dark {
        menu::rgba(255, 255, 255, 16)
    } else {
        menu::rgba(0, 0, 0, 11)
    };
    let settings_label = gfx.text_brush_sized("设置", scale, 11.5, false, ink)?;
    let settings_w = settings_label.width + px(scale, 22.0);
    let settings_h = px(scale, 26.0);
    let settings_x = width - px(scale, PAD) - settings_w;
    let settings_y = px(scale, 10.0);
    add_round_shape(
        &children,
        settings_x,
        settings_y,
        settings_w,
        settings_h,
        px(scale, 8.0),
        button_fill,
    )?;
    menu::add_sprite(
        &children,
        settings_label.brush.cast()?,
        settings_x + (settings_w - settings_label.width) / 2.0,
        settings_y + (settings_h - settings_label.height) / 2.0,
        settings_label.width,
        settings_label.height,
    )?;
    let mut fixed_hits = vec![(
        RECT {
            left: settings_x as i32,
            top: settings_y as i32,
            right: (settings_x + settings_w) as i32,
            bottom: (settings_y + settings_h) as i32,
        },
        Hit::Settings,
    )];

    // Divider under the header.
    menu::add_sprite(
        &children,
        c.CreateColorBrushWithColor(if dark {
            menu::rgba(255, 255, 255, 26)
        } else {
            menu::rgba(0, 0, 0, 20)
        })?
        .cast()?,
        px(scale, PAD),
        list_top - px(scale, 5.0),
        width - px(scale, PAD) * 2.0,
        scale.max(1.0).floor(),
    )?;

    // Clipped scrolling list.
    let clip_container = c.CreateContainerVisual()?;
    let clip_geom = c.CreateRectangleGeometry()?;
    clip_geom.SetSize(Vector2 {
        X: width,
        Y: list_h,
    })?;
    clip_geom.SetOffset(Vector2 { X: 0.0, Y: list_top })?;
    clip_container.SetClip(&c.CreateGeometricClipWithGeometry(&clip_geom)?)?;
    children.InsertAtTop(&clip_container)?;
    let list = c.CreateContainerVisual()?;
    clip_container.Children()?.InsertAtTop(&list)?;
    list.SetOffset(Vector3 {
        X: 0.0,
        Y: list_top,
        Z: 0.0,
    })?;
    let list_children = list.Children()?;

    let card_left = px(scale, PAD);
    let card_w = width - card_left * 2.0;
    let card_fill = if dark {
        menu::rgba(255, 255, 255, 13)
    } else {
        menu::rgba(0, 0, 0, 9)
    };
    let mut card_tops = Vec::with_capacity(count);

    if views.is_empty() {
        let bell = gfx.glyph_brush(&[(BELL_GLYPH, 1.0)], scale * 1.7, ink)?;
        let bell_group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &bell_group.Children()?,
            bell.brush.cast()?,
            (width - bell.width) / 2.0,
            list_top + list_h * 0.5 - bell.height * 0.5 - px(scale, 14.0),
            bell.width,
            bell.height,
        )?;
        bell_group.SetOpacity(0.42)?;
        children.InsertAtTop(&bell_group)?;
        let empty = gfx.text_brush_sized("暂无通知", scale, 13.0, false, ink)?;
        menu::add_sprite(
            &children,
            empty.brush.cast()?,
            (width - empty.width) / 2.0,
            list_top + list_h * 0.5 + px(scale, 20.0),
            empty.width,
            empty.height,
        )?;
        let hint = gfx.text_brush_sized("新消息会出现在这里", scale, 11.0, false, ink)?;
        let hint_group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &hint_group.Children()?,
            hint.brush.cast()?,
            (width - hint.width) / 2.0,
            list_top + list_h * 0.5 + px(scale, 40.0),
            hint.width,
            hint.height,
        )?;
        hint_group.SetOpacity(0.45)?;
        children.InsertAtTop(&hint_group)?;
    }

    for (index, view) in views.iter().enumerate() {
        let top = index as f32 * stride;
        card_tops.push(top);
        let group = c.CreateContainerVisual()?;
        group.SetOffset(Vector3 {
            X: 0.0,
            Y: top,
            Z: 0.0,
        })?;
        let card = group.Children()?;
        add_round_shape(
            &card,
            card_left,
            0.0,
            card_w,
            card_h,
            px(scale, 12.0),
            card_fill,
        )?;

        let icon_side = px(scale, 32.0);
        let icon_x = card_left + px(scale, 10.0);
        let icon_y = px(scale, 11.0);
        let mut icon_drawn = false;
        if let Some(icon) = &view.icon
            && let Ok(brush) = gfx.icon_brush(icon, icon_side as u32)
        {
            menu::add_sprite(
                &card,
                brush.cast()?,
                icon_x,
                icon_y,
                icon_side,
                icon_side,
            )?;
            icon_drawn = true;
        }
        if !icon_drawn {
            let initial = view
                .app_name
                .chars()
                .find(|ch| !ch.is_whitespace())
                .map(|ch| ch.to_uppercase().collect::<String>())
                .unwrap_or_else(|| "?".to_owned());
            add_round_shape(
                &card,
                icon_x,
                icon_y,
                icon_side,
                icon_side,
                px(scale, 9.0),
                menu::accent(),
            )?;
            let letter = gfx.text_brush_sized(&initial, scale, 14.0, true, Ink::Light)?;
            menu::add_sprite(
                &card,
                letter.brush.cast()?,
                icon_x + (icon_side - letter.width) / 2.0,
                icon_y + (icon_side - letter.height) / 2.0,
                letter.width,
                letter.height,
            )?;
        }

        let text_x = card_left + px(scale, 52.0);
        let text_max = card_left + card_w - px(scale, 12.0) - text_x;
        let time = format_time(view.toast.arrival);
        let time_brush = gfx.text_brush_sized(&time, scale, 10.5, false, ink)?;
        let time_x = card_left + card_w - px(scale, 12.0) - time_brush.width;
        let time_group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &time_group.Children()?,
            time_brush.brush.cast()?,
            time_x,
            px(scale, 9.0),
            time_brush.width,
            time_brush.height,
        )?;
        time_group.SetOpacity(0.5)?;
        card.InsertAtTop(&time_group)?;

        let name_max = (time_x - px(scale, 8.0) - text_x).max(px(scale, 40.0));
        let name = gfx.text_brush_fitted(&view.app_name, scale, 11.5, false, ink, name_max)?;
        let name_group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &name_group.Children()?,
            name.brush.cast()?,
            text_x,
            px(scale, 8.0),
            name.width,
            name.height,
        )?;
        name_group.SetOpacity(0.62)?;
        card.InsertAtTop(&name_group)?;

        let title_text = if view.toast.title.is_empty() {
            view.app_name.as_str()
        } else {
            view.toast.title.as_str()
        };
        let title = gfx.text_brush_fitted(title_text, scale, 13.5, true, ink, text_max)?;
        menu::add_sprite(
            &card,
            title.brush.cast()?,
            text_x,
            px(scale, 25.0),
            title.width,
            title.height,
        )?;
        if !view.toast.body.is_empty() {
            let body =
                gfx.text_brush_fitted(&view.toast.body, scale, 12.2, false, ink, text_max)?;
            let body_group = c.CreateContainerVisual()?;
            menu::add_sprite(
                &body_group.Children()?,
                body.brush.cast()?,
                text_x,
                px(scale, 44.0),
                body.width,
                body.height,
            )?;
            body_group.SetOpacity(0.76)?;
            card.InsertAtTop(&body_group)?;
        }

        list_children.InsertAtTop(&group)?;
    }

    // Scrollbar when the list overflows the visible rows.
    let total_h = if count == 0 {
        list_h
    } else {
        count as f32 * stride - px(scale, CARD_GAP)
    };
    let max_scroll = (total_h - list_h).max(0.0);
    let mut scroll_thumb = None;
    if max_scroll > 0.5 {
        let track_w = px(scale, 3.0);
        let track_x = width - px(scale, 6.0);
        add_round_shape(
            &children,
            track_x,
            list_top + px(scale, 4.0),
            track_w,
            list_h - px(scale, 8.0),
            track_w / 2.0,
            if dark {
                menu::rgba(255, 255, 255, 24)
            } else {
                menu::rgba(0, 0, 0, 18)
            },
        )?;
        let thumb_h = (list_h * list_h / total_h).max(px(scale, 24.0)).min(list_h);
        let (thumb, thumb_geom) = add_round_shape(
            &children,
            track_x,
            list_top,
            track_w,
            thumb_h,
            track_w / 2.0,
            if dark {
                menu::rgba(255, 255, 255, 130)
            } else {
                menu::rgba(0, 0, 0, 115)
            },
        )?;
        let _ = thumb_geom;
        scroll_thumb = Some((thumb, thumb_h));
    }

    // Footer: actions and a small count.
    let footer_y = list_top + list_h + px(scale, 10.0);
    menu::add_sprite(
        &children,
        c.CreateColorBrushWithColor(if dark {
            menu::rgba(255, 255, 255, 22)
        } else {
            menu::rgba(0, 0, 0, 16)
        })?
        .cast()?,
        px(scale, PAD),
        footer_y - px(scale, 5.0),
        width - px(scale, PAD) * 2.0,
        scale.max(1.0).floor(),
    )?;
    let btn_h = px(scale, 27.0);
    let btn_y = footer_y + (px(scale, FOOTER_H) - btn_h) / 2.0 - px(scale, 1.0);
    let mark_label = gfx.text_brush_sized("全部已读", scale, 11.5, false, ink)?;
    let mark_w = mark_label.width + px(scale, 24.0);
    add_round_shape(
        &children,
        px(scale, PAD),
        btn_y,
        mark_w,
        btn_h,
        px(scale, 8.0),
        button_fill,
    )?;
    menu::add_sprite(
        &children,
        mark_label.brush.cast()?,
        px(scale, PAD) + (mark_w - mark_label.width) / 2.0,
        btn_y + (btn_h - mark_label.height) / 2.0,
        mark_label.width,
        mark_label.height,
    )?;
    let mark_x = px(scale, PAD);
    fixed_hits.push((
        RECT {
            left: mark_x as i32,
            top: btn_y as i32,
            right: (mark_x + mark_w) as i32,
            bottom: (btn_y + btn_h) as i32,
        },
        Hit::MarkRead,
    ));

    let settings_footer_label = gfx.text_brush_sized("通知设置", scale, 11.5, false, ink)?;
    let settings_footer_w = settings_footer_label.width + px(scale, 24.0);
    let settings_footer_x = width - px(scale, PAD) - settings_footer_w;
    add_round_shape(
        &children,
        settings_footer_x,
        btn_y,
        settings_footer_w,
        btn_h,
        px(scale, 8.0),
        button_fill,
    )?;
    menu::add_sprite(
        &children,
        settings_footer_label.brush.cast()?,
        settings_footer_x + (settings_footer_w - settings_footer_label.width) / 2.0,
        btn_y + (btn_h - settings_footer_label.height) / 2.0,
        settings_footer_label.width,
        settings_footer_label.height,
    )?;
    fixed_hits.push((
        RECT {
            left: settings_footer_x as i32,
            top: btn_y as i32,
            right: (settings_footer_x + settings_footer_w) as i32,
            bottom: (btn_y + btn_h) as i32,
        },
        Hit::Settings,
    ));

    if count > MAX_ROWS {
        let page_text = format!("{count} 条通知 · 滚轮浏览");
        let hint = gfx.text_brush_sized(&page_text, scale, 10.5, false, ink)?;
        let hint_group = c.CreateContainerVisual()?;
        menu::add_sprite(
            &hint_group.Children()?,
            hint.brush.cast()?,
            (width - hint.width) / 2.0,
            btn_y + (btn_h - hint.height) / 2.0,
            hint.width,
            hint.height,
        )?;
        hint_group.SetOpacity(0.45)?;
        children.InsertAtTop(&hint_group)?;
    }

    // Hover geometry shared by cards and buttons; kept above content with a
    // low-alpha fill, like the calendar flyout.
    let hover_geom = c.CreateRoundedRectangleGeometry()?;
    hover_geom.SetSize(Vector2 { X: 1.0, Y: 1.0 })?;
    let hover_shape = c.CreateSpriteShapeWithGeometry(&hover_geom)?;
    hover_shape.SetFillBrush(&c.CreateColorBrushWithColor(if dark {
        menu::rgba(255, 255, 255, 20)
    } else {
        menu::rgba(0, 0, 0, 12)
    })?)?;
    let hover = c.CreateShapeVisual()?;
    hover.Shapes()?.Append(&hover_shape)?;
    hover.SetSize(Vector2 { X: 1.0, Y: 1.0 })?;
    hover.SetIsVisible(false)?;

    Ok(Panel {
        scale,
        width,
        height,
        list_top,
        list_h,
        card_h,
        list,
        hover,
        hover_geom,
        card_tops,
        views,
        fixed_hits,
        scroll: 0.0,
        scroll_target: 0.0,
        max_scroll,
        scroll_thumb,
    })
}

/// Shows Muelle's notification center below `anchor` (the bell or clock on the
/// bar). Runs a modal loop that keeps dispatching other windows' messages.
pub fn show(gfx: &Gfx, owner: HWND, anchor: POINT, look: Look) -> CenterAction {
    match run(gfx, owner, anchor, look) {
        Ok(action) => action,
        Err(error) => {
            muelle_shell::log::line(&format!("centro de notificaciones: {error:#}"));
            CenterAction::None
        }
    }
}

fn run(gfx: &Gfx, owner: HWND, anchor: POINT, look: Look) -> Result<CenterAction> {
    let scale = muelle_shell::system::monitor_at(anchor)
        .map(|monitor| monitor.scale)
        .unwrap_or_else(|| {
            // SAFETY: Read-only query on the owner window.
            unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0
        });
    let width = px(scale, WIDTH);
    let card_h = px(scale, CARD_H);
    let gap = px(scale, CARD_GAP);
    let stride = card_h + gap;
    let list_top = px(scale, HEADER_H);
    let footer_h = px(scale, FOOTER_H);

    // Load the active toasts first so the window height fits the visible rows.
    let views = load_views(scale);
    let preview_count = views.len();
    let rows = preview_count.clamp(1, MAX_ROWS);
    let list_h = if preview_count == 0 {
        px(scale, 138.0)
    } else {
        rows as f32 * card_h + (rows.saturating_sub(1)) as f32 * gap
    };
    let height = list_top + list_h + px(scale, 10.0) + footer_h;
    let w = width as i32;
    let h = height as i32;
    let margin = px(scale, 6.0) as i32;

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
    let top = anchor.y.clamp(
        screen.top + margin,
        (screen.bottom - margin - h).max(screen.top + margin),
    );

    let c = &gfx.compositor;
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

    let mut panel = build_panel(
        gfx,
        scale,
        width,
        height,
        list_top,
        list_h,
        card_h,
        stride,
        &content,
        look,
        views,
    )?;
    layers.InsertAtTop(&panel.hover)?;
    panel.apply_scroll()?;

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
    let mut action = CenterAction::None;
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
            WM_TIMER if own && msg.wParam.0 == SCROLL_TIMER => {
                let diff = panel.scroll_target - panel.scroll;
                if diff.abs() < 0.5 {
                    panel.scroll = panel.scroll_target;
                    // SAFETY: Timer on our own window.
                    unsafe { let _ = KillTimer(Some(hwnd), SCROLL_TIMER); }
                } else {
                    panel.scroll += diff * 0.32;
                }
                panel.apply_scroll()?;
                panel.set_hover(None);
            }
            WM_MOUSEMOVE if own => {
                panel.set_hover(panel.hit_at(x, y));
            }
            WM_MOUSEWHEEL if own => {
                let delta = (((msg.wParam.0 as u32) >> 16) as i16) as f32;
                if panel.max_scroll > 0.5 && delta != 0.0 {
                    let step = stride;
                    let target = (panel.scroll_target - delta / 120.0 * step)
                        .clamp(0.0, panel.max_scroll);
                    panel.scroll_target = target;
                    // SAFETY: Timer on our own window.
                    unsafe { SetTimer(Some(hwnd), SCROLL_TIMER, SCROLL_TICK_MS, None); }
                    panel.set_hover(None);
                }
            }
            WM_LBUTTONDOWN if own => {
                if x < 0.0 || y < 0.0 || x >= width || y >= height {
                    break;
                }
                armed = true;
            }
            WM_LBUTTONUP if own => {
                if armed {
                    let inside = x >= 0.0 && y >= 0.0 && x < width && y < height;
                    if !inside {
                        break;
                    }
                    match panel.hit_at(x, y) {
                        Some(Hit::Card(index)) => {
                            if let Some(view) = panel.views.get(index) {
                                action = CenterAction::Open {
                                    target: view.target.clone(),
                                    fallback: view.fallback.clone(),
                                };
                            }
                            break;
                        }
                        Some(Hit::MarkRead) => {
                            action = CenterAction::MarkRead;
                            break;
                        }
                        Some(Hit::Settings) => {
                            action = CenterAction::OpenSettings;
                            break;
                        }
                        None => {}
                    }
                    panel.set_hover(panel.hit_at(x, y));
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
    // SAFETY: Our own window, captured and owning the timers above.
    unsafe {
        let foreground = GetForegroundWindow();
        let restore = foreground == hwnd || foreground == owner;
        let _ = KillTimer(Some(hwnd), FOCUS_TIMER);
        let _ = KillTimer(Some(hwnd), SCROLL_TIMER);
        let _ = ReleaseCapture();
        let _ = DestroyWindow(hwnd);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), windows::Win32::Foundation::LPARAM(0));
        if restore {
            let _ = SetForegroundWindow(previous);
        }
    }
    Ok(action)
}