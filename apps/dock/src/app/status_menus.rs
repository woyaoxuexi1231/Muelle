//! The menu bar's speaker and battery menus: choosing where the sound goes
//! and from which microphone, and the power mode, as macOS's menu bar does.
//! Everything is read when the menu opens; nothing runs in between.

use muelle_shell::{
    audio_devices::{self, Device, Flow},
    power_mode::{self, PowerMode},
    wifi,
};
use windows::Win32::Foundation::POINT;

use super::{App, lifecycle::main_window, with_app};
use crate::{
    gfx::Gfx,
    menu::{self, MenuItem},
    menubar::StatusMenu,
    shell_work::{self, Action as ShellAction},
    strings,
};

/// The menus' commands: Windows' settings page, then one per choice.
const SETTINGS: u32 = 1;
const OUTPUT: u32 = 100;
const INPUT: u32 = 200;
const MODE: u32 = 300;
const SAVER: u32 = MODE + PowerMode::ALL.len() as u32;
/// Devices listed per flow; more go through Windows' sound settings.
const MAX_DEVICES: usize = 50;
/// Wi-Fi rows start after the fixed commands of the sound/power menus.
const NETWORK: u32 = 400;
const DISCONNECT: u32 = 2;
/// Control center rows.
const CC_WIFI: u32 = 500;
const CC_BLUETOOTH: u32 = 510;
const CC_POWER: u32 = 520;
/// Networks shown; more go through Windows' Wi-Fi settings.
const MAX_NETWORKS: usize = 24;

/// Whether the battery's click opens its menu: only while Windows offers
/// power modes (the Balanced plan). Otherwise it opens Windows' settings.
pub(super) fn battery_has_menu() -> bool {
    power_mode::current().is_some()
}

pub(super) fn show(gfx: &Gfx, anchor: POINT, look: crate::appearance::Look, kind: StatusMenu) {
    if kind == StatusMenu::Calendar {
        with_app("abrir menú de estado", |app| {
            app.menu_open = true;
            app.suspend_companion();
            Ok(())
        });
        let notifications = crate::calendar::show(gfx, main_window(), anchor, look);
        with_app("cerrar menú de estado", App::after_menu);
        if notifications {
            muelle_shell::launcher::open_notifications();
        }
        return;
    }
    let mut networks: Vec<wifi::Network> = Vec::new();
    let (items, outputs, inputs) = match kind {
        StatusMenu::Sound => {
            let outputs = audio_devices::devices(Flow::Output);
            let inputs = audio_devices::devices(Flow::Input);
            (sound_items(&outputs, &inputs), outputs, inputs)
        }
        StatusMenu::Power => {
            let Some(current) = power_mode::current() else {
                // Windows took the modes away since the click (another plan).
                open(kind);
                return;
            };
            (
                power_items(current, power_mode::saver()),
                Vec::new(),
                Vec::new(),
            )
        }
        StatusMenu::Network => {
            // Windows' cached scan results; a fresh scan clears the list while
            // it runs, so none is requested just before reading it.
            networks = wifi::networks();
            (network_items(&networks), Vec::new(), Vec::new())
        }
        StatusMenu::ControlCenter => (control_center_items(), Vec::new(), Vec::new()),
        StatusMenu::Calendar => unreachable!(),
    };
    with_app("abrir menú de estado", |app| {
        app.menu_open = true;
        app.suspend_companion();
        Ok(())
    });
    let chosen = menu::show_below(gfx, main_window(), &items, anchor, look);
    with_app("cerrar menú de estado", App::after_menu);
    let Some(command) = chosen else {
        return;
    };
    if kind == StatusMenu::Network {
        choose_network(command, &networks);
        return;
    }
    if kind == StatusMenu::ControlCenter {
        choose_control_center(gfx, anchor, look, command);
        return;
    }
    let device = |list: &[Device], first: u32| {
        command
            .checked_sub(first)
            .and_then(|index| list.get(index as usize))
            .map(|device| device.id.clone())
    };
    match command {
        SETTINGS => open(kind),
        SAVER => {
            let Some(saver) = power_mode::saver() else {
                return;
            };
            if !power_mode::set_saver(!saver.enabled) {
                muelle_shell::log::line("cambiar el ahorro de batería: Windows no lo aceptó");
                shell_work::notify_not_started();
            }
        }
        command if command >= MODE => {
            let mode = PowerMode::ALL.get((command - MODE) as usize);
            if !mode.is_some_and(|&mode| power_mode::set(mode)) {
                muelle_shell::log::line("cambiar el modo de energía: Windows no lo aceptó");
                shell_work::notify_not_started();
            }
        }
        _ => {
            let id = if command >= INPUT {
                device(&inputs, INPUT)
            } else {
                device(&outputs, OUTPUT)
            };
            if let Some(id) = id
                && let Err(error) = audio_devices::set_default(&id)
            {
                muelle_shell::log::line(&format!("cambiar el dispositivo de sonido: {error}"));
                shell_work::notify_not_started();
            }
        }
    }
}

