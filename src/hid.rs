use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    GUID_DEVINTERFACE_HID, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
    HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

use crate::protocol::{
    ConnectionMode, HeadsetStatus, REPORT_LEN, USAGE_BATTERY, USAGE_PAGE_BATTERY, VID_ATK,
    build_battery_query, is_headset_path, mode_for_pid, parse_battery_response,
};

const IO_TIMEOUT_MS: u32 = 1000;

#[derive(Debug, Clone)]
pub struct ProbeSnapshot {
    pub mode: ConnectionMode,
    pub raw_bytes: Option<[u8; REPORT_LEN]>,
    pub status: HeadsetStatus,
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct DevInfoGuard(HDEVINFO);

impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

struct PreparsedGuard(PHIDP_PREPARSED_DATA);

impl Drop for PreparsedGuard {
    fn drop(&mut self) {
        unsafe {
            HidD_FreePreparsedData(self.0);
        }
    }
}

struct CandidateDevice {
    mode: ConnectionMode,
    path_wide: Vec<u16>,
    in_len: usize,
    out_len: usize,
}

/// Battery reader that remembers the headset's device paths between polls, so a normal poll
/// opens one known device instead of enumerating every HID interface on the system.
#[derive(Default)]
pub struct HeadsetReader {
    candidates: Vec<CandidateDevice>,
}

impl HeadsetReader {
    pub fn query(&mut self, rescan: bool) -> HeadsetStatus {
        if rescan || self.candidates.is_empty() {
            self.candidates = enumerate_candidates();
        }
        let mut unanswered = false;
        let status = query_ordered_candidates(&self.candidates, |candidate| {
            let snapshot = probe_candidate(candidate);
            unanswered |= snapshot.raw_bytes.is_none();
            snapshot.status
        });
        // A powered-off headset still gets an answer from its dongle. Silence means the remembered
        // path may be stale, so look the device up again next time.
        if unanswered && !matches!(status, HeadsetStatus::Connected(_)) {
            self.candidates.clear();
        }
        status
    }
}

pub fn probe_all_interfaces() -> Vec<ProbeSnapshot> {
    enumerate_candidates().iter().map(probe_candidate).collect()
}

/// Lists the headset's battery interfaces, wired first.
fn enumerate_candidates() -> Vec<CandidateDevice> {
    let mut out = Vec::new();
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_HID,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if dev_info == 0 || dev_info == INVALID_HANDLE_VALUE as isize {
            return out;
        }
        let _guard = DevInfoGuard(dev_info);

        let mut index = 0u32;
        loop {
            let mut iface_data: SP_DEVICE_INTERFACE_DATA = zeroed();
            iface_data.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;

            if SetupDiEnumDeviceInterfaces(
                dev_info,
                null(),
                &GUID_DEVINTERFACE_HID,
                index,
                &mut iface_data,
            ) == 0
            {
                break;
            }
            index += 1;

            let Some(path_wide) = get_interface_path(dev_info, &mut iface_data) else {
                continue;
            };

            if !is_headset_path(&String::from_utf16_lossy(&path_wide)) {
                continue;
            }

            let Some(meta_handle) = OwnedHandle::new(CreateFileW(
                path_wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )) else {
                continue;
            };

            let mut attrs: HIDD_ATTRIBUTES = zeroed();
            attrs.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
            if HidD_GetAttributes(meta_handle.0, &mut attrs) == 0 || attrs.VendorID != VID_ATK {
                continue;
            }

            let Some(mode) = mode_for_pid(attrs.ProductID) else {
                continue;
            };

            let mut preparsed: PHIDP_PREPARSED_DATA = 0;
            if HidD_GetPreparsedData(meta_handle.0, &mut preparsed) == 0 || preparsed == 0 {
                continue;
            }
            let _pp_guard = PreparsedGuard(preparsed);

            let mut caps: HIDP_CAPS = zeroed();
            if HidP_GetCaps(preparsed, &mut caps) != HIDP_STATUS_SUCCESS {
                continue;
            }

            if caps.UsagePage == USAGE_PAGE_BATTERY
                && caps.Usage == USAGE_BATTERY
                && usize::from(caps.InputReportByteLength) >= REPORT_LEN
                && usize::from(caps.OutputReportByteLength) >= REPORT_LEN
            {
                out.push(CandidateDevice {
                    mode,
                    path_wide,
                    in_len: usize::from(caps.InputReportByteLength),
                    out_len: usize::from(caps.OutputReportByteLength),
                });
            }
        }
    }
    out.sort_by_key(|c| c.mode);
    out
}

unsafe fn get_interface_path(
    dev_info: HDEVINFO,
    iface_data: &mut SP_DEVICE_INTERFACE_DATA,
) -> Option<Vec<u16>> {
    let mut required_bytes = 0u32;
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            iface_data,
            null_mut(),
            0,
            &mut required_bytes,
            null_mut(),
        );
    }
    if required_bytes < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
        return None;
    }

    let word_len = (required_bytes as usize).div_ceil(size_of::<u32>()) + 1;
    let mut raw_words = vec![0u32; word_len];
    let detail_ptr = raw_words
        .as_mut_ptr()
        .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    unsafe {
        (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            iface_data,
            detail_ptr,
            required_bytes,
            &mut required_bytes,
            null_mut(),
        ) == 0
        {
            return None;
        }
    }
    extract_detail_device_path(&raw_words, required_bytes as usize)
}

