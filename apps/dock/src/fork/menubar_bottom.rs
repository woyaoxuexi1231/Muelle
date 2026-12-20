//! Coordinate adapter for the bottom-docked status bar.
//!
//! The menubar rendering and hit-test code is written for a bar sitting at the
//! top of its window with popups hanging below it. When the status bar is
//! docked at the bottom of the screen its window extends upward to make room
//! for popups, so mouse client coordinates are mapped back to that top-bar
//! logical space here. Zero cost when the bar is not in bottom mode.

use std::sync::Mutex;
use windows::Win32::Foundation::HWND;

#[derive(Clone, Copy)]
pub(crate) struct PanelMap {
    /// Client-space top of the popup container.
    pub client_top: i32,
    /// Client-space bottom of the popup container (start of the gap).
    pub client_bottom: i32,
    /// Top-bar logical y of the popup's first pixel.
    pub logical_top: i32,
    /// Top-bar logical bar height.
    pub bar_height: i32,
}

#[derive(Clone, Copy)]
pub(crate) struct Transform {
    /// Client-space y where the bar itself begins (bar is at the bottom).
    pub bar_client_top: i32,
    /// Screen y of the window's client top (bar top screen minus bar_client_top).
    pub screen_top: i32,
    pub panel: Option<PanelMap>,
}

static MAP: Mutex<Vec<(isize, Transform)>> = Mutex::new(Vec::new());

pub(crate) fn set(window: HWND, transform: Option<Transform>) {
    let id = window.0 as isize;
    let mut all = MAP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(w, _)| *w != id);
    if let Some(t) = transform {
        all.push((id, t));
    }
}

pub(crate) fn clear(window: HWND) {
    set(window, None);
}

/// Placement for menus hanging from the status bar: below a top bar, above a
/// bottom bar.
pub(crate) fn menu_placement() -> crate::menu::Placement {
    if crate::fork::stage::MENUBAR_AT_BOTTOM {
        crate::menu::Placement::Above
    } else {
        crate::menu::Placement::Below
    }
}

pub(crate) fn to_logical_y(window: HWND, client_y: i32) -> i32 {
    let id = window.0 as isize;
    let transform = MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(w, _)| *w == id)
        .map(|(_, t)| *t);
    let Some(t) = transform else {
        return client_y;
    };
    if client_y >= t.bar_client_top {
        return client_y - t.bar_client_top;
    }
    let Some(panel) = t.panel else {
        return panel_outside(t.bar_client_top);
    };
    if client_y >= panel.client_top && client_y < panel.client_bottom {
        return panel.logical_top + (client_y - panel.client_top);
    }
    if client_y >= panel.client_bottom && client_y < t.bar_client_top {
        let gap_client = (t.bar_client_top - panel.client_bottom).max(1);
        let gap_logical = (panel.logical_top - panel.bar_height).max(0);
        let d = t.bar_client_top - client_y;
        return panel.bar_height + (d * gap_logical / gap_client);
    }
    // Shadow margin above the popup: clamp to the popup's top edge.
    panel.logical_top
}

fn panel_outside(bar_height: i32) -> i32 {
    bar_height + 10_000
}

/// Screen y -> the top-bar logical y used by the menubar handlers.
pub(crate) fn logical_from_screen(window: HWND, fallback_bar_top: i32, screen_y: i32) -> i32 {
    let id = window.0 as isize;
    let transform = MAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(w, _)| *w == id)
        .map(|(_, t)| *t);
    match transform {
        Some(t) => to_logical_y(window, screen_y - t.screen_top),
        None => screen_y - fallback_bar_top,
    }
}