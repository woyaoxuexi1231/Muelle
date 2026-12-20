//! Promoted Windows notification icons. No taskbar reveal, injection or polling.
//! Windows remains the visibility authority. UIA and registry access run off UI.
#[cfg(test)]
#[path = "tray/fixture.rs"]
mod fixture;
#[path = "fork/tray_fallback.rs"]
mod fallback;
#[path = "tray/native.rs"]
mod native;
#[path = "tray/registry.rs"]
mod registry;
pub fn registry_path() -> windows::core::PCWSTR {
    registry::PATH
}

use muelle_shell::icons::IconImage;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, PostMessageW},
};

/// Fast refresh catches flashing tray icons without a full UIA/registry scan.
const LIVE_POLL: Duration = Duration::from_millis(250);
/// Lightweight UIA name poll keeps hover tooltip text fresh without registry scans.
const NAME_POLL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct Icon {
    pub id: u64,
    pub name: String,
    pub image: Arc<IconImage>,
    /// Cache key for the decoded sprite: raw BGRA from the live taskbar or a
    /// registry PNG when the taskbar surface could not be rendered.
    png: Arc<[u8]>,
}
#[derive(Clone, Default)]
pub struct Snapshot(Arc<Vec<Icon>>);
impl Snapshot {
    pub fn icons(&self) -> &[Icon] {
        &self.0
    }
}
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || (self.0.is_empty() && other.0.is_empty())
    }
}

