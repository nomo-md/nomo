//! Create one mirrored copy of the user's arrow for the text selection margin.
use windows::{
    Win32::{
        Graphics::Gdi::{BITMAP, GetBitmapBits, GetObjectW, HBITMAP, SetBitmapBits},
        UI::WindowsAndMessaging::{CreateIconIndirect, GetIconInfo, HCURSOR, ICONINFO},
    },
    core::Owned,
};

fn mirror_bitmap(bitmap: HBITMAP) -> Option<u32> {
    let mut info = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    if unsafe { GetObjectW(bitmap.into(), size, Some((&raw mut info).cast())) } != size
        || info.bmPlanes != 1 || info.bmWidth <= 0 || info.bmHeight <= 0 || info.bmWidthBytes <= 0
    {
        return None;
    }
    let len = info.bmWidthBytes.checked_mul(info.bmHeight)?;
    let width = info.bmWidth as usize;
    let mut bytes = vec![0u8; len as usize];
    if unsafe { GetBitmapBits(bitmap, len, bytes.as_mut_ptr().cast()) } != len {
        return None;
    }
    // Preserve alpha, row padding and both stacked halves of a monochrome cursor.
    let bits = info.bmBitsPixel as usize;
    if !matches!(bits, 1 | 8 | 16 | 24 | 32) || width.checked_mul(bits)?.div_ceil(8) > info.bmWidthBytes as usize {
        return None;
    }
    for row in bytes.chunks_exact_mut(info.bmWidthBytes as usize) {
        for x in 0..width / 2 {
            let other = width - 1 - x;
            if bits == 1 {
                let a = 0x80 >> (x % 8);
                let b = 0x80 >> (other % 8);
                if (row[x / 8] & a == 0) != (row[other / 8] & b == 0) {
                    row[x / 8] ^= a;
                    row[other / 8] ^= b;
                }
            } else {
                let channels = bits / 8;
                for c in 0..channels {
                    row.swap(x * channels + c, other * channels + c);
                }
            }
        }
    }
    (unsafe { SetBitmapBits(bitmap, len as u32, bytes.as_ptr().cast()) } == len).then_some(width as u32)
}

pub(crate) fn mirrored_arrow(arrow: HCURSOR) -> Option<HCURSOR> {
    let mut info = ICONINFO::default();
    unsafe { GetIconInfo(arrow.into(), &mut info) }.ok()?;
    // GetIconInfo returns private copies. CreateIconIndirect copies them again.
    let _mask = unsafe { Owned::new(info.hbmMask) };
    let _color = unsafe { Owned::new(info.hbmColor) };
    let width = mirror_bitmap(info.hbmMask)?;
    if !info.hbmColor.is_invalid() && mirror_bitmap(info.hbmColor)? != width {
        return None;
    }
    info.xHotspot = (width - 1).checked_sub(info.xHotspot)?;
    unsafe { CreateIconIndirect(&info) }.ok().map(|icon| HCURSOR(icon.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW};

    #[test]
    fn selection_pointer_reflects_the_system_hotspot() {
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap();
        let reflected = unsafe { Owned::new(mirrored_arrow(arrow).unwrap()) };
        let hotspot = |cursor: HCURSOR| {
            let mut info = ICONINFO::default();
            unsafe { GetIconInfo(cursor.into(), &mut info) }.unwrap();
            let _mask = unsafe { Owned::new(info.hbmMask) };
            let _color = unsafe { Owned::new(info.hbmColor) };
            assert!(!info.fIcon.as_bool());
            (info.xHotspot, info.yHotspot, mirror_bitmap(info.hbmMask).unwrap())
        };
        let (x, y, width) = hotspot(arrow);
        assert_eq!(hotspot(*reflected), (width - 1 - x, y, width));
    }
}
