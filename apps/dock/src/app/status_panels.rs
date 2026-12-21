//! Custom status panels: Muelle's own Wi-Fi list, control center and
//! calendar flyout. Called from the thin upstream dispatcher in
//! `app/status_menus.rs`.

use muelle_shell::power_mode;
use windows::Win32::Foundation::POINT;

use super::{App, lifecycle::main_window, with_app};
use crate::{
    appearance::Look,
    wifi,
    gfx::Gfx,
    menu::{self, MenuItem},
    menubar::StatusMenu,
    shell_work::{self, Action as ShellAction},
};

const SETTINGS: u32 = 1;
const NETWORK: u32 = 400;
const DISCONNECT: u32 = 2;
const CC_WIFI: u32 = 500;
const CC_BLUETOOTH: u32 = 510;
const CC_POWER: u32 = 520;
const MAX_NETWORKS: usize = 24;

/// Handles the custom panels; returns false for the upstream sound/power
/// menus so the original implementation runs unchanged.
pub(super) fn show(gfx: &Gfx, anchor: POINT, look: Look, kind: StatusMenu) -> bool {
    if !matches!(
        kind,
        StatusMenu::Network
            | StatusMenu::ControlCenter
            | StatusMenu::Calendar
            | StatusMenu::Notifications
    ) {
        return false;
    }
    if kind == StatusMenu::Notifications {
        open_notification_center(gfx, anchor, look);
        return true;
    }
    if kind == StatusMenu::Calendar {
        with_app("abrir menú de estado", |app| {
            app.menu_open = true;
            app.suspend_companion();
            Ok(())
        });
        let notifications = crate::menubar::calendar::show(gfx, main_window(), anchor, look);
        with_app("cerrar menú de estado", App::after_menu);
        if notifications {
            open_notification_center(gfx, anchor, look);
        }
        return true;
    }
    let mut networks = Vec::new();
    let items = match kind {
        StatusMenu::Network => {
            // Windows' cached scan results; a fresh scan clears the list while
            // it runs, so none is requested just before reading it.
            networks = wifi::networks();
            network_items(&networks)
        }
        StatusMenu::ControlCenter => control_center_items(),
        _ => unreachable!(),
    };
    with_app("abrir menú de estado", |app| {
        app.menu_open = true;
        app.suspend_companion();
        Ok(())
    });
    let chosen = menu::show(gfx, main_window(), &items, anchor, look, crate::menubar::bottom::menu_placement());
    with_app("cerrar menú de estado", App::after_menu);
    let Some(command) = chosen else {
        return true;
    };
    if kind == StatusMenu::Network {
        choose_network(command, &networks);
    } else {
        choose_control_center(gfx, anchor, look, command);
    }
    true
}
/// Opens Muelle's own notification center, clears the bell's unread dot, and
/// performs the chosen action after the panel closes.
fn open_notification_center(gfx: &Gfx, anchor: POINT, look: Look) {
    with_app("abrir centro de notificaciones", |app| {
        app.menu_open = true;
        app.suspend_companion();
        let gfx = app.gfx.clone();
        if let Some(bar) = &mut app.menubar {
            bar.mark_notifications_seen(&gfx)?;
        }
        Ok(())
    });
    let action = crate::menubar::notification_center::show(gfx, main_window(), anchor, look);
    with_app("cerrar centro de notificaciones", App::after_menu);
    use crate::menubar::notification_center::CenterAction;
    let origin = muelle_shell::launcher::Origin {
        hwnd: main_window().0 as isize,
        x: anchor.x,
        y: anchor.y,
    };
    match action {
        CenterAction::Open { target, fallback } => {
            if muelle_shell::launcher::open_from(&target, origin).is_err() {
                let _ = muelle_shell::launcher::open_from(&fallback, origin);
            }
        }
        CenterAction::OpenSettings => {
            let _ = muelle_shell::launcher::open_from("ms-settings:notifications", origin);
        }
        CenterAction::MarkRead | CenterAction::None => {}
    }
}