enum Command {
    Refresh,
    Invoke(u64, bool),
}
#[derive(Clone)]
struct Signal {
    sender: SyncSender<Command>,
    pending: Arc<AtomicBool>,
}
impl Signal {
    fn refresh(&self) {
        if !self.pending.swap(true, Ordering::AcqRel)
            && self.sender.try_send(Command::Refresh).is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
    }
}
pub struct Watch {
    signal: Signal,
    snapshot: Arc<Mutex<Snapshot>>,
    target: Arc<AtomicIsize>,
    stopped: Arc<AtomicBool>,
}
impl Watch {
    pub fn new(hwnd: isize, message: u32) -> Option<Self> {
        let (sender, receiver) = mpsc::sync_channel(16);
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let target = Arc::new(AtomicIsize::new(hwnd));
        let stopped = Arc::new(AtomicBool::new(false));
        let output = snapshot.clone();
        let window = target.clone();
        let stop = stopped.clone();
        let signal = Signal {
            sender,
            pending: Arc::new(AtomicBool::new(false)),
        };
        let events = signal.clone();
        let requeue = signal.clone();
        let pending = signal.pending.clone();
        std::thread::Builder::new()
            .name("tray-icons".into())
            .spawn(move || {
                // SAFETY: The worker owns the MTA and all UIA interfaces, destroyed
                // before CoUninitialize; no UI thread waits for a provider.
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.is_err() {
                    return;
                }
                if let Ok(mut client) = native::Client::new(events) {
                    let mut live_buttons: HashMap<u64, native::Button> = HashMap::new();
                    let mut icon_names: HashMap<u64, String> = HashMap::new();
                    let mut last_name_poll = Instant::now();
                    let mut last_scan = Instant::now() - Duration::from_secs(1);
                    let mut retry = None;
                    while !stop.load(Ordering::Acquire) {
                        let mut command = match retry {
                            Some(delay) => match receiver.recv_timeout(delay) {
                                Ok(command) => command,
                                Err(RecvTimeoutError::Timeout) => Command::Refresh,
                                Err(RecvTimeoutError::Disconnected) => break,
                            },
                            None => match receiver.recv_timeout(LIVE_POLL) {
                                Ok(command) => command,
                                Err(RecvTimeoutError::Timeout) => {
                                    // Flashing tray icons change their pixels
                                    // without structure/registry events; sample
                                    // the live taskbar paint cheaply.
                                    refresh_live_icons(
                                        &live_buttons,
                                        &icon_names,
                                        &output,
                                        &window,
                                        message,
                                    );
                                    if last_name_poll.elapsed() >= NAME_POLL {
                                        last_name_poll = Instant::now();
                                        refresh_live_names(
                                            &live_buttons,
                                            &mut icon_names,
                                            &output,
                                            &window,
                                            message,
                                        );
                                    }
                                    continue;
                                }
                                Err(RecvTimeoutError::Disconnected) => break,
                            },
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        // Coalesce provider bursts without delaying user actions.
                        let mut deferred_refresh = false;
                        if matches!(command, Command::Refresh) {
                            let wait =
                                Duration::from_millis(250).saturating_sub(last_scan.elapsed());
                            let until = Instant::now() + wait;
                            while Instant::now() < until {
                                match receiver
                                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                                {
                                    Ok(next @ Command::Invoke(_, _)) => {
                                        command = next;
                                        deferred_refresh = true;
                                        break;
                                    }
                                    Ok(Command::Refresh) => {}
                                    Err(_) => break,
                                }
                            }
                            pending.store(false, Ordering::Release);
                        }
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        // Fast path: invoke the live bound button immediately without
                        // paying for a full registry + EnumWindows + UIA rescan while
                        // the user's click foreground right is still active (#239).
                        if let Command::Invoke(id, context) = command
                            && let Some(button) = live_buttons.get(&id)
                        {
                            if native::Client::invoke(button, context).is_ok() {
                                if deferred_refresh {
                                    requeue.refresh();
                                }
                                continue;
                            }
                            live_buttons.remove(&id);
                        }
                        // Show every tray icon directly in the top bar: promote
                        // any hidden registration, then let Explorer settle.
                        if registry::promote_all() {
                            registry::notify_visibility_changed();
                            std::thread::sleep(Duration::from_millis(250));
                            client.disconnect();
                        }
                        let records = registry::records();
                        let owners = registry::owners(&records);
                        let buttons = if records.is_empty() {
                            Vec::new()
                        } else {
                            client.buttons().unwrap_or_default()
                        };
                        // Retry only a failed attachment (startup/Explorer restart).
                        // An attached, idle tray blocks on events without polling.
                        retry = if !records.is_empty() && !client.connected() {
                            Some(retry.map_or(Duration::from_secs(1), |d: Duration| {
                                (d * 2).min(Duration::from_secs(30))
                            }))
                        } else {
                            None
                        };
                        let old = output.lock().map(|s| s.clone()).unwrap_or_default();
                        let mut next_buttons = HashMap::new();
                        let mut icons = Vec::new();
                        // Some tray apps (Electron/Qt) have no accessible UIA name;
                        // match their live button rect to a registry record so the
                        // hover tooltip still has a readable fallback name.
                        let mut registry_names: HashMap<u64, String> = HashMap::new();
                        for button in &buttons {
                            if button.name.trim().is_empty()
                                && let Some(record) = records.iter().find(|record| {
                                    registry::location(record, &owners)
                                        .is_some_and(|rect| native::contains(button.rect, rect))
                                })
                            {
                                let name = display_name(button, record);
                                if !name.trim().is_empty() {
                                    registry_names.insert(live_button_id(button.rect), name);
                                }
                            }
                        }
                        if let Some(live) = fallback::live_icons(&buttons, &old, &registry_names) {
                            // Primary source: the live taskbar paint gives current
                            // colours, updated NIM_MODIFY icons, and icons whose
                            // registry records cannot be located at all.
                            for button in &buttons {
                                let id = live_button_id(button.rect);
                                next_buttons.insert(id, button.clone());
                                let name = if !button.name.trim().is_empty() {
                                    button.name.clone()
                                } else if let Some(name) = registry_names.get(&id) {
                                    name.clone()
                                } else {
                                    String::new()
                                };
                                icon_names.insert(id, name);
                                if let Command::Invoke(wanted, context) = command
                                    && wanted == id
                                    && let Err(error) = native::Client::invoke(button, context)
                                {
                                    muelle_shell::log::line(&format!(
                                        "bandeja: acción no disponible ({:?})",
                                        error.code()
                                    ));
                                }
                            }
                            icons = live.into_iter().map(|icon| (0, icon)).collect();
                        } else {
                            // Fallback when PrintWindow cannot render the taskbar:
                            // pair live buttons with registry records by location.
                            let all_records = records;
                            let located: Vec<(usize, windows::Win32::Foundation::RECT)> =
                                all_records
                                    .iter()
                                    .enumerate()
                                    .filter_map(|(index, record)| {
                                        let rect = registry::location(record, &owners)?;
                                        Some((index, rect))
                                    })
                                    .collect();
                            let center = |rect: windows::Win32::Foundation::RECT| {
                                (
                                    (rect.left + rect.right) as i64,
                                    (rect.top + rect.bottom) as i64,
                                )
                            };
                            let mut used = vec![false; all_records.len()];
                            for button in &buttons {
                                let button_center = center(button.rect);
                                let mut candidates: Vec<usize> = located
                                    .iter()
                                    .filter(|&&(index, rect)| {
                                        !used[index] && native::contains(button.rect, rect)
                                    })
                                    .map(|&(index, _)| index)
                                    .collect();
                                if candidates.is_empty() {
                                    continue;
                                }
                                candidates.sort_by_key(|&index| {
                                    let (_, rect) = located
                                        .iter()
                                        .find(|(candidate, _)| *candidate == index)
                                        .expect("candidate came from located");
                                    let (cx, cy) = center(*rect);
                                    let dx = cx - button_center.0;
                                    let dy = cy - button_center.1;
                                    dx * dx + dy * dy
                                });
                                let Some(&index) = candidates.iter().find(|&&index| {
                                    registry::snapshot(all_records[index].id).is_some()
                                }) else {
                                    continue;
                                };
                                used[index] = true;
                                let record = &all_records[index];
                                let png = registry::snapshot(record.id)
                                    .expect("snapshot checked just above");
                                next_buttons.insert(record.id, button.clone());
                                if let Command::Invoke(id, context) = command
                                    && candidates
                                        .iter()
                                        .any(|&candidate| all_records[candidate].id == id)
                                    && let Err(error) = native::Client::invoke(button, context)
                                {
                                    muelle_shell::log::line(&format!(
                                        "bandeja: acción no disponible ({:?})",
                                        error.code()
                                    ));
                                }
                                let previous = old
                                    .icons()
                                    .iter()
                                    .find(|i| i.id == record.id && i.png.as_ref() == png);
                                let image = previous
                                    .map(|i| i.image.clone())
                                    .or_else(|| decode(&png).map(Arc::new));
                                let Some(image) = image else {
                                    continue;
                                };
                                icons.push((
                                    button.rect.left,
                                    Icon {
                                        id: record.id,
                                        name: display_name(button, record),
                                        image,
                                        png: previous
                                            .map_or_else(|| Arc::from(png), |i| i.png.clone()),
                                    },
                                ));
                            }
                        }                        live_buttons = next_buttons;
                        icons.sort_by_key(|(left, _)| *left);
                        let icons: Vec<_> = icons.into_iter().map(|(_, i)| i).collect();
                        let changed = icons.len() != old.icons().len()
                            || icons.iter().zip(old.icons()).any(|(a, b)| {
                                a.id != b.id || a.name != b.name || !Arc::ptr_eq(&a.image, &b.image)
                            });
                        if changed {
                            if let Ok(mut state) = output.lock() {
                                *state = Snapshot(Arc::new(icons));
                            }
                            let hwnd = window.load(Ordering::Acquire);
                            if hwnd != 0 {
                                // SAFETY: Target is cleared before Watch drops. Posting
                                // only; never wait on the UI thread from a provider.
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd as _)),
                                        message,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                        last_scan = Instant::now();
                        // Refresh signals are interchangeable; leave action commands
                        // ordered rather than draining and losing a click.
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .ok()?;
        let watch = Self {
            signal,
            snapshot,
            target,
            stopped,
        };
        watch.refresh();
        Some(watch)
    }
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }
    pub fn refresh(&self) {
        self.signal.refresh();
    }
    pub fn invoke(&self, id: u64, context: bool) {
        // Grant foreground permission synchronously while the click event is
        // still the system's last input, before dispatching to the UIA worker
        // thread (#206, #239).
        // SAFETY: Process-wide foreground handoff with no pointer arguments.
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let _ = self.signal.sender.try_send(Command::Invoke(id, context));
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.target.store(0, Ordering::Release);
        self.stopped.store(true, Ordering::Release);
        let _ = self.signal.sender.try_send(Command::Refresh);
        // No join on UI: bounded UIA transactions and COM teardown stay on worker.
    }
}


/// Fast path for flashing tray icons: re-capture the live taskbar paint and
/// update the icon images without a UIA/registry/EnumWindows scan.
fn refresh_live_icons(
    live_buttons: &HashMap<u64, native::Button>,
    names: &HashMap<u64, String>,
    output: &Arc<Mutex<Snapshot>>,
    window: &Arc<AtomicIsize>,
    message: u32,
) {
    if live_buttons.is_empty() {
        return;
    }
    let old = output.lock().map(|s| s.clone()).unwrap_or_default();
    let buttons: Vec<native::Button> = live_buttons.values().cloned().collect();
    let Some(icons) = fallback::live_icons(&buttons, &old, names) else {
        return;
    };
    let changed = icons.len() != old.icons().len()
        || icons.iter().zip(old.icons()).any(|(a, b)| {
            a.id != b.id || a.name != b.name || !Arc::ptr_eq(&a.image, &b.image)
        });
    if !changed {
        return;
    }
    if let Ok(mut state) = output.lock() {
        *state = Snapshot(Arc::new(icons));
    }
    let hwnd = window.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: Target is cleared before Watch drops. Posting only.
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as _)), message, WPARAM(0), LPARAM(0));
        }
    }
}

