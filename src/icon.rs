use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GetLastError, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, FF_SWISS, FW_BOLD, GdiFlush, HBITMAP, HDC, HGDIOBJ, OUT_TT_PRECIS, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON, SM_CYSMICON,
};

use crate::state::{IconSpec, IconTone};

pub struct OwnedIcon(pub HICON);

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DestroyIcon(self.0);
            }
        }
    }
}

struct DcGuard(HDC);
impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteDC(self.0);
            }
        }
    }
}

struct GdiObjGuard(HGDIOBJ);
impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
}

pub fn is_light_taskbar() -> bool {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value_name: Vec<u16> = "SystemUsesLightTheme\0".encode_utf16().collect();

    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && data != 0
}

fn palette_rgb(tone: IconTone, light_taskbar: bool) -> (u8, u8, u8) {
    match tone {
        IconTone::Normal => {
            if light_taskbar {
                (0x1F, 0x23, 0x28)
            } else {
                (0xFF, 0xFF, 0xFF)
            }
        }
        IconTone::Charging => {
            if light_taskbar {
                (0x1A, 0x7F, 0x37)
            } else {
                (0x3F, 0xB9, 0x50)
            }
        }
        IconTone::Low => (0xF5, 0x9E, 0x0B),
        IconTone::Critical => (0xEF, 0x44, 0x44),
        IconTone::Muted => (0x8B, 0x94, 0x9E),
    }
}

fn premultiply_and_draw_bar(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    rgb: (u8, u8, u8),
    charging_bar: bool,
) {
    let (tr, tg, tb) = rgb;
    for px in pixels.iter_mut() {
        let raw = *px;
        if raw == 0 {
            continue;
        }
        let b_cov = (raw & 0xFF) as u8;
        let g_cov = ((raw >> 8) & 0xFF) as u8;
        let r_cov = ((raw >> 16) & 0xFF) as u8;
        let alpha = r_cov.max(g_cov).max(b_cov);

        let out_b = ((u16::from(tb) * u16::from(alpha) + 127) / 255) as u32;
        let out_g = ((u16::from(tg) * u16::from(alpha) + 127) / 255) as u32;
        let out_r = ((u16::from(tr) * u16::from(alpha) + 127) / 255) as u32;
        *px = (u32::from(alpha) << 24) | (out_r << 16) | (out_g << 8) | out_b;
    }

    if charging_bar && width > 0 && height > 0 {
        let bar_pixel =
            0xFF00_0000 | (u32::from(tr) << 16) | (u32::from(tg) << 8) | u32::from(tb);
        let bar_h = 2usize.min(height);
        let x_pad = (width / 8).max(1);
        for y in (height - bar_h)..height {
            for x in x_pad..width.saturating_sub(x_pad) {
                pixels[y * width + x] = bar_pixel;
            }
        }
    }
}

