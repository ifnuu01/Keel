#![allow(
    unsafe_code,
    reason = "Win32 Process/IPHelper/NtQueryInformationProcess FFI requires unsafe calls"
)]

use crate::contracts::{KeelError, KeelResult, RadarSource};
use crate::radar::analyzer::{RawProcess, RawSocket};

/// Result of a single on-demand Windows host probe.
#[derive(Debug, Clone, Default)]
pub struct WinProbeResult {
    pub sockets: Vec<RawSocket>,
    pub processes: Vec<RawProcess>,
}

/// Process names that must never be terminated by Dev Radar.
pub fn is_protected_system_name(name: &str) -> bool {
    let lower = normalize_exe_name(name);
    matches!(
        lower.as_str(),
        "" | "system"
            | "system idle process"
            | "system (protected)"
            | "registry"
            | "memory compression"
            | "smss.exe"
            | "csrss.exe"
            | "wininit.exe"
            | "winlogon.exe"
            | "services.exe"
            | "lsass.exe"
            | "svchost.exe"
            | "dwm.exe"
            | "ntoskrnl.exe"
    )
}

/// Extract the lowercase executable filename from either a full path or bare filename.
pub fn normalize_exe_name(path_or_name: &str) -> String {
    let trimmed = path_or_name.trim();
    let base = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    base.to_ascii_lowercase()
}

/// Safeguard #11: Verify `(pid, process_start_time, exe_name)` matches before termination.
pub fn verify_process_identity(
    pid: u32,
    expected_start_time: Option<u64>,
    expected_exe_name: &str,
    actual_start_time: Option<u64>,
    actual_exe_name: &str,
) -> KeelResult<()> {
    if pid == 0 || pid == 4 || is_protected_system_name(actual_exe_name) {
        return Err(KeelError::with_detail(
            "PROTECTED_PROCESS",
            format!("PID {pid} is a protected system process and cannot be terminated."),
            actual_exe_name.to_string(),
        ));
    }

    if let Some(expected_ts) = expected_start_time {
        match actual_start_time {
            Some(actual_ts) if actual_ts == expected_ts => {}
            Some(actual_ts) => {
                return Err(KeelError::with_detail(
                    "PROCESS_CHANGED",
                    format!(
                        "Process PID {pid} was reused since the last scan; termination aborted."
                    ),
                    format!("expected start_time={expected_ts}, actual start_time={actual_ts}"),
                ));
            }
            None => {
                return Err(KeelError::with_detail(
                    "PROCESS_CHANGED",
                    format!(
                        "Could not re-verify creation timestamp for PID {pid}; termination aborted."
                    ),
                    format!("expected start_time={expected_ts}"),
                ));
            }
        }
    }

    let expected_norm = normalize_exe_name(expected_exe_name);
    let actual_norm = normalize_exe_name(actual_exe_name);
    if !expected_norm.is_empty() && !actual_norm.is_empty() && expected_norm != actual_norm {
        return Err(KeelError::with_detail(
            "PROCESS_CHANGED",
            format!(
                "Process PID {pid} executable changed since the last scan; termination aborted."
            ),
            format!("expected={expected_norm}, actual={actual_norm}"),
        ));
    }

    Ok(())
}

/// Convert Win32 network-byte-order `dwLocalPort` (stored in low 16 bits) to host `u16`.
pub fn decode_win32_port(raw_port: u32) -> u16 {
    u16::from_be((raw_port & 0xFFFF) as u16)
}

#[repr(C)]
#[derive(Copy, Clone)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// Safely decode a `UNICODE_STRING` returned by `NtQueryInformationProcess(ProcessCommandLineInformation)`
/// where `buffer` points inside the caller-owned `[buf_ptr, buf_ptr + buf_len)` allocation.
///
/// # Safety
/// `buf_ptr` must be valid for reads of `buf_len` bytes when non-null.
pub(crate) unsafe fn decode_unicode_string_bytes(
    buf_ptr: *const u8,
    buf_len: usize,
) -> Option<String> {
    if buf_ptr.is_null() || buf_len < std::mem::size_of::<UnicodeString>() {
        return None;
    }

    let us = unsafe { std::ptr::read_unaligned(buf_ptr.cast::<UnicodeString>()) };
    if us.length == 0 || us.length % 2 != 0 || us.buffer.is_null() {
        return None;
    }

    let buf_start = buf_ptr as usize;
    let buf_end = buf_start.checked_add(buf_len)?;
    let str_start = us.buffer as usize;
    let byte_len = us.length as usize;
    let str_end = str_start.checked_add(byte_len)?;

    if str_start < buf_start || str_end > buf_end {
        return None;
    }
    if !str_start.is_multiple_of(std::mem::align_of::<u16>()) {
        return None;
    }

    let slice = unsafe { std::slice::from_raw_parts(us.buffer, byte_len / 2) };
    let decoded = String::from_utf16_lossy(slice);
    let trimmed = decoded.trim_matches('\0').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(windows)]
