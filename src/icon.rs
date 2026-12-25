use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GetLastError, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject, DrawTextW,
    FF_SWISS, FW_SEMIBOLD, GdiFlush, HBITMAP, HDC, HGDIOBJ, OUT_TT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON, SM_CYSMICON,
};

use crate::state::{IconSpec, IconTone};

const SUPERSAMPLE: usize = 4;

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

fn premultiply_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u32;
    let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u32;
    let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u32;
    (u32::from(a) << 24) | (pr << 16) | (pg << 8) | pb
}

fn monochrome_rgb(light_taskbar: bool) -> (u8, u8, u8) {
    if light_taskbar {
        (0x1F, 0x23, 0x28)
    } else {
        (0xFF, 0xFF, 0xFF)
    }
}

fn rasterize_text_luma(text: &str, sw: usize, sh: usize, font_px: i32) -> Result<Vec<u8>, u32> {
    unsafe {
        let mem_dc = CreateCompatibleDC(null_mut());
        if mem_dc.is_null() {
            return Err(GetLastError().max(1));
        }
        let _dc_guard = DcGuard(mem_dc);

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: sw as i32,
            biHeight: -(sh as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..zeroed()
        };

        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let bmp = CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            null_mut(),
            0,
        );
        if bmp.is_null() || bits_ptr.is_null() {
            return Err(GetLastError().max(1));
        }
        let _bmp_guard = GdiObjGuard(bmp);

        let pixel_count = sw * sh;
        std::ptr::write_bytes(bits_ptr.cast::<u32>(), 0, pixel_count);

        let mut face = [0u16; 32];
        for (dst, src) in face.iter_mut().zip("Segoe UI Semibold".encode_utf16()) {
            *dst = src;
        }

        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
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

        let old_bmp = SelectObject(mem_dc, bmp);
        let old_font = SelectObject(mem_dc, font);

        SetBkMode(mem_dc, TRANSPARENT as i32);
        SetTextColor(mem_dc, 0x00FF_FFFF);

        let mut text_wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: sw as i32,
            bottom: sh as i32,
        };
        DrawTextW(
            mem_dc,
            text_wide.as_mut_ptr(),
            text_wide.len() as i32,
            &mut rect,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
        );
        GdiFlush();

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);

        let src = std::slice::from_raw_parts(bits_ptr.cast::<u32>(), pixel_count);
        let luma: Vec<u8> = src
            .iter()
            .map(|&px| {
                let b = (px & 0xFF) as u8;
                let g = ((px >> 8) & 0xFF) as u8;
                let r = ((px >> 16) & 0xFF) as u8;
                r.max(g).max(b)
            })
            .collect();
        Ok(luma)
    }
}

