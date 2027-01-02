use std::mem::size_of;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateFontW, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DrawTextW, FF_SWISS, FW_SEMIBOLD,
    OUT_TT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, HICON, ICONINFO,
};

use crate::protocol::HeadsetStatus;
use crate::state::{IconTone, battery_bar_count, icon_tone};
use crate::win::{DcGuard, DibSection, GdiObjGuard, last_error};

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

// DirectWrite-style text contrast curve: boosts white anti-aliased strokes on dark taskbars
// so thin stems match the crisp visual brightness of Windows 11 system icons.
fn contrast_alpha(lum: u8, muted: bool, light_taskbar: bool) -> u8 {
    if lum == 0 {
        return 0;
    }
    let gamma = if light_taskbar { 0.78f32 } else { 0.52f32 };
    let boosted = ((f32::from(lum) / 255.0).powf(gamma) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;
    if muted {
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
        let mem_dc = DcGuard::memory()?;
        let mut dib = DibSection::new(work_w, work_h)?;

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
            return Err(last_error());
        }
        let _font_guard = GdiObjGuard(font);

        let old_bmp = SelectObject(mem_dc.0, dib.handle());
        let old_font = SelectObject(mem_dc.0, font);

        SetBkMode(mem_dc.0, TRANSPARENT as i32);
        SetTextColor(mem_dc.0, 0x00FF_FFFF);

        let mut text_wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            left: 2,
            top: 2,
            right: work_w as i32,
            bottom: work_h as i32,
        };
        DrawTextW(
            mem_dc.0,
            text_wide.as_mut_ptr(),
            text_wide.len() as i32,
            &mut rect,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
        );

        SelectObject(mem_dc.0, old_font);
        SelectObject(mem_dc.0, old_bmp);

        let luma: Vec<u8> = dib
            .pixels_mut()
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
        let intersects = ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn blend_over(dst: u32, r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 0 {
        return dst;
    }
    let sa = u32::from(a);
    let sr = (u32::from(r) * sa + 127) / 255;
    let sg = (u32::from(g) * sa + 127) / 255;
    let sb = (u32::from(b) * sa + 127) / 255;

    let inv = 255 - sa;
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);

    (oa << 24) | (or << 16) | (og << 8) | ob
}

