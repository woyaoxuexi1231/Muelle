//! The speaker's and the battery's menus: where the sound goes, and the
//! power mode, as macOS's menu bar offers them. The taskbar's own flyouts
//! for both are hidden with the taskbar.

use windows::Win32::Foundation::POINT;

use super::{Action, HEIGHT, MenuBar};

/// A status icon with a menu of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusMenu {
    /// The output and input devices.
    Sound,
    /// The power mode.
    Power,
    /// Muelle's own list of Wi-Fi networks.
    Network,
    /// Muelle's own control center in place of Windows quick settings.
    ControlCenter,
    /// Muelle's own calendar flyout in place of Windows' notification center.
    Calendar,
    /// Muelle's own notification center, listing active Windows toasts.
    Notifications,
}

impl MenuBar {
    /// The status icon with a menu under `x`, `y` on the bar, and where its
    /// menu hangs: centred under the icon, below the bar.
    pub fn status_menu_at(&self, x: f32, y: f32) -> Option<(StatusMenu, POINT)> {
        if y < 0.0 || y >= HEIGHT * self.look.as_ref().map_or(1.0, |look| look.scale) {
            return None;
        }
        self.zones
            .iter()
            .find(|(left, right, _)| x >= *left && x < *right)
            .and_then(|(left, right, action)| {
                let menu = match action {
                    Action::Sound => StatusMenu::Sound,
                    Action::Power => StatusMenu::Power,
                    Action::Network => StatusMenu::Network,
                    Action::QuickSettings => StatusMenu::ControlCenter,
                    Action::Notifications => StatusMenu::Notifications,
                    Action::Clock if self.clock_target.is_none() => StatusMenu::Calendar,
                    _ => return None,
                };
                Some((
                    menu,
                    POINT {
                        x: self.bounds.left + ((left + right) * 0.5) as i32,
                        y: self.bounds.bottom + (6.0 * self.scale).round() as i32,
                    },
                ))
            })
    }

    /// The tray-overflow chevron under `x`, `y` on the bar, with the icons
    /// that did not fit on the bar and where Muelle's own overflow menu hangs.
    pub fn tray_overflow_at(&self, x: f32, y: f32) -> Option<(POINT, Vec<crate::tray::Icon>)> {
        if y < 0.0 || y >= HEIGHT * self.look.as_ref().map_or(1.0, |look| look.scale) {
            return None;
        }
        self.zones
            .iter()
            .find(|(left, right, action)| {
                x >= *left && x < *right && *action == Action::TrayOverflow
            })
            .map(|(left, right, _)| {
                (
                    POINT {
                        x: self.bounds.left + ((left + right) * 0.5) as i32,
                        y: self.bounds.bottom + (6.0 * self.scale).round() as i32,
                    },
                    self.tray_overflow.clone(),
                )
            })
    }

    /// Snapshot of the notification-area icons (shown in the Dock tray panel).
    pub fn tray_icons(&self) -> Vec<crate::tray::Icon> {
        self.tray
            .as_ref()
            .map(|watch| watch.snapshot().icons().to_vec())
            .unwrap_or_default()
    }

    /// Runs a tray icon from the Dock's tray panel.
    pub fn invoke_tray(&self, id: u64, context: bool) {
        if let Some(tray) = &self.tray {
            tray.invoke(id, context);
        }
    }
}
