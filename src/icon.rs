use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP, HGDIOBJ,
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

struct Palette {
    text: (u8, u8, u8),
    arch: (u8, u8, u8, u8),
}

fn palette(tone: IconTone, light_taskbar: bool) -> Palette {
    match tone {
        IconTone::Normal => {
            if light_taskbar {
                Palette {
                    text: (0x1F, 0x23, 0x28),
                    arch: (0x3C, 0x44, 0x4E, 195),
                }
            } else {
                Palette {
                    text: (0xFF, 0xFF, 0xFF),
                    arch: (0xC8, 0xD0, 0xDC, 195),
                }
            }
        }
        IconTone::Charging => {
            if light_taskbar {
                Palette {
                    text: (0x0F, 0x7B, 0x0F),
                    arch: (0x0F, 0x7B, 0x0F, 210),
                }
            } else {
                Palette {
                    text: (0x6C, 0xCB, 0x5F),
                    arch: (0x6C, 0xCB, 0x5F, 210),
                }
            }
        }
        IconTone::Low => Palette {
            text: (0xF5, 0x9E, 0x0B),
            arch: (0xF5, 0x9E, 0x0B, 210),
        },
        IconTone::Critical => Palette {
            text: (0xEF, 0x44, 0x44),
            arch: (0xEF, 0x44, 0x44, 210),
        },
        IconTone::Muted => Palette {
            text: (0x8B, 0x94, 0x9E),
            arch: (0x8B, 0x94, 0x9E, 165),
        },
    }
}

// Crisp 1px-stroke Windows 11 headphone headband + side earcups across top 7 rows of a 16x16 grid.
const HEADSET_ARCH_16: [&[u8; 16]; 7] = [
    b"....########....",
    b"..##........##..",
    b".#............#.",
    b"##............##",
    b"##............##",
    b"##............##",
    b".#............#.",
];