fn tight_ink_bounds(luma: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    for y in 0..h {
        let row = &luma[y * w..(y + 1) * w];
        for (x, &v) in row.iter().enumerate() {
            if v > 12 {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    if found {
        Some((min_x, min_y, max_x + 1, max_y + 1))
    } else {
        None
    }
}

fn point_in_polygon(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let intersects = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn draw_supersampled_bolt(canvas: &mut [u8], sw: usize, sh: usize, x: f32, y: f32, w: f32, h: f32) {
    let poly = [
        (x + w * 0.62, y + h * 0.00),
        (x + w * 0.05, y + h * 0.54),
        (x + w * 0.46, y + h * 0.54),
        (x + w * 0.34, y + h * 1.00),
        (x + w * 0.95, y + h * 0.44),
        (x + w * 0.54, y + h * 0.44),
    ];

    let x0 = (x.floor() as isize).max(0) as usize;
    let y0 = (y.floor() as isize).max(0) as usize;
    let x1 = ((x + w).ceil() as usize).min(sw);
    let y1 = ((y + h).ceil() as usize).min(sh);

    for py in y0..y1 {
        for px in x0..x1 {
            if point_in_polygon(px as f32 + 0.5, py as f32 + 0.5, &poly) {
                canvas[py * sw + px] = 255;
            }
        }
    }
}

fn downsample_4x_and_tint(
    canvas: &[u8],
    width: usize,
    height: usize,
    tone: IconTone,
    light_taskbar: bool,
) -> Vec<u32> {
    let sw = width * SUPERSAMPLE;
    let (r, g, b) = monochrome_rgb(light_taskbar);
    let mut out = vec![0u32; width * height];

    for y in 0..height {
        for x in 0..width {
            let mut sum = 0u32;
            for sy in 0..SUPERSAMPLE {
                let row_off = (y * SUPERSAMPLE + sy) * sw + x * SUPERSAMPLE;
                for sx in 0..SUPERSAMPLE {
                    sum += u32::from(canvas[row_off + sx]);
                }
            }
            let avg = ((sum + 8) / 16).min(255) as u8;
            let alpha = if tone == IconTone::Muted {
                ((u16::from(avg) * 170 + 127) / 255) as u8
            } else {
                avg
            };
            if alpha > 0 {
                out[y * width + x] = premultiply_bgra(r, g, b, alpha);
            }
        }
    }
    out
}

pub fn render_rgba(
    spec: &IconSpec,
    width: usize,
    height: usize,
    light_taskbar: bool,
) -> Result<Vec<u32>, u32> {
    let sw = width * SUPERSAMPLE;
    let sh = height * SUPERSAMPLE;
    let charging = spec.charging_bar;
    let char_count = spec.text.chars().count();

    let bolt_w = if charging { (sw * 24) / 100 } else { 0 };
    let bolt_h = if charging { (sh * 58) / 100 } else { 0 };
    let bolt_gap = if charging { (sw * 5) / 100 } else { 0 };
    let max_text_w = sw.saturating_sub(bolt_w + bolt_gap + 2).max(16);

    let mut font_px = match (char_count >= 3, charging) {
        (true, true) => ((sh * 62) / 100) as i32,
        (true, false) => ((sh * 72) / 100) as i32,
        (false, true) => ((sh * 78) / 100) as i32,
        (false, false) => ((sh * 92) / 100) as i32,
    };

    let mut chosen_luma = Vec::new();
    let mut chosen_bounds = None;

    for _ in 0..4 {
        let luma = rasterize_text_luma(&spec.text, sw, sh, font_px)?;
        let bounds = tight_ink_bounds(&luma, sw, sh);
        if let Some((min_x, _min_y, max_x, _max_y)) = bounds {
            let ink_w = max_x - min_x;
            chosen_luma = luma;
            chosen_bounds = bounds;
            if ink_w <= max_text_w || font_px <= 20 {
                break;
            }
            let scaled = (font_px as usize * max_text_w) / ink_w;
            font_px = (scaled as i32).min(font_px - 2).max(20);
        } else {
            chosen_luma = luma;
            chosen_bounds = None;
            break;
        }
    }

    let mut canvas = vec![0u8; sw * sh];
    if let Some((min_x, min_y, max_x, max_y)) = chosen_bounds {
        let ink_w = max_x - min_x;
        let ink_h = max_y - min_y;
        let total_w = ink_w + if charging { bolt_gap + bolt_w } else { 0 };
        let dst_x = sw.saturating_sub(total_w) / 2;
        let dst_y = sh.saturating_sub(ink_h) / 2;

        for ry in 0..ink_h {
            let ty = dst_y + ry;
            if ty >= sh {
                break;
            }
            for rx in 0..ink_w {
                let tx = dst_x + rx;
                if tx < sw {
                    canvas[ty * sw + tx] = chosen_luma[(min_y + ry) * sw + (min_x + rx)];
                }
            }
        }

        if charging {
            let bx = (dst_x + ink_w + bolt_gap) as f32;
            let by = (sh.saturating_sub(bolt_h) / 2) as f32;
            draw_supersampled_bolt(&mut canvas, sw, sh, bx, by, bolt_w as f32, bolt_h as f32);
        }
    }

    Ok(downsample_4x_and_tint(
        &canvas,
        width,
        height,
        spec.tone,
        light_taskbar,
    ))
}

pub fn render_grid_16(spec: &IconSpec, light_taskbar: bool) -> [u32; 256] {
    let mut out = [0u32; 256];
    if let Ok(pixels) = render_rgba(spec, 16, 16, light_taskbar) {
        out.copy_from_slice(&pixels[..256]);
    }
    out
}

pub fn render_icon(spec: &IconSpec, light_taskbar: bool) -> Result<OwnedIcon, u32> {
    unsafe {
        let width = GetSystemMetrics(SM_CXSMICON).max(16) as usize;
        let height = GetSystemMetrics(SM_CYSMICON).max(16) as usize;
        let rendered = render_rgba(spec, width, height, light_taskbar)?;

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

        let mut bits_ptr: *mut core::ffi::c_void = null_mut();
        let color_bmp: HBITMAP = CreateDIBSection(
            null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            null_mut(),
            0,
        );
        if color_bmp.is_null() || bits_ptr.is_null() {
            return Err(GetLastError().max(1));
        }
        let _color_guard = GdiObjGuard(color_bmp);

        {
            let pixels = std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), width * height);
            pixels.copy_from_slice(&rendered);
        }

        let mask_stride_bytes = width.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_stride_bytes * height];
        let mask_bmp = CreateBitmap(
            width as i32,
            height as i32,
            1,
            1,
            mask_bits.as_ptr().cast(),
        );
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

    fn is_monochrome_white_premultiplied(px: u32) -> bool {
        let a = (px >> 24) & 0xFF;
        let r = (px >> 16) & 0xFF;
        let g = (px >> 8) & 0xFF;
        let b = px & 0xFF;
        r == a && g == a && b == a
    }

    #[test]
    fn renders_monochrome_windows_digits_and_side_charging_bolt_on_16x16_grid() {
        let dark_40 = render_grid_16(
            &IconSpec {
                text: "40".to_string(),
                tone: IconTone::Normal,
                charging_bar: false,
            },
            false,
        );
        assert!(dark_40.iter().any(|&p| (p >> 24) >= 200), "digits should be bright");
        assert!(
            dark_40.iter().all(|&p| is_monochrome_white_premultiplied(p)),
            "dark taskbar digits must stay pure monochrome white"
        );
        let has_smooth_edge = dark_40.iter().any(|&p| {
            let a = (p >> 24) & 0xFF;
            a > 0 && a < 255
        });
        assert!(has_smooth_edge, "expected smooth anti-aliased edge pixels");

        let dark_15 = render_grid_16(
            &IconSpec {
                text: "15".to_string(),
                tone: IconTone::Low,
                charging_bar: false,
            },
            false,
        );
        assert!(dark_15.iter().all(|&p| is_monochrome_white_premultiplied(p)));

        let dark_60_chg = render_grid_16(
            &IconSpec {
                text: "60".to_string(),
                tone: IconTone::Charging,
                charging_bar: true,
            },
            false,
        );
        assert!(dark_60_chg
            .iter()
            .all(|&p| is_monochrome_white_premultiplied(p)));
        let has_right_bolt = (3..13).any(|y| (12..16).any(|x| (dark_60_chg[y * 16 + x] >> 24) > 100));
        assert!(has_right_bolt, "side lightning bolt missing when charging");

        let light_40 = render_grid_16(
            &IconSpec {
                text: "40".to_string(),
                tone: IconTone::Normal,
                charging_bar: false,
            },
            true,
        );
        // Light taskbar pixels must have dark RGB <= alpha * 0x28 / 255
        assert!(light_40.iter().any(|&p| (p >> 24) >= 200));
        assert!(light_40.iter().all(|&p| {
            let r = (p >> 16) & 0xFF;
            let g = (p >> 8) & 0xFF;
            let b = p & 0xFF;
            r <= 0x1F && g <= 0x23 && b <= 0x28
        }));
    }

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

        assert!(
            gdi_after <= gdi_before + 8,
            "GDI handles leaked: before={gdi_before}, after={gdi_after}"
        );
        assert!(
            user_after <= user_before + 8,
            "USER handles leaked: before={user_before}, after={user_after}"
        );
    }
}