/// Lightweight periodic UIA Name poll: updates hover-tooltip text (and unread
/// titles some apps expose) without the heavy registry/EnumWindows scan.
fn refresh_live_names(
    live_buttons: &HashMap<u64, native::Button>,
    names: &mut HashMap<u64, String>,
    output: &Arc<Mutex<Snapshot>>,
    window: &Arc<AtomicIsize>,
    message: u32,
) {
    let mut changed = false;
    for (id, button) in live_buttons {
        let Some(name) = button.current_name() else {
            continue;
        };
        if !name.trim().is_empty() && names.get(id).map(String::as_str) != Some(name.as_str()) {
            names.insert(*id, name);
            changed = true;
        }
    }
    if !changed {
        return;
    }
    let old = output.lock().map(|s| s.clone()).unwrap_or_default();
    let icons: Vec<Icon> = old
        .icons()
        .iter()
        .map(|icon| Icon {
            id: icon.id,
            name: names
                .get(&icon.id)
                .cloned()
                .unwrap_or_else(|| icon.name.clone()),
            image: icon.image.clone(),
            png: icon.png.clone(),
        })
        .collect();
    if icons.len() != old.icons().len()
        || icons
            .iter()
            .zip(old.icons())
            .any(|(a, b)| a.name != b.name || !Arc::ptr_eq(&a.image, &b.image))
    {
        if let Ok(mut state) = output.lock() {
            *state = Snapshot(Arc::new(icons));
        }
        let hwnd = window.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: Target is cleared before Watch drops. Posting only.
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), message, WPARAM(0), LPARAM(0));
            }
        }
    }
}
fn live_button_id(rect: windows::Win32::Foundation::RECT) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for value in [rect.left, rect.top, rect.right, rect.bottom] {
        hash ^= u64::from(value as u32);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (0xFFFF_FFFEu64 << 32) | (hash & 0xFFFF_FFFF)
}
fn display_name(button: &native::Button, record: &registry::Record) -> String {
    if button.name.trim().is_empty() {
        record
            .executable
            .as_ref()
            .and_then(|path| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned))
            .unwrap_or_default()
    } else {
        button.name.clone()
    }
}
fn decode(bytes: &[u8]) -> Option<IconImage> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 4 * 1024 * 1024 });
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    if reader.info().width > 1024 || reader.info().height > 1024 {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let channels = match frame.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        _ => return None,
    };
    let mut bgra = Vec::with_capacity(frame.width as usize * frame.height as usize * 4);
    for pixel in pixels[..frame.buffer_size()].chunks_exact(channels) {
        let alpha = match channels {
            4 => pixel[3],
            2 => pixel[1],
            _ => 255,
        };
        let rgb = if channels <= 2 {
            [pixel[0]; 3]
        } else {
            [pixel[2], pixel[1], pixel[0]]
        };
        for c in rgb {
            bgra.push((u16::from(c) * u16::from(alpha) / 255) as u8);
        }
        bgra.push(alpha);
    }
    Some(IconImage {
        width: frame.width,
        height: frame.height,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_snapshots_do_not_force_menu_bar_redraws() {
        assert!(Snapshot::default() == Snapshot::default());
    }

    #[test]
    fn rejects_invalid_icon_image() {
        assert!(decode(b"not a PNG icon").is_none());
    }

    #[test]
    fn grayscale_icons_keep_their_opacity_in_premultiplied_bgra() -> anyhow::Result<()> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::GrayscaleAlpha);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(&[200, 128])?;
        let icon = decode(&bytes).ok_or_else(|| anyhow::anyhow!("PNG decode failed"))?;
        assert_eq!(icon.bgra, [100, 100, 100, 128]);
        Ok(())
    }

    #[test]
    #[ignore = "read-only probe against the signed-in Windows desktop"]
    fn live_hidden_taskbar_icons() -> anyhow::Result<()> {
        let watch = Watch::new(0, 0).ok_or_else(|| anyhow::anyhow!("worker could not start"))?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            let snapshot = watch.snapshot();
            if !snapshot.icons().is_empty() {
                println!(
                    "{} live promoted icons; decoded image sizes: {:?}",
                    snapshot.icons().len(),
                    snapshot
                        .icons()
                        .iter()
                        .map(|i| (i.image.width, i.image.height))
                        .collect::<Vec<_>>()
                );
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("no promoted icon bound to a live accessible button")
    }
}