struct Glyph {
    width: usize,
    rows: [&'static [u8]; 7],
}

fn glyph_regular(ch: char) -> Glyph {
    match ch {
        '0' => Glyph {
            width: 4,
            rows: [b".##.", b"#..#", b"#..#", b"#..#", b"#..#", b"#..#", b".##."],
        },
        '1' => Glyph {
            width: 3,
            rows: [b".#.", b"##.", b".#.", b".#.", b".#.", b".#.", b"###"],
        },
        '2' => Glyph {
            width: 4,
            rows: [b".##.", b"#..#", b"...#", b"..#.", b".#..", b"#...", b"####"],
        },
        '3' => Glyph {
            width: 4,
            rows: [b"###.", b"...#", b"...#", b".##.", b"...#", b"...#", b"###."],
        },
        '4' => Glyph {
            width: 4,
            rows: [b"#..#", b"#..#", b"#..#", b"####", b"...#", b"...#", b"...#"],
        },
        '5' => Glyph {
            width: 4,
            rows: [b"####", b"#...", b"###.", b"...#", b"...#", b"#..#", b".##."],
        },
        '6' => Glyph {
            width: 4,
            rows: [b".##.", b"#...", b"###.", b"#..#", b"#..#", b"#..#", b".##."],
        },
        '7' => Glyph {
            width: 4,
            rows: [b"####", b"...#", b"..#.", b"..#.", b".#..", b".#..", b".#.."],
        },
        '8' => Glyph {
            width: 4,
            rows: [b".##.", b"#..#", b"#..#", b".##.", b"#..#", b"#..#", b".##."],
        },
        '9' => Glyph {
            width: 4,
            rows: [b".##.", b"#..#", b"#..#", b".###", b"...#", b"...#", b".##."],
        },
        _ => Glyph {
            width: 3,
            rows: [b"...", b"...", b"...", b"###", b"...", b"...", b"..."],
        },
    }
}

fn glyph_compact(ch: char) -> Glyph {
    match ch {
        '1' => Glyph {
            width: 2,
            rows: [b".#", b"##", b".#", b".#", b".#", b".#", b"##"],
        },
        '0' => Glyph {
            width: 3,
            rows: [b".#.", b"#.#", b"#.#", b"#.#", b"#.#", b"#.#", b".#."],
        },
        other => glyph_regular(other),
    }
}

pub fn render_grid_16(spec: &IconSpec, light_taskbar: bool) -> [u32; 256] {
    let mut grid = [0u32; 256];
    let pal = palette(spec.tone, light_taskbar);
    let (tr, tg, tb) = pal.text;
    let (ar, ag, ab, aa) = pal.arch;
    let arch_px = premultiply_bgra(ar, ag, ab, aa);
    let digit_px = premultiply_bgra(tr, tg, tb, 255);

    for (y, row) in HEADSET_ARCH_16.iter().enumerate() {
        for (x, &cell) in row.iter().enumerate() {
            if cell == b'#' {
                grid[y * 16 + x] = arch_px;
            }
        }
    }

    let chars: Vec<char> = spec.text.chars().collect();
    let compact = chars.len() >= 3;
    let glyphs: Vec<Glyph> = chars
        .into_iter()
        .map(|c| if compact { glyph_compact(c) } else { glyph_regular(c) })
        .collect();

    let gap = 1usize;
    let total_w: usize = glyphs.iter().map(|g| g.width).sum::<usize>()
        + gap * glyphs.len().saturating_sub(1);
    let start_x = 16usize.saturating_sub(total_w) / 2;
    let start_y = if spec.charging_bar { 6 } else { 7 };

    let mut cx = start_x;
    for g in &glyphs {
        for (gy, row) in g.rows.iter().enumerate() {
            let py = start_y + gy;
            if py >= 16 {
                continue;
            }
            for (gx, &cell) in row.iter().enumerate() {
                let px = cx + gx;
                if cell == b'#' && px < 16 {
                    grid[py * 16 + px] = digit_px;
                }
            }
        }
        cx += g.width + gap;
    }

    if spec.charging_bar {
        let bar_top = premultiply_bgra(tr, tg, tb, 255);
        let bar_bot = premultiply_bgra(tr, tg, tb, 160);
        for x in 3..13 {
            grid[14 * 16 + x] = bar_top;
            grid[15 * 16 + x] = bar_bot;
        }
    }

    grid
}

fn blit_grid_16_scaled(src: &[u32; 256], dst: &mut [u32], width: usize, height: usize) {
    if width == 16 && height == 16 {
        dst.copy_from_slice(src);
        return;
    }
    for y in 0..height {
        let sy = (y * 16) / height;
        for x in 0..width {
            let sx = (x * 16) / width;
            dst[y * width + x] = src[sy * 16 + sx];
        }
    }
}

pub fn render_icon(spec: &IconSpec, light_taskbar: bool) -> Result<OwnedIcon, u32> {
    let grid = render_grid_16(spec, light_taskbar);

    unsafe {
        let width = GetSystemMetrics(SM_CXSMICON).max(16);
        let height = GetSystemMetrics(SM_CYSMICON).max(16);

        let mut bmi: BITMAPINFO = zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // Top-down 32-bit BGRA DIB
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

        let w = width as usize;
        let h = height as usize;
        {
            let pixels = std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), w * h);
            blit_grid_16_scaled(&grid, pixels, w, h);
        }

        let mask_stride_bytes = w.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_stride_bytes * h];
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
    fn renders_headphone_arch_digits_and_charging_bar_on_16x16_grid() {
        let dark_40 = render_grid_16(
            &IconSpec {
                text: "40".to_string(),
                tone: IconTone::Normal,
                charging_bar: false,
            },
            false,
        );
        assert_ne!(dark_40[4], 0, "top headband arch missing");
        assert_ne!(dark_40[3 * 16], 0, "left earcup missing");
        assert!(
            dark_40[7 * 16..14 * 16].contains(&0xFFFF_FFFF),
            "pure white digits expected on dark taskbar"
        );
        assert_eq!(dark_40[14 * 16 + 8], 0);

        let light_40 = render_grid_16(
            &IconSpec {
                text: "40".to_string(),
                tone: IconTone::Normal,
                charging_bar: false,
            },
            true,
        );
        assert!(
            light_40[7 * 16..14 * 16].contains(&0xFF1F_2328),
            "dark charcoal digits expected on light taskbar"
        );

        let charging_100 = render_grid_16(
            &IconSpec {
                text: "100".to_string(),
                tone: IconTone::Charging,
                charging_bar: true,
            },
            false,
        );
        assert_ne!(charging_100[14 * 16 + 8], 0, "charging bar missing");
        assert!(
            charging_100[6 * 16..13 * 16]
                .iter()
                .any(|&p| (p >> 24) == 0xFF)
        );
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