mod platform {
    use super::{
        decode_unicode_string_bytes, decode_win32_port, is_protected_system_name,
        verify_process_identity, KeelError, KeelResult, RadarSource, RawProcess, RawSocket,
        WinProbeResult,
    };
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER,
        ERROR_INVALID_PARAMETER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn new(handle: HANDLE) -> Option<Self> {
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn utf16_nul_to_string(slice: &[u16]) -> String {
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..len])
    }

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
    }

    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023u32 as i32;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;
    const MAX_CMDLINE_BUF_BYTES: usize = 1024 * 1024;

    type NtQueryInformationProcessFn = unsafe extern "system" fn(
        process_handle: HANDLE,
        process_information_class: u32,
        process_information: *mut c_void,
        process_information_length: u32,
        return_length: *mut u32,
    ) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    }

    static NT_QUERY_INFORMATION_PROCESS: OnceLock<Option<NtQueryInformationProcessFn>> =
        OnceLock::new();

    fn load_nt_query_information_process() -> Option<NtQueryInformationProcessFn> {
        *NT_QUERY_INFORMATION_PROCESS.get_or_init(|| unsafe {
            const NTDLL_W: &[u16] = &[
                b'n' as u16,
                b't' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            let hmod = GetModuleHandleW(NTDLL_W.as_ptr());
            if hmod.is_null() {
                return None;
            }
            let proc_addr =
                GetProcAddress(hmod, c"NtQueryInformationProcess".as_ptr().cast::<u8>());
            if proc_addr.is_null() {
                return None;
            }
            Some(std::mem::transmute::<
                *mut c_void,
                NtQueryInformationProcessFn,
            >(proc_addr))
        })
    }

    /// Retrieve the full command line for `handle` via `NtQueryInformationProcess(ProcessCommandLineInformation)`
    /// using only `PROCESS_QUERY_LIMITED_INFORMATION`.
    fn query_process_command_line(handle: HANDLE) -> Option<String> {
        let nt_query = load_nt_query_information_process()?;
        let mut buf: Vec<u64> = vec![0u64; 512]; // 4096 bytes, 8-byte aligned for UNICODE_STRING
        let mut return_len: u32 = 0;

        for attempt in 0..2 {
            let buf_bytes = buf.len() * size_of::<u64>();
            let status = unsafe {
                nt_query(
                    handle,
                    PROCESS_COMMAND_LINE_INFORMATION,
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf_bytes as u32,
                    &raw mut return_len,
                )
            };

            if status >= 0 {
                return unsafe {
                    decode_unicode_string_bytes(buf.as_ptr().cast::<u8>(), buf_bytes)
                };
            }

            let needs_resize = matches!(
                status,
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
            );
            if attempt == 0 && needs_resize && (return_len as usize) > buf_bytes {
                let target_bytes = (return_len as usize).min(MAX_CMDLINE_BUF_BYTES);
                let needed_u64 = (target_bytes + size_of::<u64>() - 1) / size_of::<u64>();
                if needed_u64 > buf.len() {
                    buf.resize(needed_u64, 0);
                    continue;
                }
            }
            break;
        }

        None
    }

    fn query_process_details(handle: HANDLE) -> (Option<u64>, f64, Option<String>) {
        let mut creation: FILETIME = unsafe { zeroed() };
        let mut exit: FILETIME = unsafe { zeroed() };
        let mut kernel: FILETIME = unsafe { zeroed() };
        let mut user: FILETIME = unsafe { zeroed() };

        let start_time = unsafe {
            if GetProcessTimes(
                handle,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            ) != 0
            {
                Some(filetime_to_u64(creation))
            } else {
                None
            }
        };

        let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
        pmc.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let memory_mb = unsafe {
            if K32GetProcessMemoryInfo(handle, &raw mut pmc, pmc.cb) != 0 {
                (pmc.WorkingSetSize as f64) / (1024.0 * 1024.0)
            } else {
                0.0
            }
        };

        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let full_path = unsafe {
            if QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) != 0 && len > 0
            {
                let slice_len = (len as usize).min(buf.len());
                Some(String::from_utf16_lossy(&buf[..slice_len]))
            } else {
                None
            }
        };

        (start_time, memory_mb, full_path)
    }

    #[allow(
        clippy::cast_ptr_alignment,
        reason = "followed immediately by read_unaligned on raw GetExtendedTcpTable byte buffer"
    )]
    fn enumerate_tcp_v4_listeners() -> Vec<RawSocket> {
        let mut size: u32 = 0;
        let mut buffer: Vec<u8> = Vec::new();

        for _ in 0..3 {
            let ptr = if buffer.is_empty() {
                std::ptr::null_mut()
            } else {
                buffer.as_mut_ptr().cast::<c_void>()
            };

            let status = unsafe {
                GetExtendedTcpTable(
                    ptr,
                    &raw mut size,
                    0,
                    u32::from(AF_INET),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };

            if status == ERROR_INSUFFICIENT_BUFFER {
                if size == 0 {
                    return Vec::new();
                }
                buffer.resize(size as usize, 0);
                continue;
            }

            if status != NO_ERROR || buffer.len() < size_of::<MIB_TCPTABLE_OWNER_PID>() {
                return Vec::new();
            }

            let table_ptr = buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
            let count =
                unsafe { std::ptr::addr_of!((*table_ptr).dwNumEntries).read_unaligned() } as usize;
            let rows_offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
            let row_size = size_of::<MIB_TCPROW_OWNER_PID>();
            let max_rows = buffer.len().saturating_sub(rows_offset) / row_size;
            let safe_count = count.min(max_rows);

            let mut sockets = Vec::with_capacity(safe_count);
            for i in 0..safe_count {
                let row_ptr = unsafe {
                    buffer
                        .as_ptr()
                        .add(rows_offset + i * row_size)
                        .cast::<MIB_TCPROW_OWNER_PID>()
                };
                let row = unsafe { std::ptr::read_unaligned(row_ptr) };
                let addr = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes());
                let port = decode_win32_port(row.dwLocalPort);
                if port == 0 {
                    continue;
                }
                sockets.push(RawSocket {
                    pid: row.dwOwningPid,
                    local_address: addr.to_string(),
                    local_port: port,
                    protocol: String::from("tcp"),
                    source: RadarSource::Host,
                });
            }
            return sockets;
        }

        Vec::new()
    }

    #[allow(
        clippy::cast_ptr_alignment,
        reason = "followed immediately by read_unaligned on raw GetExtendedTcpTable byte buffer"
    )]
    fn enumerate_tcp_v6_listeners() -> Vec<RawSocket> {
        let mut size: u32 = 0;
        let mut buffer: Vec<u8> = Vec::new();

        for _ in 0..3 {
            let ptr = if buffer.is_empty() {
                std::ptr::null_mut()
            } else {
                buffer.as_mut_ptr().cast::<c_void>()
            };

            let status = unsafe {
                GetExtendedTcpTable(
                    ptr,
                    &raw mut size,
                    0,
                    u32::from(AF_INET6),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };

            if status == ERROR_INSUFFICIENT_BUFFER {
                if size == 0 {
                    return Vec::new();
                }
                buffer.resize(size as usize, 0);
                continue;
            }

            if status != NO_ERROR || buffer.len() < size_of::<MIB_TCP6TABLE_OWNER_PID>() {
                return Vec::new();
            }

            let table_ptr = buffer.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>();
            let count =
                unsafe { std::ptr::addr_of!((*table_ptr).dwNumEntries).read_unaligned() } as usize;
            let rows_offset = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
            let row_size = size_of::<MIB_TCP6ROW_OWNER_PID>();
            let max_rows = buffer.len().saturating_sub(rows_offset) / row_size;
            let safe_count = count.min(max_rows);

            let mut sockets = Vec::with_capacity(safe_count);
            for i in 0..safe_count {
                let row_ptr = unsafe {
                    buffer
                        .as_ptr()
                        .add(rows_offset + i * row_size)
                        .cast::<MIB_TCP6ROW_OWNER_PID>()
                };
                let row = unsafe { std::ptr::read_unaligned(row_ptr) };
                let addr = Ipv6Addr::from(row.ucLocalAddr);
                let port = decode_win32_port(row.dwLocalPort);
                if port == 0 {
                    continue;
                }
                sockets.push(RawSocket {
                    pid: row.dwOwningPid,
                    local_address: addr.to_string(),
                    local_port: port,
                    protocol: String::from("tcp6"),
                    source: RadarSource::Host,
                });
            }
            return sockets;
        }

        Vec::new()
    }

    fn enumerate_processes() -> Vec<RawProcess> {
        let snapshot_raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        let Some(snapshot) = OwnedHandle::new(snapshot_raw) else {
            return Vec::new();
        };

        let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;

        let mut results = Vec::new();
        let mut has_row = unsafe { Process32FirstW(snapshot.raw(), &raw mut entry) != 0 };

        while has_row {
            let pid = entry.th32ProcessID;
            let ppid = entry.th32ParentProcessID;
            let raw_exe = utf16_nul_to_string(&entry.szExeFile);

            let mut is_protected = pid == 0 || pid == 4 || is_protected_system_name(&raw_exe);
            let mut start_time = None;
            let mut memory_mb = 0.0;
            let mut full_path = None;
            let mut command_line = None;

            if pid != 0 && pid != 4 {
                let handle_raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
                if let Some(handle) = OwnedHandle::new(handle_raw) {
                    let (ts, mem, path) = query_process_details(handle.raw());
                    start_time = ts;
                    memory_mb = mem;
                    full_path = path;
                    command_line = query_process_command_line(handle.raw());
                } else {
                    // Access Denied on protected system processes (e.g. svchost/csrss/antivirus)
                    is_protected = true;
                }
            }

            let display_name =
                if pid == 0 || pid == 4 || (is_protected && raw_exe.trim().is_empty()) {
                    String::from("System (Protected)")
                } else {
                    raw_exe
                };

            let command = match command_line {
                Some(cmd) if !cmd.trim().is_empty() => cmd,
                _ => match full_path {
                    Some(path) if !path.trim().is_empty() => path,
                    _ if is_protected => String::from("System (Protected)"),
                    _ => display_name.clone(),
                },
            };

            results.push(RawProcess {
                pid,
                ppid,
                name: display_name,
                command,
                memory_mb,
                is_protected,
                process_start_time: start_time,
                source: RadarSource::Host,
            });

            has_row = unsafe { Process32NextW(snapshot.raw(), &raw mut entry) != 0 };
        }

        results
    }

    pub fn probe_host() -> WinProbeResult {
        let mut sockets = enumerate_tcp_v4_listeners();
        sockets.extend(enumerate_tcp_v6_listeners());
        let processes = enumerate_processes();

        // Missing or protected PIDs fall back cleanly inside radar::analyzer.
        WinProbeResult { sockets, processes }
    }

    pub fn terminate_host_process(
        pid: u32,
        expected_start_time: Option<u64>,
        expected_exe_name: &str,
    ) -> KeelResult<()> {
        if pid == 0 || pid == 4 || is_protected_system_name(expected_exe_name) {
            return Err(KeelError::with_detail(
                "PROTECTED_PROCESS",
                format!("PID {pid} is a protected system process and cannot be terminated."),
                expected_exe_name.to_string(),
            ));
        }

        let handle_raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                0,
                pid,
            )
        };

        let Some(handle) = OwnedHandle::new(handle_raw) else {
            let err_code = unsafe { GetLastError() };
            if err_code == ERROR_ACCESS_DENIED {
                return Err(KeelError::with_detail(
                    "ACCESS_DENIED",
                    format!("Access denied when terminating PID {pid}."),
                    "Process is protected or requires elevation.",
                ));
            }
            if err_code == ERROR_INVALID_PARAMETER {
                return Err(KeelError::new(
                    "PROCESS_NOT_FOUND",
                    format!("Process PID {pid} is no longer running."),
                ));
            }
            return Err(KeelError::with_detail(
                "PROCESS_OPEN_FAILED",
                format!("Failed to open PID {pid} for termination."),
                format!("Win32 error code {err_code}"),
            ));
        };

        let (actual_start_time, _mem, actual_path) = query_process_details(handle.raw());
        let actual_exe = actual_path.as_deref().unwrap_or("");

        verify_process_identity(
            pid,
            expected_start_time,
            expected_exe_name,
            actual_start_time,
            actual_exe,
        )?;

        let terminated = unsafe { TerminateProcess(handle.raw(), 1) };
        if terminated == 0 {
            let err_code = unsafe { GetLastError() };
            return Err(KeelError::with_detail(
                "PROCESS_TERMINATE_FAILED",
                format!("Failed to terminate PID {pid}."),
                format!("Win32 error code {err_code}"),
            ));
        }

        Ok(())
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub fn probe_host() -> WinProbeResult {
        WinProbeResult::default()
    }

    pub fn terminate_host_process(
        pid: u32,
        expected_start_time: Option<u64>,
        expected_exe_name: &str,
    ) -> KeelResult<()> {
        verify_process_identity(
            pid,
            expected_start_time,
            expected_exe_name,
            expected_start_time,
            expected_exe_name,
        )?;
        Err(KeelError::new(
            "UNSUPPORTED_PLATFORM",
            "Win32 process termination is only available on Windows.",
        ))
    }
}

