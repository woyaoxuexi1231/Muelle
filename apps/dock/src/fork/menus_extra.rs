//! Fork-only menu outside the app borrow: the custom tray-overflow popup.

use windows::Win32::Foundation::POINT;

use super::{App, main_window, menu, menu_bar_refresh, with_app, MenuItem};
use crate::{appearance::Look, gfx::Gfx, tray::Icon};

pub(super) fn tray_overflow(gfx: &Gfx, anchor: POINT, look: Look, icons: &[Icon]) {
    if icons.is_empty() {
        return;
    }
    let items: Vec<MenuItem> = icons
        .iter()
        .enumerate()
        .map(|(index, icon)| MenuItem::Action {
            command: index as u32 + 1,
            label: {
                // UIA names can carry multi-line tooltips; keep one tidy line
                // so every overflow row stays single-height.
                let line = icon
                    .name
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("应用");
                let mut text: String = line.chars().take(24).collect();
                if line.chars().count() > 24 {
                    text.push('…');
                }
                text
            },
            checked: false,
            enabled: true,
            icon: Some((*icon.image).clone()),
        })
        .collect();
    with_app("abrir iconos de bandeja", |app| {
        app.menu_open = true;
        app.suspend_companion();
        Ok(())
    });
    let chosen = menu::show(gfx, main_window(), &items, anchor, look, crate::fork::menubar_bottom::menu_placement());
    with_app("cerrar iconos de bandeja", App::after_menu);
    if let Some(icon) = chosen
        .and_then(|command| command.checked_sub(1))
        .and_then(|index| icons.get(index as usize))
    {
        with_app("icono de bandeja", |app| {
            if let Some(bar) = &app.menubar {
                bar.invoke_tray(icon.id, false);
            }
            Ok(())
        });
    }
    menu_bar_refresh();
}