fn sd_rounded_box(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) -> f32 {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = ((x1 - x0) * 0.5 - radius).max(0.0);
    let hy = ((y1 - y0) * 0.5 - radius).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

type Rgb = (u8, u8, u8);
type Rgba = (u8, u8, u8, u8);

/// Battery color (with opacity) and text color for a tone on a dark or light taskbar.
fn palette(tone: IconTone, light_taskbar: bool) -> (Rgba, Rgb) {
    let opaque = |(r, g, b): Rgb| (r, g, b, 255);
    match (tone, light_taskbar) {
        (IconTone::Muted, true) => ((0x6E, 0x76, 0x80, 195), (0x6E, 0x76, 0x80)),
        (IconTone::Muted, false) => ((0x96, 0x9C, 0xA6, 200), (0x96, 0x9C, 0xA6)),
        (IconTone::Low, true) => (opaque((0xA8, 0x4F, 0x00)), (0xA8, 0x4F, 0x00)),
        (IconTone::Low, false) => (opaque((0xFF, 0xB0, 0x2E)), (0xFF, 0xB0, 0x2E)),
        (IconTone::Critical, true) => (opaque((0xC4, 0x1E, 0x1E)), (0xC4, 0x1E, 0x1E)),
        (IconTone::Critical, false) => (opaque((0xFF, 0x6B, 0x64)), (0xFF, 0x6B, 0x64)),
        (IconTone::Full, true) => (opaque((0x0F, 0x7B, 0x0F)), (0x1F, 0x23, 0x28)),
        (IconTone::Full, false) => (opaque((0x4C, 0xD0, 0x7D)), (0xF0, 0xF2, 0xF6)),
        (IconTone::Normal | IconTone::Charging, true) => {
            (opaque((0x1F, 0x23, 0x28)), (0x1F, 0x23, 0x28))
        }
        (IconTone::Normal | IconTone::Charging, false) => {
            (opaque((0xE4, 0xE8, 0xEE)), (0xF0, 0xF2, 0xF6))
        }
    }
}

pub fn render_widget_bgra(
    status: &HeadsetStatus,
    width: usize,
    height: usize,
    light_taskbar: bool,
    hovered: bool,
) -> Result<Vec<u32>, u32> {
    let scale = (height as f32 / 28.0).max(0.75);
    let mut pixels = vec![0u32; width * height];

    // Optional Windows 11 subtle hover pill behind the widget
    if hovered {
        let (hr, hg, hb, ha) = if light_taskbar {
            (0x00u8, 0x00, 0x00, 18u8)
        } else {
            (0xFFu8, 0xFF, 0xFF, 22u8)
        };
        let pad_x = 1.0 * scale;
        let pad_y = 1.0 * scale;
        let rad = 4.5 * scale;
        for y in 0..height {
            let py = y as f32 + 0.5;
            for x in 0..width {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(
                    px,
                    py,
                    pad_x,
                    pad_y,
                    width as f32 - pad_x,
                    height as f32 - pad_y,
                    rad,
                );
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (cov * f32::from(ha)).round() as u8;
                    pixels[y * width + x] = blend_over(pixels[y * width + x], hr, hg, hb, a);
                }
            }
        }
    }

    let level_opt = match status {
        HeadsetStatus::Connected(r) => Some(r.level),
        HeadsetStatus::Offline(_) | HeadsetStatus::Disconnected => None,
    };
    let tone = icon_tone(status);
    let charging = tone == IconTone::Charging;

    let ((ir, ig, ib, ia), (tr, tg, tb)) = palette(tone, light_taskbar);

    // Compact ATK Web Hub proportions fitting cleanly inside 64x28 (2 x 32px Windows 11 tray slots)
    let bx = 3.0 * scale;
    let bw = 17.5 * scale;
    let bh = 10.5 * scale;
    let by = (height as f32 - bh) * 0.5;
    let half_stroke = 0.72 * scale;
    let rad = 1.9 * scale;

    let nub_w = 1.8 * scale;
    let nub_h = 4.2 * scale;
    let nub_x = bx + bw + 0.4 * scale;
    let nub_y = (height as f32 - nub_h) * 0.5;

    let gap_x0 = bx + bw * 0.30;
    let gap_x1 = bx + bw * 0.70;

    for y in 0..height {
        let py = y as f32 + 0.5;
        for x in 0..width {
            let px = x as f32 + 0.5;

            // Positive battery nub on right
            let d_nub = sd_rounded_box(
                px,
                py,
                nub_x,
                nub_y,
                nub_x + nub_w,
                nub_y + nub_h,
                0.9 * scale,
            );
            let cov_nub = (0.5 - d_nub).clamp(0.0, 1.0);
            if cov_nub > 0.0 {
                let a = (cov_nub * f32::from(ia)).round() as u8;
                pixels[y * width + x] = blend_over(pixels[y * width + x], ir, ig, ib, a);
            }

            // Battery outline (split `[` and `]` brackets when charging, full box otherwise)
            let d_box = sd_rounded_box(px, py, bx, by, bx + bw, by + bh, rad);
            let mut cov_outline = (half_stroke + 0.5 - d_box.abs()).clamp(0.0, 1.0);
            if charging && cov_outline > 0.0 {
                let left_mask = (gap_x0 - px + 0.5).clamp(0.0, 1.0);
                let right_mask = (px - gap_x1 + 0.5).clamp(0.0, 1.0);
                cov_outline *= left_mask.max(right_mask);
            }
            if cov_outline > 0.0 {
                let a = (cov_outline * f32::from(ia)).round() as u8;
                pixels[y * width + x] = blend_over(pixels[y * width + x], ir, ig, ib, a);
            }
        }
    }

    if charging {
        // Supersampled bright orange lightning bolt + subtle warm orange glow (ATK Hub image 2)
        let cx = bx + bw * 0.50;
        let cy = by + bh * 0.50;
        let boltw = bw * 0.44;
        let bolth = bh * 1.18;
        let poly = [
            (cx + boltw * 0.14, cy - bolth * 0.50),
            (cx - boltw * 0.46, cy + bolth * 0.06),
            (cx + boltw * 0.02, cy + bolth * 0.06),
            (cx - boltw * 0.14, cy + bolth * 0.50),
            (cx + boltw * 0.46, cy - bolth * 0.06),
            (cx - boltw * 0.02, cy - bolth * 0.06),
        ];

        const SS: usize = 4;
        let mut bolt_alpha = vec![0u8; width * height];
        let x0 = ((cx - boltw).floor() as isize).max(0) as usize;
        let y0 = ((cy - bolth).floor() as isize).max(0) as usize;
        let x1 = ((cx + boltw).ceil() as usize).min(width);
        let y1 = ((cy + bolth).ceil() as usize).min(height);

        for y in y0..y1 {
            for x in x0..x1 {
                let mut hits = 0u32;
                for sy in 0..SS {
                    let py = y as f32 + (sy as f32 + 0.5) / SS as f32;
                    for sx in 0..SS {
                        let px = x as f32 + (sx as f32 + 0.5) / SS as f32;
                        if point_in_polygon(px, py, &poly) {
                            hits += 1;
                        }
                    }
                }
                bolt_alpha[y * width + x] = ((hits * 255 + 8) / 16).min(255) as u8;
            }
        }

        // Soft warm orange glow (5x5 weighted blur of bolt mask)
        let gx0 = x0.saturating_sub(3);
        let gy0 = y0.saturating_sub(3);
        let gx1 = (x1 + 3).min(width);
        let gy1 = (y1 + 3).min(height);
        for y in gy0..gy1 {
            for x in gx0..gx1 {
                let mut sum = 0u32;
                let mut weight_sum = 0u32;
                for dy in -2isize..=2 {
                    let ny = y as isize + dy;
                    if ny < 0 || ny >= height as isize {
                        continue;
                    }
                    for dx in -2isize..=2 {
                        let nx = x as isize + dx;
                        if nx < 0 || nx >= width as isize {
                            continue;
                        }
                        let w = (5 - (dx.abs() + dy.abs()).min(4)) as u32;
                        sum += u32::from(bolt_alpha[ny as usize * width + nx as usize]) * w;
                        weight_sum += w;
                    }
                }
                if let Some(avg) = sum.checked_div(weight_sum) {
                    let glow_a = (avg * 95 / 255) as u8;
                    if glow_a > 0 {
                        pixels[y * width + x] =
                            blend_over(pixels[y * width + x], 0xFF, 0x6A, 0x0C, glow_a);
                    }
                }
            }
        }

        // Crisp orange bolt core on top
        for y in y0..y1 {
            for x in x0..x1 {
                let a = bolt_alpha[y * width + x];
                if a > 0 {
                    pixels[y * width + x] = blend_over(pixels[y * width + x], 0xFF, 0x74, 0x10, a);
                }
            }
        }
    } else if let Some(level) = level_opt {
        // 1..=5 vertical rounded battery bars, or one solid fill once fully charged
        let full = tone == IconTone::Full;
        let bars = if full {
            1
        } else {
            usize::from(battery_bar_count(level))
        };
        let pad_x = 2.6 * scale;
        let pad_y = 2.5 * scale;
        let bar_gap = 1.05 * scale;
        let inner_w = bw - 2.0 * pad_x;
        let bar_w = if full {
            inner_w
        } else {
            (inner_w - 4.0 * bar_gap) / 5.0
        };
        let bar_y0 = by + pad_y;
        let bar_y1 = by + bh - pad_y;
        let bar_r = 0.45 * scale;

        for i in 0..bars {
            let x0 = bx + pad_x + i as f32 * (bar_w + bar_gap);
            let x1 = x0 + bar_w;
            let px0 = (x0.floor() as isize).max(0) as usize;
            let px1 = (x1.ceil() as usize).min(width);
            let py0 = (bar_y0.floor() as isize).max(0) as usize;
            let py1 = (bar_y1.ceil() as usize).min(height);

            for y in py0..py1 {
                let py = y as f32 + 0.5;
                for x in px0..px1 {
                    let px = x as f32 + 0.5;
                    let d = sd_rounded_box(px, py, x0, bar_y0, x1, bar_y1, bar_r);
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (cov * f32::from(ia)).round() as u8;
                        pixels[y * width + x] = blend_over(pixels[y * width + x], ir, ig, ib, a);
                    }
                }
            }
        }
    }

    // Crisp native Windows 11 Segoe UI Semibold percentage text matching the taskbar clock height
    let label = match status {
        HeadsetStatus::Connected(r) if r.is_minimum() => format!("{}%+", r.level),
        HeadsetStatus::Connected(r) => format!("{}%", r.level),
        HeadsetStatus::Offline(_) | HeadsetStatus::Disconnected => "--".to_string(),
    };
    let font_px = (12.5 * scale).round().max(10.0) as i32;
    let work_w = (width * 2).max(128);
    let work_h = (height * 2).max(48);
    let luma = rasterize_hinted_text(&label, "Segoe UI Semibold", work_w, work_h, font_px)?;
    if let Some((min_x, min_y, max_x, max_y)) = tight_ink_bounds(&luma, work_w, work_h) {
        let ink_w = max_x - min_x;
        let ink_h = max_y - min_y;
        let dst_x = (nub_x + nub_w + 4.0 * scale).round() as usize;
        let dst_y = height.saturating_sub(ink_h) / 2;

        for ry in 0..ink_h {
            let ty = dst_y + ry;
            if ty >= height {
                break;
            }
            for rx in 0..ink_w {
                let tx = dst_x + rx;
                if tx >= width {
                    break;
                }
                let lum = luma[(min_y + ry) * work_w + (min_x + rx)];
                let a = contrast_alpha(lum, tone == IconTone::Muted, light_taskbar);
                if a > 0 {
                    pixels[ty * width + tx] = blend_over(pixels[ty * width + tx], tr, tg, tb, a);
                }
            }
        }
    }

    // Floor alpha to 1 across the full widget rect so UpdateLayeredWindow hit-testing catches
    // hover and right/left clicks anywhere inside the widget pill.
    for px in &mut pixels {
        if (*px >> 24) == 0 {
            *px = 0x0100_0000;
        }
    }

    Ok(pixels)
}