/// Enumerate active TCP listening sockets and running processes on Windows without spawning `netstat.exe`.
pub fn probe_host() -> WinProbeResult {
    platform::probe_host()
}

/// Re-verify `(pid, process_start_time, exe_name)` and terminate a host process safely.
pub fn terminate_host_process(
    pid: u32,
    expected_start_time: Option<u64>,
    expected_exe_name: &str,
) -> KeelResult<()> {
    platform::terminate_host_process(pid, expected_start_time, expected_exe_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_win32_port_converts_network_byte_order() {
        // 5432 = 0x1538 -> network byte order in low 16 bits is 0x3815
        assert_eq!(decode_win32_port(0x0000_3815), 5432);
        // 5173 = 0x1435 -> network byte order in low 16 bits is 0x3514
        assert_eq!(decode_win32_port(0x0000_3514), 5173);
        // 80 = 0x0050 -> network byte order is 0x5000
        assert_eq!(decode_win32_port(0x0000_5000), 80);
    }

    #[test]
    fn verify_process_identity_blocks_pid_reuse_on_start_time_mismatch() {
        let result = verify_process_identity(
            4200,
            Some(133_500_000_000_000_000),
            "node.exe",
            Some(133_500_000_999_999_999),
            r"C:\Program Files\nodejs\node.exe",
        );
        match result {
            Err(err) => assert_eq!(err.code, "PROCESS_CHANGED"),
            Ok(()) => panic!("expected PROCESS_CHANGED error"),
        }
    }

    #[test]
    fn verify_process_identity_blocks_exe_name_mismatch() {
        let result = verify_process_identity(
            4200,
            Some(100),
            "node.exe",
            Some(100),
            r"C:\Windows\System32\notepad.exe",
        );
        match result {
            Err(err) => assert_eq!(err.code, "PROCESS_CHANGED"),
            Ok(()) => panic!("expected PROCESS_CHANGED error"),
        }
    }

    #[test]
    fn verify_process_identity_blocks_protected_system_pids() {
        let result = verify_process_identity(4, None, "System", None, "System");
        match result {
            Err(err) => assert_eq!(err.code, "PROTECTED_PROCESS"),
            Ok(()) => panic!("expected PROTECTED_PROCESS error"),
        }

        let svchost = verify_process_identity(
            812,
            Some(555),
            "svchost.exe",
            Some(555),
            r"C:\Windows\System32\svchost.exe",
        );
        match svchost {
            Err(err) => assert_eq!(err.code, "PROTECTED_PROCESS"),
            Ok(()) => panic!("expected PROTECTED_PROCESS error"),
        }
    }

    #[test]
    fn verify_process_identity_accepts_exact_match() {
        let result = verify_process_identity(
            9876,
            Some(133_500_000_000_000_000),
            "node.exe",
            Some(133_500_000_000_000_000),
            r"C:\Program Files\nodejs\NODE.EXE",
        );
        assert!(result.is_ok());
    }

    #[test]
    #[allow(
        clippy::cast_ptr_alignment,
        reason = "backing is 8-byte aligned Vec<u64>"
    )]
    fn decode_unicode_string_bytes_decodes_valid_in_buffer_utf16() {
        let sample = "node.exe chrome-devtools-mcp --headless";
        let utf16: Vec<u16> = sample.encode_utf16().collect();
        let header_u64s = std::mem::size_of::<UnicodeString>().div_ceil(8);
        let str_u64s = (utf16.len() * 2).div_ceil(8);
        let mut backing = vec![0u64; header_u64s + str_u64s];

        let str_ptr = unsafe {
            backing
                .as_ptr()
                .cast::<u8>()
                .add(header_u64s * 8)
                .cast::<u16>()
        };
        let dst = unsafe { std::slice::from_raw_parts_mut(str_ptr.cast_mut(), utf16.len()) };
        dst.copy_from_slice(&utf16);

        let us = UnicodeString {
            length: (utf16.len() * 2) as u16,
            maximum_length: (utf16.len() * 2) as u16,
            buffer: str_ptr,
        };
        unsafe {
            std::ptr::write_unaligned(backing.as_mut_ptr().cast::<UnicodeString>(), us);
            let decoded = decode_unicode_string_bytes(
                backing.as_ptr().cast::<u8>(),
                backing.len() * std::mem::size_of::<u64>(),
            );
            assert_eq!(decoded.as_deref(), Some(sample));
        }
    }

    #[test]
    #[allow(
        clippy::cast_ptr_alignment,
        reason = "backing is 8-byte aligned Vec<u64>"
    )]
    fn decode_unicode_string_bytes_rejects_out_of_bounds_and_invalid_lengths() {
        let mut backing = vec![0u64; 16];
        let buf_ptr = backing.as_ptr().cast::<u8>();
        let buf_len = backing.len() * std::mem::size_of::<u64>();

        // 1. Out-of-bounds pointer past end of buffer
        let oob_us = UnicodeString {
            length: 8,
            maximum_length: 8,
            buffer: unsafe { buf_ptr.add(buf_len + 16).cast::<u16>() },
        };
        unsafe {
            std::ptr::write_unaligned(backing.as_mut_ptr().cast::<UnicodeString>(), oob_us);
            assert_eq!(decode_unicode_string_bytes(buf_ptr, buf_len), None);
        }

        // 2. Odd byte length
        let odd_us = UnicodeString {
            length: 5,
            maximum_length: 6,
            buffer: unsafe { buf_ptr.add(16).cast::<u16>() },
        };
        unsafe {
            std::ptr::write_unaligned(backing.as_mut_ptr().cast::<UnicodeString>(), odd_us);
            assert_eq!(decode_unicode_string_bytes(buf_ptr, buf_len), None);
        }

        // 3. Zero length
        let zero_us = UnicodeString {
            length: 0,
            maximum_length: 0,
            buffer: unsafe { buf_ptr.add(16).cast::<u16>() },
        };
        unsafe {
            std::ptr::write_unaligned(backing.as_mut_ptr().cast::<UnicodeString>(), zero_us);
            assert_eq!(decode_unicode_string_bytes(buf_ptr, buf_len), None);
        }

        // 4. Buffer too small
        unsafe {
            assert_eq!(decode_unicode_string_bytes(buf_ptr, 4), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn probe_host_populates_real_command_line_for_current_process() {
        let current_pid = std::process::id();
        let probe = probe_host();
        let self_proc = probe
            .processes
            .iter()
            .find(|p| p.pid == current_pid)
            .expect("current test process should be enumerated by probe_host()");

        assert!(
            !self_proc.command.trim().is_empty(),
            "expected non-empty command line for current process"
        );
        let lower_cmd = self_proc.command.to_ascii_lowercase();
        assert!(
            lower_cmd.contains("keel") || lower_cmd.contains(".exe"),
            "expected command line to include executable path/name, got: {}",
            self_proc.command
        );
    }
}
