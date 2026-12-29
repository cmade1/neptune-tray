use std::mem::size_of;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW,
};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run\0";
const RUN_VALUE_NAME: &str = "NeptuneTray\0";

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

pub fn format_run_command(exe_path: &Path) -> String {
    format!("\"{}\"", exe_path.to_string_lossy())
}

pub fn matches_run_command(reg_value: &str, exe_path: &Path) -> bool {
    let normalized_reg = reg_value.trim().trim_matches('"');
    let exe_str = exe_path.to_string_lossy();
    normalized_reg.eq_ignore_ascii_case(&exe_str)
}

pub fn is_enabled() -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };

    let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().collect();
    let value_w: Vec<u16> = RUN_VALUE_NAME.encode_utf16().collect();

    let mut byte_len = 0u32;
    let query_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut byte_len,
        )
    };
    if query_status != 0 || byte_len < 2 {
        return false;
    }

    let mut wide_buf = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
    let read_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            wide_buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    if read_status != 0 {
        return false;
    }

    let end = wide_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(wide_buf.len());
    let reg_str = String::from_utf16_lossy(&wide_buf[..end]);
    matches_run_command(&reg_str, &exe_path)
}

pub fn set_enabled(enable: bool) -> Result<(), u32> {
    let subkey_w: Vec<u16> = RUN_SUBKEY.encode_utf16().collect();
    let value_w: Vec<u16> = RUN_VALUE_NAME.encode_utf16().collect();

    let mut hkey: HKEY = null_mut();
    // Opens the key, or creates it on a fresh profile that has none yet.
    let open_status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null_mut(),
            &mut hkey,
            null_mut(),
        )
    };
    if open_status != 0 {
        return Err(open_status);
    }
    let _guard = RegKeyGuard(hkey);

    if enable {
        let exe_path = std::env::current_exe().map_err(|_| 1u32)?;
        let cmd = format_run_command(&exe_path);
        let mut cmd_wide: Vec<u16> = cmd.encode_utf16().collect();
        cmd_wide.push(0);
        let byte_size = (cmd_wide.len() * size_of::<u16>()) as u32;

        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                value_w.as_ptr(),
                0,
                REG_SZ,
                cmd_wide.as_ptr().cast(),
                byte_size,
            )
        };
        if set_status != 0 {
            return Err(set_status);
        }
    } else {
        let del_status = unsafe { RegDeleteValueW(hkey, value_w.as_ptr()) };
        if del_status != 0 && del_status != ERROR_FILE_NOT_FOUND {
            return Err(del_status);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn formats_quoted_executable_path_and_matches_case_insensitively() {
        let exe = PathBuf::from(r"C:\Users\John Doe\Apps\neptune-tray.exe");
        let formatted = format_run_command(&exe);
        assert_eq!(formatted, r#""C:\Users\John Doe\Apps\neptune-tray.exe""#);

        assert!(matches_run_command(
            r#""c:\users\john doe\apps\neptune-tray.exe""#,
            &exe
        ));
        assert!(matches_run_command(
            r"C:\Users\John Doe\Apps\neptune-tray.exe",
            &exe
        ));
        assert!(!matches_run_command(r#""C:\Other\neptune-tray.exe""#, &exe));
    }
}