pub fn render_icon(spec: &IconSpec, light_taskbar: bool) -> Result<OwnedIcon, u32> {
    unsafe {
        let width = GetSystemMetrics(SM_CXSMICON).max(16);
        let height = GetSystemMetrics(SM_CYSMICON).max(16);

        let mem_dc = CreateCompatibleDC(null_mut());
        if mem_dc.is_null() {
            return Err(GetLastError().max(1));
        }
        let _dc_guard = DcGuard(mem_dc);

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };

        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let color_bmp: HBITMAP =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
        if color_bmp.is_null() || bits_ptr.is_null() {
            return Err(GetLastError().max(1));
        }
        let _color_guard = GdiObjGuard(color_bmp);

        let pixel_count = (width as usize) * (height as usize);
        std::ptr::write_bytes(bits_ptr.cast::<u32>(), 0, pixel_count);

        let char_count = spec.text.chars().count();
        let font_px = if char_count >= 3 {
            -((height * 64) / 100).max(9)
        } else {
            -((height * 84) / 100).max(11)
        };

        let mut face = [0u16; 32];
        for (dst, src) in face.iter_mut().zip("Segoe UI".encode_utf16()) {
            *dst = src;
        }

        let font = CreateFontW(
            font_px,
            0,
            0,
            0,
            FW_BOLD as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_TT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(ANTIALIASED_QUALITY),
            u32::from(DEFAULT_PITCH | FF_SWISS),
            face.as_ptr(),
        );
        if font.is_null() {
            return Err(GetLastError().max(1));
        }
        let _font_guard = GdiObjGuard(font);

        let old_bmp = SelectObject(mem_dc, color_bmp);
        let old_font = SelectObject(mem_dc, font);

        SetBkMode(mem_dc, TRANSPARENT as i32);
        // Draw pure white onto black so grayscale intensity equals pixel alpha coverage.
        SetTextColor(mem_dc, 0x00FF_FFFF);

        let mut text_wide: Vec<u16> = spec.text.encode_utf16().collect();
        let bottom_inset = if spec.charging_bar { 2 } else { 0 };
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: (height - bottom_inset).max(1),
        };

        DrawTextW(
            mem_dc,
            text_wide.as_mut_ptr(),
            text_wide.len() as i32,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        GdiFlush();

        // Deselect before _font_guard and _color_guard drop so DeleteObject succeeds,
        // and construct the exclusive Rust slice only after GDI has finished touching bits_ptr.
        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);

        {
            let pixels = std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), pixel_count);
            premultiply_and_draw_bar(
                pixels,
                width as usize,
                height as usize,
                palette_rgb(spec.tone, light_taskbar),
                spec.charging_bar,
            );
        }

        let mask_stride_bytes = ((width as usize).div_ceil(16)) * 2;
        let mask_bits = vec![0u8; mask_stride_bytes * (height as usize)];
        let mask_bmp = CreateBitmap(width, height, 1, 1, mask_bits.as_ptr().cast());
        if mask_bmp.is_null() {
            return Err(GetLastError().max(1));
        }
        let _mask_guard = GdiObjGuard(mask_bmp);

        let icon_info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&icon_info);
        if hicon.is_null() {
            return Err(GetLastError().max(1));
        }

        Ok(OwnedIcon(hicon))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };

    #[test]
    fn renders_valid_icons_for_all_tones_themes_and_label_lengths() {
        let tones = [
            IconTone::Normal,
            IconTone::Charging,
            IconTone::Low,
            IconTone::Critical,
            IconTone::Muted,
        ];
        let texts = ["9", "40", "100", "--"];

        for &light in &[false, true] {
            for &tone in &tones {
                for &text in &texts {
                    let spec = IconSpec {
                        text: text.to_string(),
                        tone,
                        charging_bar: tone == IconTone::Charging,
                    };
                    let icon = render_icon(&spec, light).expect("icon rendering should succeed");
                    assert!(!icon.0.is_null());
                }
            }
        }
    }

    #[test]
    fn does_not_leak_gdi_or_user_handles_across_repeated_renders() {
        let warm_spec = IconSpec {
            text: "40".to_string(),
            tone: IconTone::Normal,
            charging_bar: false,
        };
        drop(render_icon(&warm_spec, false).expect("warmup render"));

        let proc = unsafe { GetCurrentProcess() };
        let gdi_before = unsafe { GetGuiResources(proc, GR_GDIOBJECTS) };
        let user_before = unsafe { GetGuiResources(proc, GR_USEROBJECTS) };

        for i in 0..200u8 {
            let spec = IconSpec {
                text: (i % 101).to_string(),
                tone: if i % 2 == 0 {
                    IconTone::Normal
                } else {
                    IconTone::Charging
                },
                charging_bar: i % 2 == 1,
            };
            let icon = render_icon(&spec, i % 3 == 0).expect("loop render");
            assert!(!icon.0.is_null());
        }

        let gdi_after = unsafe { GetGuiResources(proc, GR_GDIOBJECTS) };
        let user_after = unsafe { GetGuiResources(proc, GR_USEROBJECTS) };

        // GetGuiResources is process-wide and sibling tests run concurrently in threads;
        // any real per-render leak over 200 iterations would grow by >= 200 handles.
        assert!(
            gdi_after <= gdi_before + 8,
            "GDI handles leaked: before={gdi_before}, after={gdi_after}"
        );
        assert!(
            user_after <= user_before + 8,
            "USER handles leaked: before={user_before}, after={user_after}"
        );
    }

    #[test]
    fn premultiplies_coverage_pixels_and_draws_bottom_charging_bar() {
        let mut pixels = vec![0u32; 8 * 8];
        // Simulate GDI half-coverage grayscale pixel (0x00808080) at (3, 3)
        pixels[3 * 8 + 3] = 0x0080_8080;
        premultiply_and_draw_bar(&mut pixels, 8, 8, (0x40, 0xC0, 0x80), true);

        let tinted = pixels[3 * 8 + 3];
        let a = (tinted >> 24) & 0xFF;
        let r = (tinted >> 16) & 0xFF;
        let g = (tinted >> 8) & 0xFF;
        let b = tinted & 0xFF;
        assert_eq!(a, 0x80);
        assert_eq!(r, 0x20);
        assert_eq!(g, 0x60);
        assert_eq!(b, 0x40);

        // Bottom 2 rows (y=6,7), x in 1..7 must have full-alpha bar pixel 0xFF40C080
        assert_eq!(pixels[7 * 8 + 4], 0xFF40_C080);
        assert_eq!(pixels[7 * 8], 0);
    }
}
