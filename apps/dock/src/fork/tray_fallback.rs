//! Reads the live tray icons straight from the real taskbar surface.
//!
//! The registry's `IconSnapshot` cache is not updated by `NIM_MODIFY` (issue
//! #121) and records for a few shells are not locatable via
//! `Shell_NotifyIconGetRect`, so snapshots can carry stale colours or miss an
//! icon entirely. `PrintWindow(Shell_TrayWnd)` still paints the real tray even
//! while Muelle's Dock covers it on screen; each live UIA button rectangle maps
//! to one 24px (at 150% DPI) icon sprite inside that paint. Alpha is recovered
//! against the solid taskbar material so the sprite sits cleanly on Muelle's
//! glass bar.
use muelle_shell::icons::IconImage;
use std::sync::Arc;
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HDC, ReleaseDC, SelectObject,
        },
        UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, GetWindowRect},
    },
};

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> i32;
}

pub(super) struct TaskbarShot {
    origin: (i32, i32),
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// Renders the live `Shell_TrayWnd` into an off-screen DIB.
pub(super) fn taskbar_shot() -> Option<TaskbarShot> {
    // SAFETY: Every GDI object created below is released before returning.
    unsafe {
        let tray = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        // Only the notification area is needed; rendering TrayNotifyWnd is
        // roughly 40% faster than the whole taskbar on the flashing poll.
        let hwnd = FindWindowExW(Some(tray), None, w!("TrayNotifyWnd"), None).unwrap_or(tray);
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect).ok()?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 || width > 8192 || height > 512 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height: top-down rows.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bitmap =
            CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok();
        let shot = match bitmap {
            Some(bitmap) if !bits.is_null() => {
                let previous = SelectObject(memory, bitmap.into());
                let printed = PrintWindow(hwnd, memory, 2);
                let shot = (printed != 0).then(|| {
                    let len = (width * height * 4) as usize;
                    let mut bgra = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
                    // GDI leaves the alpha byte undefined; the taskbar surface
                    // itself is opaque.
                    bgra.as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .for_each(|pixel| pixel[3] = 255);
                    TaskbarShot {
                        origin: (rect.left, rect.top),
                        width: width as u32,
                        height: height as u32,
                        bgra,
                    }
                });
                SelectObject(memory, previous);
                let _ = DeleteObject(bitmap.into());
                shot
            }
            _ => None,
        };
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        shot
    }
}

/// Crops one tray glyph out of the taskbar paint and recovers premultiplied
/// BGRA with transparency against the taskbar's solid material colour.
pub(super) fn extract_icon(shot: &TaskbarShot, button: RECT) -> Option<(Vec<u8>, IconImage)> {
    let left = button.left - shot.origin.0;
    let top = button.top - shot.origin.1;
    let bw = button.right - button.left;
    let bh = button.bottom - button.top;
    if bw <= 0 || bh <= 0 {
        return None;
    }
    // A 16px logical glyph sits centred in a 32x48 logical button; at any DPI
    // the glyph box is one third of the button height.
    let side = (bh / 3).clamp(12, 64);
    let icon_left = left + (bw - side) / 2;
    let icon_top = top + (bh - side) / 2;
    if icon_left < 0
        || icon_top < 0
        || icon_left + side > shot.width as i32
        || icon_top + side > shot.height as i32
    {
        return None;
    }
    let pixel = |x: i32, y: i32| -> [u8; 3] {
        let offset = (((y * shot.width as i32 + x) * 4) as usize).min(shot.bgra.len() - 4);
        let p = &shot.bgra[offset..offset + 3];
        [p[0], p[1], p[2]]
    };
    // Corner of the button is plain taskbar material, away from the glyph.
    let bg = pixel(left + 2, top + 2);
    let mut bgra = Vec::with_capacity((side * side * 4) as usize);
    for dy in 0..side {
        for dx in 0..side {
            let seen = pixel(icon_left + dx, icon_top + dy);
            let distance = seen
                .iter()
                .zip(bg.iter())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            if distance <= 2 {
                bgra.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            // Feather only the anti-aliased rim; solid glyph pixels stay opaque.
            let alpha = (f32::from(distance) / 12.0).min(1.0);
            let inverse = 1.0 - alpha;
            let mut out = [0u8; 4];
            for channel in 0..3 {
                let fg = ((f32::from(seen[channel]) - f32::from(bg[channel]) * inverse) / alpha)
                    .clamp(0.0, 255.0);
                out[channel] = (fg * alpha).round() as u8;
            }
            out[3] = (alpha * 255.0).round() as u8;
            bgra.extend_from_slice(&out);
        }
    }
    let raw = bgra.clone();
    Some((
        raw,
        IconImage {
            width: side as u32,
            height: side as u32,
            bgra,
        },
    ))
}
/// Builds the top-bar tray icons from one live taskbar paint and the current
/// UIA buttons. Used both by full scans and by the fast flashing-icon refresh.
pub(super) fn live_icons(
    buttons: &[super::native::Button],
    old: &super::Snapshot,
    names: &std::collections::HashMap<u64, String>,
) -> Option<Vec<super::Icon>> {
    let shot = taskbar_shot()?;
    let old_icons = old.icons();
    let mut icons = Vec::new();
    for button in buttons {
        let id = super::live_button_id(button.rect);
        let Some((raw, image)) = extract_icon(&shot, button.rect) else {
            continue;
        };
        if !raw.chunks_exact(4).any(|pixel| pixel[3] != 0) {
            continue;
        }
        let previous = old_icons
            .iter()
            .find(|i| i.id == id && i.png.as_ref() == raw.as_slice());
        let image = previous
            .map(|i| i.image.clone())
            .unwrap_or_else(|| Arc::new(image));
        let raw = previous
            .map_or_else(|| Arc::from(raw), |i| i.png.clone());
        let registered = names
            .get(&id)
            .filter(|name| !name.trim().is_empty())
            .cloned();
        let name = if let Some(name) = registered {
            name
        } else if !button.name.trim().is_empty() {
            button.name.clone()
        } else {
            old_icons
                .iter()
                .find(|i| i.id == id)
                .map(|i| i.name.clone())
                .unwrap_or_default()
        };
        icons.push((
            button.rect.left,
            super::Icon {
                id,
                name,
                image,
                png: raw,
            },
        ));
    }
    icons.sort_by_key(|(left, _)| *left);
    Some(icons.into_iter().map(|(_, icon)| icon).collect())
}