pub fn render_transparent_icon() -> Result<OwnedIcon, u32> {
    unsafe {
        let color = DibSection::new(16, 16)?;

        let mask_bits = [0xFFu8; 32];
        let mask_bmp = CreateBitmap(16, 16, 1, 1, mask_bits.as_ptr().cast());
        if mask_bmp.is_null() {
            return Err(last_error());
        }
        let _mask_guard = GdiObjGuard(mask_bmp);

        let icon_info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color.handle(),
        };
        let hicon = CreateIconIndirect(&icon_info);
        if hicon.is_null() {
            return Err(last_error());
        }
        Ok(OwnedIcon(hicon))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BatteryReading, ChargeState, ConnectionMode};
    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };

    const W: usize = 64;
    const H: usize = 28;

    fn status(level: u8, state: ChargeState) -> HeadsetStatus {
        HeadsetStatus::Connected(BatteryReading {
            level,
            state,
            mode: ConnectionMode::Dongle,
            raw_state: 0,
        })
    }

    fn render(status: &HeadsetStatus, light: bool) -> Vec<u32> {
        render_widget_bgra(status, W, H, light, false).expect("widget render")
    }

    /// Whether a nearly opaque pixel matching `pred(r, g, b)` exists in the battery area.
    fn battery_has(pixels: &[u32], pred: impl Fn(u32, u32, u32) -> bool) -> bool {
        (0..H).any(|y| {
            (0..24).any(|x| {
                let p = pixels[y * W + x];
                (p >> 24) > 200 && pred((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF)
            })
        })
    }

    fn is_orange(r: u32, g: u32, b: u32) -> bool {
        r > 200 && g < 150 && b < 60
    }

    fn is_green(r: u32, g: u32, b: u32) -> bool {
        g > r + 50 && g > b + 50
    }

    #[test]
    fn draws_neutral_bars_and_text_while_discharging() {
        let pixels = render(&status(100, ChargeState::Discharging), false);
        assert_eq!(pixels.len(), W * H);
        assert!(
            pixels.iter().all(|&p| (p >> 24) >= 1),
            "must stay clickable"
        );
        assert!((6..22).any(|y| (27..W).any(|x| (pixels[y * W + x] >> 24) >= 200)));
        assert!(!battery_has(&pixels, is_orange));
        assert!(!battery_has(&pixels, is_green));
    }

    #[test]
    fn distinguishes_charging_from_fully_charged() {
        for light in [false, true] {
            let charging = render(&status(60, ChargeState::Charging), light);
            assert!(battery_has(&charging, is_orange));
            assert!(!battery_has(&charging, is_green));

            let full = render(&status(100, ChargeState::Full), light);
            assert!(battery_has(&full, is_green));
            assert!(!battery_has(&full, is_orange));
        }
    }

    #[test]
    fn marks_wired_charging_level_as_minimum_without_clipping() {
        let charging = |mode| {
            HeadsetStatus::Connected(BatteryReading {
                level: 88,
                state: ChargeState::Charging,
                mode,
                raw_state: 3,
            })
        };
        // The same widget at 100%, 125%, 150% and 200% display scaling.
        for (w, h) in [(64, 28), (80, 35), (96, 42), (128, 56)] {
            let draw = |mode| render_widget_bgra(&charging(mode), w, h, false, false).unwrap();
            let wired = draw(ConnectionMode::Wired);
            assert_ne!(wired, draw(ConnectionMode::Dongle));
            assert!(
                (0..h).all(|y| wired[y * w + w - 1] >> 24 <= 1),
                "label clipped at {w}x{h}"
            );
        }
    }

    #[test]
    fn low_critical_and_offline_look_different_from_normal() {
        for light in [false, true] {
            let palettes = [
                IconTone::Normal,
                IconTone::Low,
                IconTone::Critical,
                IconTone::Full,
                IconTone::Muted,
            ]
            .map(|tone| palette(tone, light).0);
            for (i, a) in palettes.iter().enumerate() {
                assert!(palettes[i + 1..].iter().all(|b| a != b));
            }
        }
    }

    #[test]
    fn does_not_leak_gdi_or_user_handles_across_repeated_renders() {
        let render_all = |level: u8| {
            render(&status(level, ChargeState::Discharging), false);
            render(&status(level, ChargeState::Charging), true);
            drop(render_transparent_icon().expect("spacer icon"));
        };
        render_all(40);

        let proc = unsafe { GetCurrentProcess() };
        let count = |kind| unsafe { GetGuiResources(proc, kind) };
        let (gdi, user) = (count(GR_GDIOBJECTS), count(GR_USEROBJECTS));
        for level in 1..=100 {
            render_all(level);
        }
        assert!(count(GR_GDIOBJECTS) <= gdi + 8, "GDI handles leaked");
        assert!(count(GR_USEROBJECTS) <= user + 8, "USER handles leaked");
    }
}
