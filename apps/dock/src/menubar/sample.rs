//! Fork-only screen sampling used to adapt the top bar's ink colour to the
//! wallpaper behind each part of its glass capsule.

use std::mem::size_of;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};

/// Per-pixel luma `(299r + 587g + 114b) / 1000` of a screen row, left to right.
#[must_use]
pub fn row_luma(x: i32, y: i32, width: i32) -> Option<Vec<u8>> {
    let pixels = row_pixels(x, y, width)?;
    Some(
        pixels
            .into_iter()
            .map(|pixel| {
                let [b, g, r, _] = pixel.to_le_bytes();
                ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000) as u8
            })
            .collect(),
    )
}

fn row_pixels(x: i32, y: i32, width: i32) -> Option<Vec<u32>> {
    let len = usize::try_from(width).ok().filter(|len| *len > 0)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: Every handle created here is released before returning, and
    // `bits` holds `width` 32-bit pixels while the bitmap lives.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        let pixels = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .ok()
            .and_then(|bitmap| {
                let previous = SelectObject(memory, bitmap.into());
                let copied = BitBlt(memory, 0, 0, width, 1, Some(screen), x, y, SRCCOPY).is_ok();
                let pixels = (copied && !bits.is_null())
                    .then(|| std::slice::from_raw_parts(bits.cast::<u32>(), len).to_vec());
                SelectObject(memory, previous);
                let _ = DeleteObject(bitmap.into());
                pixels
            });
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels
    }
}