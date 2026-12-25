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

// DirectWrite-style text contrast curve: boosts white anti-aliased strokes on dark taskbars
// so thin stems match the crisp visual brightness of Windows 11 system icons.
fn contrast_alpha(lum: u8, tone: IconTone, light_taskbar: bool) -> u8 {
    if lum == 0 {
        return 0;
    }
    let gamma = if light_taskbar { 0.78f32 } else { 0.52f32 };
    let boosted = ((f32::from(lum) / 255.0).powf(gamma) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    if tone == IconTone::Muted {
        ((u16::from(boosted) * 170 + 127) / 255) as u8
    } else {
        boosted
    }
}

fn rasterize_hinted_text(
    text: &str,
    face_name: &str,
    work_w: usize,
    work_h: usize,
    font_px: i32,
) -> Result<Vec<u8>, u32> {
    unsafe {
        let mem_dc = CreateCompatibleDC(null_mut());
        if mem_dc.is_null() {
            return Err(GetLastError().max(1));
        }
        let _dc_guard = DcGuard(mem_dc);

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: work_w as i32,
            biHeight: -(work_h as i32),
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

        let pixel_count = work_w * work_h;
        std::ptr::write_bytes(bits_ptr.cast::<u32>(), 0, pixel_count);

        let mut face = [0u16; 32];
        for (dst, src) in face.iter_mut().zip(face_name.encode_utf16()) {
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
            left: 2,
            top: 2,
            right: work_w as i32,
            bottom: work_h as i32,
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
            if v > 18 {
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
        let intersects =
            ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn draw_smooth_bolt(
    out_luma: &mut [u8],
    width: usize,
    height: usize,
    bx: usize,
    by: usize,
    bw: usize,
    bh: usize,
) {
    const SS: usize = 4;
    let sw = (bw * SS) as f32;
    let sh = (bh * SS) as f32;
    let poly = [
        (sw * 0.80, sh * 0.00),
        (sw * 0.42, sh * 0.00),
        (sw * 0.00, sh * 0.57),
        (sw * 0.46, sh * 0.57),
        (sw * 0.18, sh * 1.00),
        (sw * 0.46, sh * 1.00),
        (sw * 1.00, sh * 0.41),
        (sw * 0.54, sh * 0.41),
    ];

    for y in 0..bh {
        let ty = by + y;
        if ty >= height {
            break;
        }
        for x in 0..bw {
            let tx = bx + x;
            if tx >= width {
                break;
            }
            let mut hits = 0u32;
            for sy in 0..SS {
                let py = (y * SS + sy) as f32 + 0.5;
                for sx in 0..SS {
                    let px = (x * SS + sx) as f32 + 0.5;
                    if point_in_polygon(px, py, &poly) {
                        hits += 1;
                    }
                }
            }
            let cov = ((hits * 255 + 8) / 16).min(255) as u8;
            if cov > out_luma[ty * width + tx] {
                out_luma[ty * width + tx] = cov;
            }
        }
    }
}

pub fn render_rgba(
    spec: &IconSpec,
    width: usize,
    height: usize,
    light_taskbar: bool,
) -> Result<Vec<u32>, u32> {
    let charging = spec.charging_bar;
    let char_count = spec.text.chars().count();

    // Use native Windows 11 Segoe UI Semibold for 1-2 discharging digits, and Windows's
    // built-in Bahnschrift SemiBold Condensed when sharing horizontal space with the charging bolt or 3 digits.
    let face_name = if charging || char_count >= 3 {
        "Bahnschrift SemiBold Condensed"
    } else {
        "Segoe UI Semibold"
    };

    let bolt_w = if charging { ((width * 5) / 16).max(5) } else { 0 };
    let bolt_h = if charging { ((height * 82) / 100).max(13) } else { 0 };
    let bolt_gap = if charging { (width / 16).max(1) } else { 0 };
    let max_text_w = width.saturating_sub(bolt_w + bolt_gap).max(8);

    let work_w = (width * 2).max(32);
    let work_h = (height * 2).max(32);

    let mut font_px = match (char_count >= 3, charging) {
        (true, true) => ((height * 82) / 100).max(10) as i32,
        (true, false) => ((height * 90) / 100).max(11) as i32,
        (false, true) => ((height * 94) / 100).max(12) as i32,
        (false, false) => ((height * 94) / 100).max(12) as i32,
    };

    let mut chosen_luma = Vec::new();
    let mut chosen_bounds = None;

    for _ in 0..6 {
        let luma = rasterize_hinted_text(&spec.text, face_name, work_w, work_h, font_px)?;
        let bounds = tight_ink_bounds(&luma, work_w, work_h);
        if let Some((min_x, _min_y, max_x, _max_y)) = bounds {
            let ink_w = max_x - min_x;
            chosen_luma = luma;
            chosen_bounds = bounds;
            if ink_w <= max_text_w || font_px <= 9 {
                break;
            }
            font_px -= 1;
        } else {
            chosen_luma = luma;
            chosen_bounds = None;
            break;
        }
    }

    let mut out_luma = vec![0u8; width * height];
    if let Some((min_x, min_y, max_x, max_y)) = chosen_bounds {
        let ink_w = (max_x - min_x).min(max_text_w);
        let ink_h = (max_y - min_y).min(height);
        let total_w = (ink_w + if charging { bolt_gap + bolt_w } else { 0 }).min(width);
        let dst_x = width.saturating_sub(total_w) / 2;
        let dst_y = height.saturating_sub(ink_h) / 2;

        for ry in 0..ink_h {
            let ty = dst_y + ry;
            for rx in 0..ink_w {
                let tx = dst_x + rx;
                if tx < width && ty < height {
                    out_luma[ty * width + tx] = chosen_luma[(min_y + ry) * work_w + (min_x + rx)];
                }
            }
        }

        if charging {
            let bx = (dst_x + ink_w + bolt_gap).min(width.saturating_sub(bolt_w));
            let by = height.saturating_sub(bolt_h) / 2;
            draw_smooth_bolt(&mut out_luma, width, height, bx, by, bolt_w, bolt_h);
        }
    }

    let (r, g, b) = monochrome_rgb(light_taskbar);
    let out: Vec<u32> = out_luma
        .into_iter()
        .map(|lum| {
            let alpha = contrast_alpha(lum, spec.tone, light_taskbar);
            if alpha == 0 {
                0
            } else {
                premultiply_bgra(r, g, b, alpha)
            }
        })
        .collect();
    Ok(out)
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
        // Full-brightness stems must hit pure 0xFFFFFFFF (not dimmed gray blur)
        assert!(
            dark_40.contains(&0xFFFF_FFFF),
            "digits must contain full-brightness stems"
        );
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
        let bolt_bright_rows = (1..15)
            .filter(|&y| (11..16).any(|x| dark_60_chg[y * 16 + x] == 0xFFFF_FFFF))
            .count();
        assert!(
            bolt_bright_rows >= 8,
            "charging lightning bolt must be tall and full-brightness (got {bolt_bright_rows} bright rows)"
        );

        let light_40 = render_grid_16(
            &IconSpec {
                text: "40".to_string(),
                tone: IconTone::Normal,
                charging_bar: false,
            },
            true,
        );
        assert!(light_40.contains(&0xFF1F_2328));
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