fn probe_candidate(candidate: &CandidateDevice) -> ProbeSnapshot {
    unsafe {
        let Some(handle) = OwnedHandle::new(CreateFileW(
            candidate.path_wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )) else {
            return ProbeSnapshot {
                mode: candidate.mode,
                raw_bytes: None,
                status: HeadsetStatus::Offline(candidate.mode),
            };
        };

        let Some(read_event) = OwnedHandle::new(CreateEventW(null(), 1, 0, null())) else {
            return ProbeSnapshot {
                mode: candidate.mode,
                raw_bytes: None,
                status: HeadsetStatus::Offline(candidate.mode),
            };
        };
        let Some(write_event) = OwnedHandle::new(CreateEventW(null(), 1, 0, null())) else {
            return ProbeSnapshot {
                mode: candidate.mode,
                raw_bytes: None,
                status: HeadsetStatus::Offline(candidate.mode),
            };
        };

        // Arm the first overlapped read BEFORE writing the query so fast USB replies are never missed.
        let mut in_buf = vec![0u8; candidate.in_len];
        let mut read_ov: OVERLAPPED = zeroed();
        read_ov.hEvent = read_event.0;
        let mut read_transferred = 0u32;
        let read_immediate = ReadFile(
            handle.0,
            in_buf.as_mut_ptr(),
            in_buf.len() as u32,
            &mut read_transferred,
            &mut read_ov,
        ) != 0;
        let read_err = if read_immediate { 0 } else { GetLastError() };
        let mut read_pending = !read_immediate && read_err == ERROR_IO_PENDING;

        let query = build_battery_query();
        let mut out_buf = vec![0u8; candidate.out_len];
        out_buf[..REPORT_LEN].copy_from_slice(&query);

        let mut write_ov: OVERLAPPED = zeroed();
        write_ov.hEvent = write_event.0;
        let mut written = 0u32;
        let mut write_ok = WriteFile(
            handle.0,
            out_buf.as_ptr(),
            out_buf.len() as u32,
            &mut written,
            &mut write_ov,
        ) != 0;

        if !write_ok && GetLastError() == ERROR_IO_PENDING {
            if WaitForSingleObject(write_event.0, IO_TIMEOUT_MS) == WAIT_OBJECT_0 {
                write_ok = GetOverlappedResult(handle.0, &write_ov, &mut written, 0) != 0;
            } else {
                CancelIo(handle.0);
                let _ = GetOverlappedResult(handle.0, &write_ov, &mut written, 1);
                if read_pending {
                    let _ = GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 1);
                }
                return ProbeSnapshot {
                    mode: candidate.mode,
                    raw_bytes: None,
                    status: HeadsetStatus::Offline(candidate.mode),
                };
            }
        }

        if !write_ok {
            if read_pending {
                CancelIo(handle.0);
                let _ = GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 1);
            }
            return ProbeSnapshot {
                mode: candidate.mode,
                raw_bytes: None,
                status: HeadsetStatus::Offline(candidate.mode),
            };
        }

        let deadline = Instant::now() + Duration::from_millis(u64::from(IO_TIMEOUT_MS));
        let mut first_attempt = true;

        for _ in 0..4 {
            let got_report = if first_attempt {
                first_attempt = false;
                if read_immediate {
                    true
                } else if read_pending {
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u32;
                    if WaitForSingleObject(read_event.0, remaining.max(1)) == WAIT_OBJECT_0 {
                        read_pending = false;
                        GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 0) != 0
                    } else {
                        CancelIo(handle.0);
                        let _ = GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 1);
                        return ProbeSnapshot {
                            mode: candidate.mode,
                            raw_bytes: None,
                            status: HeadsetStatus::Offline(candidate.mode),
                        };
                    }
                } else {
                    false
                }
            } else {
                ResetEvent(read_event.0);
                in_buf.fill(0);
                read_ov = zeroed();
                read_ov.hEvent = read_event.0;
                read_transferred = 0;
                let ok_now = ReadFile(
                    handle.0,
                    in_buf.as_mut_ptr(),
                    in_buf.len() as u32,
                    &mut read_transferred,
                    &mut read_ov,
                ) != 0;
                if ok_now {
                    true
                } else if GetLastError() == ERROR_IO_PENDING {
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u32;
                    if WaitForSingleObject(read_event.0, remaining.max(1)) == WAIT_OBJECT_0 {
                        GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 0) != 0
                    } else {
                        CancelIo(handle.0);
                        let _ = GetOverlappedResult(handle.0, &read_ov, &mut read_transferred, 1);
                        return ProbeSnapshot {
                            mode: candidate.mode,
                            raw_bytes: None,
                            status: HeadsetStatus::Offline(candidate.mode),
                        };
                    }
                } else {
                    false
                }
            };

            if !got_report {
                break;
            }

            let slice = &in_buf[..(read_transferred as usize).min(in_buf.len())];
            if let Some(status) = parse_battery_response(slice, candidate.mode) {
                let mut raw = [0u8; REPORT_LEN];
                let copy_len = slice.len().min(REPORT_LEN);
                raw[..copy_len].copy_from_slice(&slice[..copy_len]);
                return ProbeSnapshot {
                    mode: candidate.mode,
                    raw_bytes: Some(raw),
                    status,
                };
            }
        }

        ProbeSnapshot {
            mode: candidate.mode,
            raw_bytes: None,
            status: HeadsetStatus::Offline(candidate.mode),
        }
    }
}

