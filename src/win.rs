//! Small RAII wrappers and helpers shared by the Win32-facing modules.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ,
};

pub struct DcGuard(pub HDC);

impl DcGuard {
    pub fn memory() -> Result<Self, u32> {
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            Err(last_error())
        } else {
            Ok(Self(dc))
        }
    }
}

impl Drop for DcGuard {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.0);
        }
    }
}

pub struct GdiObjGuard(pub HGDIOBJ);

impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
}

/// Zero-initialized top-down 32-bit BGRA bitmap whose pixels are directly addressable.
pub struct DibSection {
    bitmap: GdiObjGuard,
    bits: *mut u32,
    len: usize,
}

impl DibSection {
    pub fn new(width: usize, height: usize) -> Result<Self, u32> {
        unsafe {
            let mut bmi: BITMAPINFO = zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..zeroed()
            };
            let mut bits = null_mut();
            let bitmap =
                CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                return Err(last_error());
            }
            Ok(Self {
                bitmap: GdiObjGuard(bitmap),
                bits: bits.cast(),
                len: width * height,
            })
        }
    }

    pub fn handle(&self) -> HBITMAP {
        self.bitmap.0
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: the DIB section owns `len` u32 pixels until `bitmap` is dropped, and GDI has
        // finished batched drawing after GdiFlush.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.len)
        }
    }
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }.max(1)
}

pub fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copies `text` into a fixed Win32 buffer, always NUL-terminated and never splitting a surrogate.
pub fn copy_wide_truncated(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_units = dst.len().saturating_sub(1);
    let mut written = 0usize;
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let encoded = ch.encode_utf16(&mut buf);
        if written + encoded.len() > max_units {
            break;
        }
        dst[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_utf16_with_guaranteed_null_terminator_and_no_split_surrogate() {
        let mut buf = [0xFFFFu16; 8];
        copy_wide_truncated(&mut buf, "ATK 40%");
        assert_eq!(String::from_utf16(&buf[..7]).unwrap(), "ATK 40%");
        assert_eq!(buf[7], 0);

        let mut small = [0xFFFFu16; 4];
        copy_wide_truncated(&mut small, "AB\u{1F50B}");
        assert_eq!(small, [u16::from(b'A'), u16::from(b'B'), 0, 0]);
    }
}