/// Windows' own page for what the menu offers.
fn open(kind: StatusMenu) {
    let page = match kind {
        StatusMenu::Sound => "ms-settings:sound",
        StatusMenu::Power => "ms-settings:powersleep",
        StatusMenu::Network => "ms-settings:network-wifi",
        StatusMenu::ControlCenter | StatusMenu::Calendar => "ms-settings:",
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
    let wifi_on = crate::bluetooth::kind_enabled(RadioKind::WiFi)
        .unwrap_or_else(|| connected.is_some());
    let wifi_label = if let Some(network) = &connected {
        format!("WLAN   {}", network.ssid)
    } else if wifi_on {
        "WLAN   未连接".to_owned()
    } else {
        "WLAN   已关闭".to_owned()
    };
    let bluetooth = crate::bluetooth::kind_enabled(RadioKind::Bluetooth);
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
        CC_WIFI => show(gfx, anchor, look, StatusMenu::Network),
        CC_BLUETOOTH => {
            let on = crate::bluetooth::kind_enabled(RadioKind::Bluetooth).unwrap_or(false);
            if !crate::bluetooth::set_kind(RadioKind::Bluetooth, !on) {
                open(StatusMenu::ControlCenter);
            }
        }
        CC_POWER => {
            if power_mode::current().is_some() {
                show(gfx, anchor, look, StatusMenu::Power);
            } else {
                open(StatusMenu::Power);
            }
        }
        SETTINGS => open(StatusMenu::ControlCenter),
        _ => {}
    }
}

/// "Output" with the speakers and headphones, "Input" with the microphones,
/// the one in use checked; a list Windows has no device for is left out.
fn sound_items(outputs: &[Device], inputs: &[Device]) -> Vec<MenuItem> {
    let text = strings::text();
    let mut items = Vec::new();
    for (header, devices, first) in [
        (text.sound_output, outputs, OUTPUT),
        (text.sound_input, inputs, INPUT),
    ] {
        if devices.is_empty() {
            continue;
        }
        items.push(MenuItem::Header(header.to_owned()));
        for (index, device) in devices.iter().take(MAX_DEVICES).enumerate() {
            items.push(MenuItem::Action {
                command: first + index as u32,
                // A `&` in a name would underline the next letter.
                label: device.name.replace('&', "&&"),
                checked: device.default,
                enabled: true,
                icon: None,
            });
        }
        items.push(MenuItem::Separator);
    }
    items.push(MenuItem::action(SETTINGS, text.sound_settings));
    items
}

/// The power modes, the one in effect checked (none while battery saver
/// overrides them), the battery saver toggle, then Windows' battery settings.
fn power_items(current: Option<PowerMode>, saver: Option<power_mode::SaverState>) -> Vec<MenuItem> {
    let text = strings::text();
    let mut items = vec![MenuItem::Header(text.power_mode.to_owned())];
    for (index, (mode, label)) in PowerMode::ALL.iter().zip(text.power_modes).enumerate() {
        items.push(MenuItem::Action {
            command: MODE + index as u32,
            label: label.to_owned(),
            checked: current == Some(*mode),
            enabled: true,
            icon: None,
        });
    }
    items.push(MenuItem::Separator);
    if let Some(saver) = saver {
        items.push(MenuItem::Action {
            command: SAVER,
            label: text.battery_saver.to_owned(),
            checked: saver.enabled,
            enabled: saver.can_toggle,
            icon: None,
        });
        items.push(MenuItem::Separator);
    }
    items.push(MenuItem::action(SETTINGS, text.battery_settings));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, default: bool) -> Device {
        Device {
            id: name.to_owned(),
            name: name.to_owned(),
            default,
        }
    }

    fn commands(items: &[MenuItem]) -> Vec<(Option<u32>, bool)> {
        items
            .iter()
            .map(|item| match item {
                MenuItem::Action {
                    command, checked, ..
                } => (Some(*command), *checked),
                _ => (None, false),
            })
            .collect()
    }

    #[test]
    fn each_device_is_one_choice_and_the_one_in_use_is_checked() {
        let outputs = [device("Speakers", false), device("R&B Headphones", true)];
        let inputs = [device("Microphone", true)];
        let items = sound_items(&outputs, &inputs);
        assert_eq!(
            commands(&items),
            [
                (None, false),
                (Some(OUTPUT), false),
                (Some(OUTPUT + 1), true),
                (None, false),
                (None, false),
                (Some(INPUT), true),
                (None, false),
                (Some(SETTINGS), false),
            ]
        );
        assert!(matches!(&items[2], MenuItem::Action { label, .. } if label == "R&&B Headphones"));
        // Without microphones, no "Input" list.
        assert_eq!(sound_items(&outputs, &[]).len(), 5);
    }

    #[test]
    fn the_power_mode_in_effect_is_checked_and_none_under_battery_saver() {
        let checked = |current| {
            commands(&power_items(current, None))
                .into_iter()
                .filter(|(_, checked)| *checked)
                .filter_map(|(command, _)| command)
                .collect::<Vec<_>>()
        };
        assert_eq!(checked(Some(PowerMode::Performance)), [MODE + 2]);
        assert_eq!(checked(None), Vec::<u32>::new());
        assert_eq!(
            commands(&power_items(None, None)).last(),
            Some(&(Some(SETTINGS), false))
        );

        let saver = power_mode::SaverState {
            enabled: true,
            can_toggle: true,
        };
        let items = power_items(None, Some(saver));
        assert!(matches!(
            items
                .iter()
                .find(|item| matches!(item, MenuItem::Action { command: SAVER, .. })),
            Some(MenuItem::Action {
                checked: true,
                enabled: true,
                ..
            })
        ));
        let disabled = power_mode::SaverState {
            enabled: false,
            can_toggle: false,
        };
        assert!(matches!(
            power_items(None, Some(disabled))
                .iter()
                .find(|item| matches!(item, MenuItem::Action { command: SAVER, .. })),
            Some(MenuItem::Action {
                checked: false,
                enabled: false,
                ..
            })
        ));
    }
}