fn extract_detail_device_path(raw_words: &[u32], required_bytes: usize) -> Option<Vec<u16>> {
    let path_offset = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
    let total_bytes = std::mem::size_of_val(raw_words);
    let usable_bytes = required_bytes.min(total_bytes);
    if usable_bytes < path_offset + size_of::<u16>() {
        return None;
    }

    let max_units = (usable_bytes - path_offset) / size_of::<u16>();
    unsafe {
        let path_ptr = raw_words
            .as_ptr()
            .cast::<u8>()
            .add(path_offset)
            .cast::<u16>();
        let units = std::slice::from_raw_parts(path_ptr, max_units);
        let nul_pos = units.iter().position(|&c| c == 0)?;
        Some(units[..=nul_pos].to_vec())
    }
}

pub fn query_ordered_candidates<T, F>(candidates: &[T], mut probe: F) -> HeadsetStatus
where
    F: FnMut(&T) -> HeadsetStatus,
{
    let mut first_offline: Option<ConnectionMode> = None;
    for candidate in candidates {
        match probe(candidate) {
            HeadsetStatus::Connected(reading) => return HeadsetStatus::Connected(reading),
            HeadsetStatus::Offline(mode) => {
                if first_offline.is_none() {
                    first_offline = Some(mode);
                }
            }
            HeadsetStatus::Disconnected => {}
        }
    }
    first_offline
        .map(HeadsetStatus::Offline)
        .unwrap_or(HeadsetStatus::Disconnected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BatteryReading, ChargeState};

    #[test]
    fn extracts_utf16_device_path_from_aligned_u32_detail_buffer_with_bounds() {
        let mut words = vec![0u32; 16];
        words[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

        let sample = "\\\\?\\hid#vid_373b&pid_1262";
        let path_offset_bytes = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
        unsafe {
            let dst = words
                .as_mut_ptr()
                .cast::<u8>()
                .add(path_offset_bytes)
                .cast::<u16>();
            for (i, ch) in sample.encode_utf16().enumerate() {
                *dst.add(i) = ch;
            }
            *dst.add(sample.encode_utf16().count()) = 0;
        }

        let required_bytes = path_offset_bytes + (sample.encode_utf16().count() + 1) * 2;
        let extracted =
            extract_detail_device_path(&words, required_bytes).expect("valid detail path");
        assert_eq!(*extracted.last().unwrap(), 0);
        assert_eq!(
            String::from_utf16_lossy(&extracted[..extracted.len() - 1]),
            sample
        );

        // Missing NUL terminator within required_bytes must return None rather than reading out of bounds.
        let mut unterminated = vec![0x0041_0041u32; 8];
        unterminated[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        assert_eq!(extract_detail_device_path(&unterminated, 16), None);
    }

    #[test]
    fn query_short_circuits_once_wired_returns_connected() {
        let candidates = [ConnectionMode::Wired, ConnectionMode::Dongle];
        let mut calls = 0usize;

        let res = query_ordered_candidates(&candidates, |&mode| {
            calls += 1;
            HeadsetStatus::Connected(BatteryReading {
                level: 65,
                state: ChargeState::Charging,
                mode,
                raw_state: 0x03,
            })
        });

        assert_eq!(calls, 1, "must not probe dongle after wired connected");
        assert!(matches!(
            res,
            HeadsetStatus::Connected(BatteryReading {
                mode: ConnectionMode::Wired,
                ..
            })
        ));

        // When wired is Offline, must fall through and probe Dongle.
        let mut fallback_calls = 0usize;
        let res2 = query_ordered_candidates(&candidates, |&mode| {
            fallback_calls += 1;
            if mode == ConnectionMode::Wired {
                HeadsetStatus::Offline(ConnectionMode::Wired)
            } else {
                HeadsetStatus::Connected(BatteryReading {
                    level: 40,
                    state: ChargeState::Discharging,
                    mode: ConnectionMode::Dongle,
                    raw_state: 0x02,
                })
            }
        });
        assert_eq!(fallback_calls, 2);
        assert!(matches!(
            res2,
            HeadsetStatus::Connected(BatteryReading {
                mode: ConnectionMode::Dongle,
                ..
            })
        ));
    }
}