/// Windows' own page for what the menu offers.
fn open(kind: StatusMenu) {
    let page = match kind {
        StatusMenu::Network => "ms-settings:network-wifi",
        StatusMenu::ControlCenter | StatusMenu::Calendar | StatusMenu::Notifications => {
            "ms-settings:"
        }
        _ => return,
    };
    if let Err(error) = shell_work::dispatch(ShellAction::Open { id: page.into() }) {
        eprintln!("muelle: operación no iniciada: {error:#}");
    }
}
/// Muelle's own Wi-Fi panel rows: the connected network checked, then the
/// known and nearby ones by strength, a disconnect command, and Windows'
/// Wi-Fi settings page for everything the panel cannot do (passwords).
fn network_items(networks: &[wifi::Network]) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::Header("WLAN".to_owned())];
    if networks.is_empty() {
        items.push(MenuItem::Action {
            command: 0,
            label: "未发现 Wi-Fi 网络".to_owned(),
            checked: false,
            enabled: false,
            icon: None,
        });
    }
    for (index, network) in networks.iter().take(MAX_NETWORKS).enumerate() {
        let bars = match network.signal {
            0..=25 => "▂",
            26..=50 => "▂▄",
            51..=75 => "▂▄▆",
            _ => "▂▄▆█",
        };
        let mut label = format!("{}   {bars}", network.ssid);
        if network.secure {
            label.push_str("  🔒");
        }
        items.push(MenuItem::Action {
            command: NETWORK + index as u32,
            label,
            checked: network.connected,
            enabled: true,
            icon: None,
        });
    }
    if networks.iter().any(|network| network.connected) {
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(DISCONNECT, "断开连接"));
    }
    items.push(MenuItem::Separator);
    items.push(MenuItem::action(SETTINGS, "更多 Wi-Fi 设置"));
    items
}

/// Applies the Wi-Fi row chosen in the panel.
fn choose_network(command: u32, networks: &[wifi::Network]) {
    if command == SETTINGS {
        open(StatusMenu::Network);
        return;
    }
    if command == DISCONNECT {
        if !wifi::disconnect() {
            open(StatusMenu::Network);
        }
        return;
    }
    let Some(index) = command.checked_sub(NETWORK).map(|index| index as usize) else {
        return;
    };
    let Some(network) = networks.get(index) else {
        return;
    };
    if network.connected {
        let _ = wifi::disconnect();
    } else if !network.has_profile || !wifi::connect(&network.ssid) {
        // A network Windows has no profile for needs its password prompt.
        open(StatusMenu::Network);
    }
}

/// Muelle's own control center rows: Wi-Fi, Bluetooth, power mode, settings.
fn control_center_items() -> Vec<MenuItem> {
    use windows::Devices::Radios::RadioKind;
    let connected = wifi::networks()
        .into_iter()
        .find(|network| network.connected);
    let wifi_on = crate::bluetooth_extra::kind_enabled(RadioKind::WiFi)
        .unwrap_or_else(|| connected.is_some());
    let wifi_label = if let Some(network) = &connected {
        format!("WLAN   {}", network.ssid)
    } else if wifi_on {
        "WLAN   未连接".to_owned()
    } else {
        "WLAN   已关闭".to_owned()
    };
    let bluetooth = crate::bluetooth_extra::kind_enabled(RadioKind::Bluetooth);
    let (bluetooth_label, bluetooth_checked, bluetooth_enabled) = match bluetooth {
        Some(true) => ("蓝牙   已开启".to_owned(), true, true),
        Some(false) => ("蓝牙   已关闭".to_owned(), false, true),
        None => ("蓝牙   不可用".to_owned(), false, false),
    };
    vec![
        MenuItem::Header("控制中心".to_owned()),
        MenuItem::Action {
            command: CC_WIFI,
            label: wifi_label,
            checked: connected.is_some(),
            enabled: true,
            icon: None,
        },
        MenuItem::Action {
            command: CC_BLUETOOTH,
            label: bluetooth_label,
            checked: bluetooth_checked,
            enabled: bluetooth_enabled,
            icon: None,
        },
        MenuItem::Separator,
        MenuItem::action(CC_POWER, "电源模式"),
        MenuItem::Separator,
        MenuItem::action(SETTINGS, "Windows 设置"),
    ]
}

/// Applies the control center row chosen; submenus reopen under the same icon.
fn choose_control_center(
    gfx: &Gfx,
    anchor: POINT,
    look: crate::appearance::Look,
    command: u32,
) {
    use windows::Devices::Radios::RadioKind;
    match command {
        CC_WIFI => {
            show(gfx, anchor, look, StatusMenu::Network);
        }
        CC_BLUETOOTH => {
            let on = crate::bluetooth_extra::kind_enabled(RadioKind::Bluetooth).unwrap_or(false);
            if !crate::bluetooth_extra::set_kind(RadioKind::Bluetooth, !on) {
                open(StatusMenu::ControlCenter);
            }
        }
        CC_POWER => {
            if power_mode::current().is_some() {
                super::status_menus::show(gfx, anchor, look, StatusMenu::Power);
            } else {
                open(StatusMenu::Power);
            }
        }
        SETTINGS => open(StatusMenu::ControlCenter),
        _ => {}
    }
}

