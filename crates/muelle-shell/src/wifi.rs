//! Available Wi-Fi networks and actions on them through the native WLAN API:
//! the data behind Muelle's own network panel.

use windows::{
    core::{GUID, PCWSTR},
    Win32::{
        Foundation::HANDLE,
        NetworkManagement::WiFi::{
            DOT11_SSID, WLAN_AVAILABLE_NETWORK, WLAN_AVAILABLE_NETWORK_CONNECTED,
            WLAN_AVAILABLE_NETWORK_HAS_PROFILE, WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_ADHOC_PROFILES,
            WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
            WLAN_AVAILABLE_NETWORK_LIST, WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
            WlanCloseHandle, WlanConnect, WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory,
            WlanGetAvailableNetworkList, WlanOpenHandle, WlanScan, dot11_BSS_type_any,
            wlan_connection_mode_profile,
        },
    },
};

/// One visible Wi-Fi network, merged across bands/BSSIDs of the same name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    /// Signal quality, 0..=100.
    pub signal: u32,
    pub connected: bool,
    /// Windows already has a profile for it (it can be joined without a key).
    pub has_profile: bool,
    pub secure: bool,
}

struct Client {
    handle: HANDLE,
    interface: GUID,
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: closes the handle WlanOpenHandle gave us once.
        unsafe {
            WlanCloseHandle(self.handle, None);
        }
    }
}

fn open() -> Option<Client> {
    // SAFETY: standard WLAN client handle + interface enumeration; every
    // pointer returned by the API is freed with WlanFreeMemory before return.
    unsafe {
        let mut negotiated = 0u32;
        let mut handle = HANDLE::default();
        if WlanOpenHandle(2, None, &mut negotiated, &mut handle) != 0 {
            return None;
        }
        let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(handle, None, &mut list_ptr) != 0 || list_ptr.is_null() {
            let _ = WlanCloseHandle(handle, None);
            return None;
        }
        let list = &*list_ptr;
        let interface = (list.dwNumberOfItems > 0).then(|| list.InterfaceInfo[0].InterfaceGuid);
        WlanFreeMemory(list_ptr.cast());
        match interface {
            Some(interface) => Some(Client { handle, interface }),
            None => {
                let _ = WlanCloseHandle(handle, None);
                None
            }
        }
    }
}

fn ssid_text(network: &WLAN_AVAILABLE_NETWORK) -> String {
    let length = (network.dot11Ssid.uSSIDLength as usize).min(32);
    String::from_utf8_lossy(&network.dot11Ssid.ucSSID[..length]).into_owned()
}

/// Asks the adapter for a fresh scan. Results arrive asynchronously and show
/// up in `networks()` a moment later.
pub fn scan() {
    if let Some(client) = open() {
        // SAFETY: wildcard scan over the opened interface; no pointers kept.
        unsafe {
            let _ = WlanScan(client.handle, &client.interface, None, None, None);
        }
    }
}

/// Visible networks, connected / known / strongest first; empty when there is
/// no wireless interface.
#[must_use]
pub fn networks() -> Vec<Network> {
    let Some(client) = open() else {
        return Vec::new();
    };
    let flags =
        WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_ADHOC_PROFILES | WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES;
    // SAFETY: reads the list returned by the API and frees it before returning.
    unsafe {
        let mut list_ptr: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
        if WlanGetAvailableNetworkList(client.handle, &client.interface, flags, None, &mut list_ptr) != 0
            || list_ptr.is_null()
        {
            return Vec::new();
        }
        let list = &*list_ptr;
        let count = list.dwNumberOfItems as usize;
        let first = list.Network.as_ptr();
        let mut networks: Vec<Network> = Vec::new();
        for index in 0..count {
            let entry: &WLAN_AVAILABLE_NETWORK = &*first.add(index);
            let ssid = ssid_text(entry);
            if ssid.is_empty() {
                continue;
            }
            let connected = entry.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
            let has_profile = entry.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0;
            let signal = entry.wlanSignalQuality;
            if let Some(existing) = networks.iter_mut().find(|network| network.ssid == ssid) {
                existing.connected |= connected;
                existing.has_profile |= has_profile;
                existing.signal = existing.signal.max(signal);
            } else {
                networks.push(Network {
                    ssid,
                    signal,
                    connected,
                    has_profile,
                    secure: entry.bSecurityEnabled.as_bool(),
                });
            }
        }
        WlanFreeMemory(list_ptr.cast());
        networks.sort_by(|a, b| {
            b.connected
                .cmp(&a.connected)
                .then(b.has_profile.cmp(&a.has_profile))
                .then(b.signal.cmp(&a.signal))
                .then_with(|| a.ssid.cmp(&b.ssid))
        });
        networks
    }
}

/// Joins `ssid` using its existing Windows profile.
pub fn connect(ssid: &str) -> bool {
    let Some(client) = open() else {
        return false;
    };
    let profile: Vec<u16> = ssid.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = ssid.as_bytes();
    let length = bytes.len().min(32);
    let mut dot11 = DOT11_SSID {
        uSSIDLength: length as u32,
        ..Default::default()
    };
    dot11.ucSSID[..length].copy_from_slice(&bytes[..length]);
    let parameters = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(profile.as_ptr()),
        pDot11Ssid: &raw mut dot11,
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_any,
        dwFlags: 0,
    };
    // SAFETY: all pointers in `parameters` live until the call returns.
    unsafe { WlanConnect(client.handle, &client.interface, &parameters, None) == 0 }
}

/// Drops the current wireless connection.
pub fn disconnect() -> bool {
    open().is_some_and(|client| {
        // SAFETY: disconnects only the interface the handle enumerated.
        unsafe { WlanDisconnect(client.handle, &client.interface, None) == 0 }
    })
}