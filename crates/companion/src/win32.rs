//! Native Windows WTS DVC listener, ConPTY host, Win32 window state, guest info probe,
//! and Task Scheduler autostart backend.
//!
//! Uses direct Win32 FFI (`wtsapi32.dll` / `kernel32.dll` / `user32.dll` / `advapi32.dll` /
//! `psapi.dll`) so `crates/companion` stays zero-bloat, fast to cross-compile under
//! `x86_64-pc-windows-gnu`, and imports only Windows system DLLs.

use std::{
    collections::VecDeque,
    ffi::{CString, OsStr, c_char, c_int, c_void},
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::Command,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rdp_use_protocol::dvc::{
    DVC_CHANNEL_CONTROL, DVC_CHANNEL_MAINTENANCE, DVC_CHANNEL_TUNNEL, DvcErrorCode, DvcPayload,
    DvcRequest, MAX_DVC_FRAME_BYTES, encode_frame, try_decode_frame,
};
use serde_json::{Value, json};

use crate::{
    CompanionCore,
    sensing::{
        MAX_WINDOW_LIST_COUNT, MAX_WINDOW_LIST_WAIT_MS, RawWindowEntry, UiaSnapshotOptions,
        WindowBounds, classify_desktop_state, describe_ime_state, describe_keyboard_layout,
        filter_window_entries, shape_uia_snapshot,
    },
    terminals::TerminalQueryFilter,
    uia,
};

type Handle = *mut c_void;
type Hwnd = *mut c_void;
type Bool = c_int;
type Dword = u32;
type Hpc = *mut c_void;

const WTS_CURRENT_SESSION: Dword = u32::MAX;
const WTS_CHANNEL_OPTION_DYNAMIC: Dword = 0x0000_0001;
const WTS_VIRTUAL_FILE_HANDLE: Dword = 1;
const RECONNECT_BACKOFF: Duration = Duration::from_millis(500);
const DVC_READ_CHUNK: usize = 1600;
const DVC_MAX_WRITE_CHUNK: usize = 1600;

const DUPLICATE_SAME_ACCESS: Dword = 0x0000_0002;
const ERROR_IO_PENDING: i32 = 997;
const ERROR_OPERATION_ABORTED: i32 = 995;
const WAIT_OBJECT_0: Dword = 0;
const WAIT_TIMEOUT: Dword = 0x0000_0102;

const TOKEN_QUERY: Dword = 0x0008;
const TOKEN_ELEVATION_CLASS: Dword = 20;
const PROCESS_QUERY_LIMITED_INFORMATION: Dword = 0x1000;
const DESKTOP_READOBJECTS: Dword = 0x0001;
const UOI_NAME: c_int = 2;
const CURSOR_SHOWING: Dword = 0x0000_0001;
const CURSOR_SUPPRESSED: Dword = 0x0000_0002;
const SW_RESTORE: c_int = 9;
const WM_IME_CONTROL: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;
const SMTO_ABORTIFHUNG: u32 = 0x0002;
const ERROR_ACCESS_DENIED: i32 = 5;
const WINDOW_ACTIVATE_VERIFY_MS: u64 = 600;
const STARTF_USESTDHANDLES: Dword = 0x0000_0100;

pub(crate) const CREATE_NO_WINDOW: Dword = 0x0800_0000;
const EXTENDED_STARTUPINFO_PRESENT: Dword = 0x0008_0000;
const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;
const ATTACH_PARENT_PROCESS: Dword = u32::MAX;
const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
const LOAD_LIBRARY_SEARCH_SYSTEM32: Dword = 0x0000_0800;

pub const AUTOSTART_TASK_NAME: &str = "RdpUse-Companion";

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct CursorInfo {
    cb_size: Dword,
    flags: Dword,
    h_cursor: Handle,
    pt_screen_pos: Point,
}

#[repr(C)]
struct GuiThreadInfo {
    cb_size: Dword,
    flags: Dword,
    hwnd_active: Hwnd,
    hwnd_focus: Hwnd,
    hwnd_capture: Hwnd,
    hwnd_menu_owner: Hwnd,
    hwnd_move_size: Hwnd,
    hwnd_caret: Hwnd,
    rc_caret: Rect,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: Dword,
    offset_high: Dword,
    h_event: Handle,
}

#[repr(C)]
struct TokenElevation {
    token_is_elevated: Dword,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Coord {
    x: i16,
    y: i16,
}

#[repr(C)]
struct SecurityAttributes {
    n_length: Dword,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: Bool,
}

#[repr(C)]
struct StartupInfoW {
    cb: Dword,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: Dword,
    dw_y: Dword,
    dw_x_size: Dword,
    dw_y_size: Dword,
    dw_x_count_chars: Dword,
    dw_y_count_chars: Dword,
    dw_fill_attribute: Dword,
    dw_flags: Dword,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: Handle,
    h_std_output: Handle,
    h_std_error: Handle,
}

#[repr(C)]
struct StartupInfoExW {
    startup_info: StartupInfoW,
    lp_attribute_list: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: Handle,
    h_thread: Handle,
    dw_process_id: Dword,
    dw_thread_id: Dword,
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSVirtualChannelOpenEx(session_id: Dword, name: *const c_char, flags: Dword) -> Handle;
    fn WTSVirtualChannelQuery(
        channel: Handle,
        class: Dword,
        buffer: *mut *mut c_void,
        bytes: *mut Dword,
    ) -> Bool;
    fn WTSVirtualChannelClose(channel: Handle) -> Bool;
    fn WTSFreeMemory(memory: *mut c_void);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn CloseHandle(handle: Handle) -> Bool;
    fn DuplicateHandle(
        src_process: Handle,
        src_handle: Handle,
        dst_process: Handle,
        dst_handle: *mut Handle,
        desired_access: Dword,
        inherit_handle: Bool,
        options: Dword,
    ) -> Bool;
    fn CreateEventW(
        attrs: *const c_void,
        manual_reset: Bool,
        initial_state: Bool,
        name: *const u16,
    ) -> Handle;
    fn ReadFile(
        handle: Handle,
        buffer: *mut u8,
        bytes_to_read: Dword,
        bytes_read: *mut Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    fn WriteFile(
        handle: Handle,
        buffer: *const u8,
        bytes_to_write: Dword,
        bytes_written: *mut Dword,
        overlapped: *mut Overlapped,
    ) -> Bool;
    fn WaitForSingleObject(handle: Handle, timeout_ms: Dword) -> Dword;
    fn CancelIoEx(handle: Handle, overlapped: *const Overlapped) -> Bool;
    fn GetOverlappedResult(
        handle: Handle,
        overlapped: *const Overlapped,
        bytes_transferred: *mut Dword,
        wait: Bool,
    ) -> Bool;
    fn CreatePipe(
        read_pipe: *mut Handle,
        write_pipe: *mut Handle,
        attrs: *const SecurityAttributes,
        size: Dword,
    ) -> Bool;
    fn CreatePseudoConsole(
        size: Coord,
        h_input: Handle,
        h_output: Handle,
        flags: Dword,
        ph_pc: *mut Hpc,
    ) -> i32;
    fn ResizePseudoConsole(h_pc: Hpc, size: Coord) -> i32;
    fn ClosePseudoConsole(h_pc: Hpc);
    fn InitializeProcThreadAttributeList(
        lp_attribute_list: *mut c_void,
        dw_attribute_count: Dword,
        dw_flags: Dword,
        lp_size: *mut usize,
    ) -> Bool;
    fn UpdateProcThreadAttribute(
        lp_attribute_list: *mut c_void,
        dw_flags: Dword,
        attribute: usize,
        lp_value: *const c_void,
        cb_size: usize,
        lp_previous_value: *mut c_void,
        lp_return_size: *mut usize,
    ) -> Bool;
    fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
    fn CreateProcessW(
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const SecurityAttributes,
        lp_thread_attributes: *const SecurityAttributes,
        b_inherit_handles: Bool,
        dw_creation_flags: Dword,
        lp_environment: *const c_void,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoW,
        lp_process_information: *mut ProcessInformation,
    ) -> Bool;
    fn TerminateProcess(h_process: Handle, exit_code: Dword) -> Bool;
    fn GetExitCodeProcess(h_process: Handle, exit_code: *mut Dword) -> Bool;
    fn AttachConsole(dw_process_id: Dword) -> Bool;
    fn GetStdHandle(n_std_handle: u32) -> Handle;
    fn SetDefaultDllDirectories(directory_flags: Dword) -> Bool;
    fn OpenProcess(desired_access: Dword, inherit_handle: Bool, process_id: Dword) -> Handle;
    fn QueryFullProcessImageNameW(
        process: Handle,
        flags: Dword,
        exe_name: *mut u16,
        size: *mut Dword,
    ) -> Bool;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(
        process_handle: Handle,
        desired_access: Dword,
        token_handle: *mut Handle,
    ) -> Bool;
    fn GetTokenInformation(
        token_handle: Handle,
        token_info_class: Dword,
        token_info: *mut c_void,
        token_info_len: Dword,
        return_len: *mut Dword,
    ) -> Bool;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> Hwnd;
    fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: c_int) -> c_int;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
    fn IsWindow(hwnd: Hwnd) -> Bool;
    fn IsWindowVisible(hwnd: Hwnd) -> Bool;
    fn IsIconic(hwnd: Hwnd) -> Bool;
    fn ShowWindow(hwnd: Hwnd, cmd_show: c_int) -> Bool;
    fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
    fn EnumWindows(cb: unsafe extern "system" fn(Hwnd, isize) -> Bool, lparam: isize) -> Bool;
    fn GetWindowThreadProcessId(hwnd: Hwnd, process_id: *mut Dword) -> Dword;
    fn GetCursorInfo(pci: *mut CursorInfo) -> Bool;
    fn GetGUIThreadInfo(id_thread: Dword, pgui: *mut GuiThreadInfo) -> Bool;
    fn GetKeyboardLayout(id_thread: Dword) -> Handle;
    fn OpenInputDesktop(dw_flags: Dword, f_inherit: Bool, dw_desired_access: Dword) -> Handle;
    fn CloseDesktop(h_desktop: Handle) -> Bool;
    fn GetUserObjectInformationW(
        h_obj: Handle,
        n_index: c_int,
        pv_info: *mut c_void,
        n_length: Dword,
        lpn_length_needed: *mut Dword,
    ) -> Bool;
    fn SendMessageTimeoutW(
        h_wnd: Hwnd,
        msg: u32,
        w_param: usize,
        l_param: isize,
        fu_flags: u32,
        u_timeout: u32,
        lpdw_result: *mut usize,
    ) -> isize;
}

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetDefaultIMEWnd(hwnd: Hwnd) -> Hwnd;
}

struct OwnedHandle(Handle);

// SAFETY: Owned kernel handles can move between worker threads; no alias escapes.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle is uniquely owned by this wrapper.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Hardens DLL search order to `System32` and attaches to parent console for foreground CLI calls.
pub fn initialize_process(background: bool) {
    // SAFETY: Win32 console/DLL directory initialization with constant arguments.
    unsafe {
        if !background {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let invalid = (-1isize) as Handle;
            if out.is_null() || out == invalid {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

/// Probes whether the current companion process holds an elevated Windows token.
pub fn probe_elevation() -> Option<&'static str> {
    let mut token: Handle = ptr::null_mut();
    // SAFETY: valid out-pointer to Handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = OwnedHandle(token);
    let mut elev = TokenElevation {
        token_is_elevated: 0,
    };
    let mut size: Dword = 0;
    // SAFETY: valid TokenElevation buffer and exact byte length.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TOKEN_ELEVATION_CLASS,
            ptr::from_mut(&mut elev).cast(),
            std::mem::size_of::<TokenElevation>() as Dword,
            &mut size,
        )
    };
    if ok == 0 {
        None
    } else if elev.token_is_elevated != 0 {
        Some("elevated")
    } else {
        Some("standard")
    }
}

/// Requests best-effort forced termination of `pid` and its descendants via `taskkill.exe`,
/// giving up (and killing `taskkill.exe`) once `deadline` passes.
pub fn kill_process_tree(pid: u32, deadline: Instant) -> io::Result<()> {
    const POLL: Duration = Duration::from_millis(10);
    let mut taskkill = Command::new("taskkill.exe")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = taskkill.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "taskkill exited with {:?}",
                    status.code()
                )))
            };
        }
        let now = Instant::now();
        if now >= deadline {
            // Best effort: taskkill may already have exited between the poll and the kill.
            let _ = taskkill.kill();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "taskkill did not finish before the termination deadline",
            ));
        }
        thread::sleep(POLL.min(deadline - now));
    }
}

/// Freshly probes Entra Primary Refresh Token (PRT) state via `dsregcmd.exe /status`.
pub fn probe_prt_status() -> Option<&'static str> {
    let output = Command::new("dsregcmd.exe")
        .arg("/status")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_prt_status(&text)
}

pub fn parse_prt_status(text: &str) -> Option<&'static str> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() != "AzureAdPrt" {
            return None;
        }
        match value.trim() {
            "YES" => Some("present"),
            "NO" => Some("absent"),
            _ => None,
        }
    })
}

/// Freshly probes guest OS version, elevation, PRT status, and common toolchain availability.
pub fn probe_guest_info(version: &str) -> Value {
    let elevation = probe_elevation();
    let prt_status = probe_prt_status();
    let tools = [
        "pwsh",
        "powershell",
        "cmd",
        "git",
        "node",
        "python",
        "winget",
    ]
    .iter()
    .map(|name| {
        let path = resolve_windows_tool(name);
        json!({
            "name": name,
            "available": path.is_some(),
            "path": path,
        })
    })
    .collect::<Vec<_>>();

    json!({
        "os": "windows",
        "arch": std::env::consts::ARCH,
        "companionVersion": version,
        "elevation": elevation,
        "prtStatus": prt_status,
        "tools": tools,
    })
}

fn resolve_windows_tool(name: &str) -> Option<String> {
    let path_var = std::env::var("PATH").ok()?;
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    let exts: Vec<&str> = pathext
        .split(';')
        .filter(|e| e.starts_with('.') && !e.contains(['/', '\\']))
        .collect();
    for dir in path_var.split(';').filter(|d| !d.is_empty()) {
        let base = Path::new(dir.trim_matches('"'));
        for ext in &exts {
            let candidate = base.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Native Windows ConPTY interactive terminal backend
// ---------------------------------------------------------------------------

pub struct ConPtyProcess {
    hpc: Hpc,
    input_write: OwnedHandle,
    process: OwnedHandle,
    _thread: OwnedHandle,
    closed: Arc<AtomicBool>,
    output_buf: Arc<Mutex<OutputRing>>,
}

// SAFETY: Hpc and OwnedHandles are exclusively accessed under TerminalManager mutex;
// reader thread only touches the output pipe and shared Arc<Mutex<OutputRing>>.
unsafe impl Send for ConPtyProcess {}

struct OutputRing {
    data: String,
    cursor_base: u64,
    exited: bool,
    exit_code: Option<u32>,
}

const MAX_TERMINAL_BUFFER_BYTES: usize = 512 * 1024;

impl OutputRing {
    /// Appends already-sanitized output, trimming the front at a char boundary
    /// and advancing `cursor_base` so reader cursors stay monotonic.
    fn append(&mut self, text: &str) {
        self.data.push_str(text);
        if self.data.len() > MAX_TERMINAL_BUFFER_BYTES {
            let mut cut = self.data.len() - MAX_TERMINAL_BUFFER_BYTES;
            while cut < self.data.len() && !self.data.is_char_boundary(cut) {
                cut += 1;
            }
            self.data.drain(..cut);
            self.cursor_base += cut as u64;
        }
    }
}

impl ConPtyProcess {
    pub fn spawn(cols: u16, rows: u16, cwd: Option<&str>) -> io::Result<Self> {
        let mut pty_in_read: Handle = ptr::null_mut();
        let mut pty_in_write: Handle = ptr::null_mut();
        let mut pty_out_read: Handle = ptr::null_mut();
        let mut pty_out_write: Handle = ptr::null_mut();

        // SAFETY: valid out-pointers for CreatePipe.
        unsafe {
            if CreatePipe(&mut pty_in_read, &mut pty_in_write, ptr::null(), 0) == 0 {
                return Err(io::Error::last_os_error());
            }
            if CreatePipe(&mut pty_out_read, &mut pty_out_write, ptr::null(), 0) == 0 {
                let err = io::Error::last_os_error();
                let _ = CloseHandle(pty_in_read);
                let _ = CloseHandle(pty_in_write);
                return Err(err);
            }
        }
        let pty_in_read = OwnedHandle(pty_in_read);
        let pty_in_write = OwnedHandle(pty_in_write);
        let pty_out_read = OwnedHandle(pty_out_read);
        let pty_out_write = OwnedHandle(pty_out_write);

        let size = Coord {
            x: i16::try_from(cols.clamp(1, 500)).unwrap_or(120),
            y: i16::try_from(rows.clamp(1, 200)).unwrap_or(36),
        };
        let mut hpc: Hpc = ptr::null_mut();
        // SAFETY: valid pipe handles and out-pointer to Hpc.
        let hr = unsafe { CreatePseudoConsole(size, pty_in_read.0, pty_out_write.0, 0, &mut hpc) };
        if hr < 0 || hpc.is_null() {
            return Err(io::Error::other(format!(
                "CreatePseudoConsole failed with HRESULT 0x{:08x}",
                hr as u32
            )));
        }

        // ConPTY now duplicates/owns the client side; close our local copies after CreateProcessW.
        let mut attr_size: usize = 0;
        // SAFETY: querying required buffer size for 1 attribute.
        unsafe {
            let _ = InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size);
        }
        let mut attr_buf = vec![0usize; attr_size.div_ceil(std::mem::size_of::<usize>()).max(1)];
        let attr_ptr = attr_buf.as_mut_ptr().cast::<c_void>();
        // SAFETY: initialized attribute list buffer of size >= attr_size.
        if unsafe { InitializeProcThreadAttributeList(attr_ptr, 1, 0, &mut attr_size) } == 0 {
            let err = io::Error::last_os_error();
            unsafe { ClosePseudoConsole(hpc) };
            return Err(err);
        }
        // SAFETY: attaching ConPTY handle to startup attribute list.
        if unsafe {
            UpdateProcThreadAttribute(
                attr_ptr,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                hpc.cast_const(),
                std::mem::size_of::<Hpc>(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } == 0
        {
            let err = io::Error::last_os_error();
            unsafe {
                DeleteProcThreadAttributeList(attr_ptr);
                ClosePseudoConsole(hpc);
            }
            return Err(err);
        }

        let mut si: StartupInfoExW = unsafe { std::mem::zeroed() };
        si.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as Dword;
        // Otherwise the shell takes our standard handles when they are redirected, and its
        // output bypasses the pseudoconsole: https://github.com/microsoft/terminal/issues/11276
        si.startup_info.dw_flags = STARTF_USESTDHANDLES;
        si.lp_attribute_list = attr_ptr;

        let shell_cmd = if resolve_windows_tool("pwsh").is_some() {
            "pwsh.exe -NoLogo"
        } else {
            "powershell.exe -NoLogo"
        };
        let mut cmdline = to_wide_null(shell_cmd);
        let cwd_wide = cwd.map(to_wide_null);
        let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };

        // NOTE: Do NOT pass CREATE_NO_WINDOW with PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE;
        // on Windows, CREATE_NO_WINDOW suppresses attaching the child to the ConPTY.
        // SAFETY: valid StartupInfoExW, mutable wide command line, and ProcessInformation.
        let created = unsafe {
            CreateProcessW(
                ptr::null(),
                cmdline.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                ptr::null(),
                cwd_wide.as_ref().map_or(ptr::null(), Vec::as_ptr),
                ptr::from_ref(&si.startup_info),
                &mut pi,
            )
        };
        let create_err = io::Error::last_os_error();
        unsafe {
            DeleteProcThreadAttributeList(attr_ptr);
        }
        // Close our copies of the ConPTY-side pipe endpoints so EOF propagates on shell exit.
        drop(pty_in_read);
        drop(pty_out_write);

        if created == 0 {
            unsafe { ClosePseudoConsole(hpc) };
            return Err(create_err);
        }

        let process = OwnedHandle(pi.h_process);
        let thread_handle = OwnedHandle(pi.h_thread);
        let closed = Arc::new(AtomicBool::new(false));
        let output_buf = Arc::new(Mutex::new(OutputRing {
            data: String::new(),
            cursor_base: 0,
            exited: false,
            exit_code: None,
        }));

        let reader_buf = Arc::clone(&output_buf);
        let reader_closed = Arc::clone(&closed);
        let proc_raw = process.0 as usize;
        thread::spawn(move || {
            let pipe = pty_out_read;
            let mut chunk = [0u8; 4096];
            // Bytes not yet decoded (a UTF-8 sequence split across reads) and the
            // stream-safe query filter: the ring stores only query-free output.
            let mut raw: Vec<u8> = Vec::with_capacity(chunk.len() + 4);
            let mut filter = TerminalQueryFilter::default();
            loop {
                let mut read_bytes: Dword = 0;
                // SAFETY: valid pipe handle and writable chunk buffer.
                let ok = unsafe {
                    ReadFile(
                        pipe.0,
                        chunk.as_mut_ptr(),
                        chunk.len() as Dword,
                        &mut read_bytes,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 || read_bytes == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read_bytes as usize]);
                let complete = match std::str::from_utf8(&raw) {
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    _ => raw.len(),
                };
                let filtered = filter.push(&String::from_utf8_lossy(&raw[..complete]));
                raw.drain(..complete);
                if filtered.is_empty() {
                    continue;
                }
                if let Ok(mut guard) = reader_buf.lock() {
                    guard.append(&filtered);
                }
            }
            let mut tail = filter.push(&String::from_utf8_lossy(&raw));
            tail.push_str(&filter.finish());
            let mut code: Dword = 0;
            // SAFETY: best-effort exit code query while process handle may still be open.
            let got = unsafe { GetExitCodeProcess(proc_raw as Handle, &mut code) } != 0;
            if let Ok(mut guard) = reader_buf.lock() {
                guard.append(&tail);
                guard.exited = true;
                if got && code != 259 {
                    guard.exit_code = Some(code);
                }
            }
            reader_closed.store(true, Ordering::Release);
        });

        Ok(Self {
            hpc,
            input_write: pty_in_write,
            process,
            _thread: thread_handle,
            closed,
            output_buf,
        })
    }

    pub fn write_input(&self, data: &str) -> io::Result<usize> {
        let bytes = data.as_bytes();
        let mut total = 0usize;
        while total < bytes.len() {
            let mut written: Dword = 0;
            let rem = &bytes[total..];
            // SAFETY: valid input pipe handle and readable slice.
            let ok = unsafe {
                WriteFile(
                    self.input_write.0,
                    rem.as_ptr(),
                    rem.len().min(u32::MAX as usize) as Dword,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if written == 0 {
                break;
            }
            total += written as usize;
        }
        Ok(total)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let size = Coord {
            x: i16::try_from(cols.clamp(1, 500)).unwrap_or(120),
            y: i16::try_from(rows.clamp(1, 200)).unwrap_or(36),
        };
        // SAFETY: live ConPTY handle.
        let hr = unsafe { ResizePseudoConsole(self.hpc, size) };
        if hr < 0 {
            Err(io::Error::other(format!(
                "ResizePseudoConsole failed: 0x{:08x}",
                hr as u32
            )))
        } else {
            Ok(())
        }
    }

    pub fn read_since(&self, cursor: u64) -> (u64, bool, bool, String, Option<u32>) {
        let Ok(guard) = self.output_buf.lock() else {
            return (cursor, false, true, String::new(), None);
        };
        let end = guard.cursor_base + guard.data.len() as u64;
        let gap = cursor < guard.cursor_base;
        let start = cursor.max(guard.cursor_base);
        let rel = (start - guard.cursor_base) as usize;
        let chunk = guard.data.get(rel..).unwrap_or_default().to_owned();
        (end, gap, guard.exited, chunk, guard.exit_code)
    }

    pub fn is_exited(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn terminate(&mut self) {
        self.closed.store(true, Ordering::Release);
        // SAFETY: terminating child process and closing ConPTY.
        unsafe {
            let _ = TerminateProcess(self.process.0, 0);
        }
        if !self.hpc.is_null() {
            unsafe {
                ClosePseudoConsole(self.hpc);
            }
            self.hpc = ptr::null_mut();
        }
    }
}

impl Drop for ConPtyProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

// ---------------------------------------------------------------------------
// Win32 Window inspection
// ---------------------------------------------------------------------------

fn read_window_title(hwnd: Hwnd) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: valid buffer pointer and length for Win32 GetWindowTextW.
    let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as c_int) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn read_window_bounds(hwnd: Hwnd) -> Option<WindowBounds> {
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: valid out-pointer to Rect.
    let ok = unsafe { GetWindowRect(hwnd, &mut r) };
    if ok == 0 {
        return None;
    }
    Some(WindowBounds {
        x: r.left,
        y: r.top,
        width: (r.right - r.left).max(0),
        height: (r.bottom - r.top).max(0),
    })
}

fn read_process_name(pid: Dword) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: OpenProcess with limited query access for read-only executable basename lookup.
    let proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc.is_null() {
        return String::new();
    }
    let proc = OwnedHandle(proc);
    let mut buf = [0u16; 512];
    let mut len = buf.len() as Dword;
    // SAFETY: valid process handle, writable wide buffer, and length slot.
    let ok = unsafe { QueryFullProcessImageNameW(proc.0, 0, buf.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit(['\\', '/']).next().unwrap_or(&full).to_owned()
}

fn parse_hwnd(hwnd_str: &str) -> Result<Hwnd, String> {
    let trimmed = hwnd_str
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    let val = usize::from_str_radix(trimmed, 16)
        .map_err(|_| format!("invalid windowRef '{hwnd_str}'"))?;
    if val == 0 {
        return Err("windowRef cannot be 0x0".to_owned());
    }
    Ok(val as Hwnd)
}

fn probe_input_desktop() -> (&'static str, Option<String>) {
    // SAFETY: OpenInputDesktop queries the currently active input desktop (Default / Winlogon / Screen-saver).
    let desk = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desk.is_null() {
        let err = io::Error::last_os_error();
        let access_denied = err.raw_os_error() == Some(ERROR_ACCESS_DENIED);
        return (classify_desktop_state(None, access_denied), None);
    }
    let mut buf = [0u16; 128];
    let mut needed: Dword = 0;
    // SAFETY: valid HDESK handle and writable UTF-16 buffer.
    let ok = unsafe {
        GetUserObjectInformationW(
            desk,
            UOI_NAME,
            buf.as_mut_ptr().cast(),
            (buf.len() * std::mem::size_of::<u16>()) as Dword,
            &mut needed,
        )
    };
    unsafe {
        let _ = CloseDesktop(desk);
    }
    if ok == 0 {
        return ("unavailable", None);
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    let state = classify_desktop_state(Some(&name), false);
    (state, Some(name))
}

fn probe_cursor_info() -> Value {
    let mut info = CursorInfo {
        cb_size: std::mem::size_of::<CursorInfo>() as Dword,
        flags: 0,
        h_cursor: ptr::null_mut(),
        pt_screen_pos: Point { x: 0, y: 0 },
    };
    // SAFETY: valid initialized CursorInfo with exact cbSize.
    if unsafe { GetCursorInfo(&mut info) } == 0 {
        return json!(null);
    }
    json!({
        "x": info.pt_screen_pos.x,
        "y": info.pt_screen_pos.y,
        "visible": (info.flags & CURSOR_SHOWING) != 0,
        "suppressed": (info.flags & CURSOR_SUPPRESSED) != 0,
    })
}

fn probe_keyboard_and_ime(fg: Hwnd, fg_thread: Dword) -> (Value, Value, Option<WindowBounds>) {
    let mut gui = GuiThreadInfo {
        cb_size: std::mem::size_of::<GuiThreadInfo>() as Dword,
        flags: 0,
        hwnd_active: ptr::null_mut(),
        hwnd_focus: ptr::null_mut(),
        hwnd_capture: ptr::null_mut(),
        hwnd_menu_owner: ptr::null_mut(),
        hwnd_move_size: ptr::null_mut(),
        hwnd_caret: ptr::null_mut(),
        rc_caret: Rect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
    };
    let has_gui = if fg_thread != 0 {
        // SAFETY: valid GuiThreadInfo with cbSize set.
        unsafe { GetGUIThreadInfo(fg_thread, &mut gui) != 0 }
    } else {
        false
    };

    let focus_hwnd = if has_gui && !gui.hwnd_focus.is_null() {
        gui.hwnd_focus
    } else {
        fg
    };
    let layout_thread = if !focus_hwnd.is_null() {
        let mut dummy = 0u32;
        let tid = unsafe { GetWindowThreadProcessId(focus_hwnd, &mut dummy) };
        if tid != 0 { tid } else { fg_thread }
    } else {
        fg_thread
    };

    // SAFETY: GetKeyboardLayout accepts 0 (current thread) or any thread id.
    let hkl = unsafe { GetKeyboardLayout(layout_thread) } as usize;
    let keyboard = describe_keyboard_layout(hkl);

    let mut ime_open = None;
    let mut ime_conv = None;
    if !focus_hwnd.is_null() {
        // SAFETY: ImmGetDefaultIMEWnd returns the hidden default IME window for cross-process queries.
        let ime_hwnd = unsafe { ImmGetDefaultIMEWnd(focus_hwnd) };
        if !ime_hwnd.is_null() {
            let mut open_res: usize = 0;
            // SAFETY: SendMessageTimeoutW with SMTO_ABORTIFHUNG prevents blocking on hung targets.
            if unsafe {
                SendMessageTimeoutW(
                    ime_hwnd,
                    WM_IME_CONTROL,
                    IMC_GETOPENSTATUS,
                    0,
                    SMTO_ABORTIFHUNG,
                    150,
                    &mut open_res,
                )
            } != 0
            {
                ime_open = Some(open_res != 0);
            }
            let mut conv_res: usize = 0;
            if unsafe {
                SendMessageTimeoutW(
                    ime_hwnd,
                    WM_IME_CONTROL,
                    IMC_GETCONVERSIONMODE,
                    0,
                    SMTO_ABORTIFHUNG,
                    150,
                    &mut conv_res,
                )
            } != 0
            {
                ime_conv = Some(conv_res as u32);
            }
        }
    }
    let ime = describe_ime_state(ime_open, ime_conv);

    let caret_bounds = if has_gui
        && !gui.hwnd_caret.is_null()
        && (gui.rc_caret.right > gui.rc_caret.left || gui.rc_caret.bottom > gui.rc_caret.top)
    {
        Some(WindowBounds {
            x: gui.rc_caret.left,
            y: gui.rc_caret.top,
            width: (gui.rc_caret.right - gui.rc_caret.left).max(0),
            height: (gui.rc_caret.bottom - gui.rc_caret.top).max(0),
        })
    } else {
        None
    };

    (keyboard, ime, caret_bounds)
}

pub fn window_state(
    window_ref: Option<&str>,
    query: Option<&str>,
    interactive_only: bool,
    compact: bool,
) -> DvcPayload {
    let (desktop_state, desktop_name) = probe_input_desktop();
    let cursor = probe_cursor_info();

    // SAFETY: GetForegroundWindow has no preconditions.
    let fg = unsafe { GetForegroundWindow() };
    let mut fg_pid: Dword = 0;
    let fg_thread = if !fg.is_null() {
        unsafe { GetWindowThreadProcessId(fg, &mut fg_pid) }
    } else {
        0
    };
    let fg_title = if fg.is_null() {
        String::new()
    } else {
        read_window_title(fg)
    };
    let fg_process = read_process_name(fg_pid);
    let fg_bounds = if fg.is_null() {
        None
    } else {
        read_window_bounds(fg)
    };
    let (keyboard_layout, ime, caret_bounds) = probe_keyboard_and_ime(fg, fg_thread);

    let target_hwnd = match window_ref {
        Some(raw) if !raw.trim().is_empty() => match parse_hwnd(raw) {
            Ok(hwnd) => {
                // SAFETY: IsWindow checks HWND validity without dereferencing.
                if unsafe { IsWindow(hwnd) } == 0 {
                    return DvcPayload::Error {
                        code: DvcErrorCode::NotFound,
                        message: format!("windowRef '{raw}' no longer exists"),
                    };
                }
                hwnd
            }
            Err(message) => {
                return DvcPayload::Error {
                    code: DvcErrorCode::InvalidRequest,
                    message,
                };
            }
        },
        _ => fg,
    };

    let mut target_pid: Dword = 0;
    if !target_hwnd.is_null() {
        unsafe {
            let _ = GetWindowThreadProcessId(target_hwnd, &mut target_pid);
        }
    }

    let options = UiaSnapshotOptions {
        query: query.map(str::to_owned),
        interactive_only,
        compact,
        ..UiaSnapshotOptions::default()
    };

    let (uia_nodes, uia_truncated, uia_access_error, focused_element) =
        if desktop_state == "secure_desktop" || desktop_state == "unavailable" {
            (
                Vec::new(),
                false,
                Some(format!(
                    "UIA snapshot unavailable while desktopState is '{desktop_state}'"
                )),
                None,
            )
        } else {
            let capture = uia::capture_window_uia(target_hwnd);
            let focused = capture.focused.map(|el| {
                let (mut shaped, _) = shape_uia_snapshot(
                    vec![el],
                    &UiaSnapshotOptions {
                        query: None,
                        interactive_only: false,
                        compact,
                        max_nodes: 1,
                    },
                    false,
                );
                shaped.pop().unwrap_or(Value::Null)
            });
            let (nodes, truncated) =
                shape_uia_snapshot(capture.elements, &options, capture.truncated);
            (nodes, truncated, capture.access_error, focused)
        };

    DvcPayload::Ok {
        result: json!({
            "desktopState": desktop_state,
            "desktopName": desktop_name,
            "cursor": cursor,
            "keyboardLayout": keyboard_layout,
            "ime": ime,
            "caretBounds": caret_bounds,
            "foregroundHwnd": format!("0x{:x}", fg as usize),
            "foregroundTitle": fg_title,
            "foregroundPid": if fg.is_null() { json!(null) } else { json!(fg_pid) },
            "foregroundProcess": if fg.is_null() { json!(null) } else { json!(fg_process) },
            "foregroundBounds": fg_bounds,
            "targetWindowRef": if target_hwnd.is_null() { json!(null) } else { json!(format!("0x{:x}", target_hwnd as usize)) },
            "targetTitle": if target_hwnd.is_null() { json!(null) } else { json!(read_window_title(target_hwnd)) },
            "targetProcess": if target_hwnd.is_null() { json!(null) } else { json!(read_process_name(target_pid)) },
            "focusedElement": focused_element,
            "uia": {
                "elements": uia_nodes,
                "truncated": uia_truncated,
                "accessError": uia_access_error,
                "readOnly": true,
            },
        }),
    }
}

fn enumerate_visible_windows() -> Vec<RawWindowEntry> {
    struct EnumCtx {
        foreground: Hwnd,
        windows: Vec<RawWindowEntry>,
    }

    unsafe extern "system" fn enum_proc(hwnd: Hwnd, lparam: isize) -> Bool {
        // SAFETY: lparam points to EnumCtx on the caller's stack for the duration of EnumWindows.
        let ctx = unsafe { &mut *(lparam as *mut EnumCtx) };
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        if !visible {
            return 1;
        }
        let title = read_window_title(hwnd);
        if title.is_empty() {
            return 1;
        }
        let mut pid: Dword = 0;
        unsafe {
            let _ = GetWindowThreadProcessId(hwnd, &mut pid);
        }
        let process_name = read_process_name(pid);
        let href = format!("0x{:x}", hwnd as usize);
        ctx.windows.push(RawWindowEntry {
            window_ref: href.clone(),
            hwnd: href,
            title,
            pid,
            process_name,
            visible,
            foreground: hwnd == ctx.foreground,
            bounds: read_window_bounds(hwnd),
        });
        1
    }

    let mut ctx = EnumCtx {
        foreground: unsafe { GetForegroundWindow() },
        windows: Vec::new(),
    };
    // SAFETY: enum_proc only borrows ctx synchronously during EnumWindows.
    unsafe {
        EnumWindows(enum_proc, ptr::from_mut(&mut ctx) as isize);
    }
    ctx.windows
}

pub fn window_list(
    title_contains: Option<&str>,
    process_name: Option<&str>,
    wait_ms: u32,
) -> DvcPayload {
    let has_filter = title_contains.is_some_and(|s| !s.trim().is_empty())
        || process_name.is_some_and(|s| !s.trim().is_empty());
    let bound_ms = if has_filter {
        wait_ms.min(MAX_WINDOW_LIST_WAIT_MS)
    } else {
        0
    };
    let deadline = std::time::Instant::now() + Duration::from_millis(u64::from(bound_ms));

    loop {
        let raw = enumerate_visible_windows();
        let (windows, truncated) =
            filter_window_entries(raw, title_contains, process_name, MAX_WINDOW_LIST_COUNT);
        if !windows.is_empty() || std::time::Instant::now() >= deadline {
            return DvcPayload::Ok {
                result: json!({
                    "windows": windows,
                    "truncated": truncated,
                }),
            };
        }
        thread::sleep(Duration::from_millis(80));
    }
}

pub fn window_activate(hwnd_str: &str) -> DvcPayload {
    let hwnd = match parse_hwnd(hwnd_str) {
        Ok(h) => h,
        Err(message) => {
            return DvcPayload::Error {
                code: DvcErrorCode::InvalidRequest,
                message,
            };
        }
    };
    // SAFETY: IsWindow safely validates whether the HWND currently exists.
    if unsafe { IsWindow(hwnd) } == 0 {
        return DvcPayload::Error {
            code: DvcErrorCode::NotFound,
            message: format!("windowRef '{hwnd_str}' no longer exists"),
        };
    }
    // Restore minimized windows before requesting foreground focus.
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }

    // Per `desktop-windows-uia-and-clipboard`, verify within a bounded wait that the EXACT
    // target became foreground (an owned dialog taking focus does not count).
    let deadline = std::time::Instant::now() + Duration::from_millis(WINDOW_ACTIVATE_VERIFY_MS);
    let mut verified = false;
    let mut actual_fg: Hwnd = ptr::null_mut();
    while std::time::Instant::now() <= deadline {
        actual_fg = unsafe { GetForegroundWindow() };
        if actual_fg == hwnd {
            verified = true;
            break;
        }
        thread::sleep(Duration::from_millis(30));
    }

    DvcPayload::Ok {
        result: json!({
            "windowRef": format!("0x{:x}", hwnd as usize),
            "hwnd": format!("0x{:x}", hwnd as usize),
            "activated": verified,
            "foregroundHwnd": format!("0x{:x}", actual_fg as usize),
        }),
    }
}

// ---------------------------------------------------------------------------
// WTS Overlapped DVC Transport (CHANNEL_PDU_HEADER stripping + chunked writes)
// ---------------------------------------------------------------------------

struct WtsChannel {
    raw: Handle,
    stopped: Arc<AtomicBool>,
}

// SAFETY: WTS channel handle is closed once on stop/drop.
unsafe impl Send for WtsChannel {}

impl Drop for WtsChannel {
    fn drop(&mut self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            // SAFETY: raw handle was opened by WTSVirtualChannelOpenEx.
            unsafe {
                let _ = WTSVirtualChannelClose(self.raw);
            }
        }
    }
}

struct WtsPipe {
    file: OwnedHandle,
    pending: VecDeque<u8>,
    remaining: usize,
    stopped: Arc<AtomicBool>,
}

impl WtsChannel {
    fn open(channel_name: &str) -> io::Result<(Self, WtsPipe, WtsPipe)> {
        let c_name =
            CString::new(channel_name).map_err(|_| io::Error::other("invalid channel name"))?;
        // SAFETY: valid NUL-terminated ASCII channel name.
        let raw = unsafe {
            WTSVirtualChannelOpenEx(
                WTS_CURRENT_SESSION,
                c_name.as_ptr(),
                WTS_CHANNEL_OPTION_DYNAMIC,
            )
        };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let chan = Self {
            raw,
            stopped: Arc::new(AtomicBool::new(false)),
        };
        let reader = chan.duplicate_file()?;
        let writer = chan.duplicate_file()?;
        Ok((chan, reader, writer))
    }

    fn duplicate_file(&self) -> io::Result<WtsPipe> {
        let mut buf: *mut c_void = ptr::null_mut();
        let mut bytes: Dword = 0;
        // SAFETY: WTSVirtualFileHandle (1) returns a HANDLE inside WTS-owned memory.
        if unsafe {
            WTSVirtualChannelQuery(self.raw, WTS_VIRTUAL_FILE_HANDLE, &mut buf, &mut bytes)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if buf.is_null() || bytes as usize != std::mem::size_of::<Handle>() {
            if !buf.is_null() {
                unsafe { WTSFreeMemory(buf) };
            }
            return Err(io::Error::other("invalid virtual channel file handle"));
        }
        // SAFETY: verified size equals size_of::<Handle>().
        let source = unsafe { *buf.cast::<Handle>() };
        let mut dup: Handle = ptr::null_mut();
        // SAFETY: duplicating handle into current process before freeing WTS buffer.
        let ok = unsafe {
            let proc = GetCurrentProcess();
            DuplicateHandle(proc, source, proc, &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)
        };
        let err = io::Error::last_os_error();
        unsafe { WTSFreeMemory(buf) };
        if ok == 0 {
            return Err(err);
        }
        Ok(WtsPipe {
            file: OwnedHandle(dup),
            pending: VecDeque::new(),
            remaining: 0,
            stopped: Arc::clone(&self.stopped),
        })
    }
}

fn overlapped_transfer(
    handle: Handle,
    buffer: *mut u8,
    length: Dword,
    is_write: bool,
) -> io::Result<usize> {
    // SAFETY: manual-reset unnamed event.
    let event = OwnedHandle(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) });
    if event.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        h_event: event.0,
    };
    let mut transferred: Dword = 0;
    // SAFETY: valid handle, buffer, length, and OVERLAPPED with event.
    let ok = unsafe {
        if is_write {
            WriteFile(
                handle,
                buffer.cast_const(),
                length,
                &mut transferred,
                &mut ov,
            )
        } else {
            ReadFile(handle, buffer, length, &mut transferred, &mut ov)
        }
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_IO_PENDING) {
            return Err(err);
        }
        let timeout_ms = if is_write { 10_000 } else { 1_000 };
        // SAFETY: waiting on event owned by this stack frame.
        let wait = unsafe { WaitForSingleObject(event.0, timeout_ms) };
        if wait != WAIT_OBJECT_0 {
            unsafe {
                let _ = CancelIoEx(handle, &ov);
                // Always drain completion before returning so stack OVERLAPPED stays valid.
                if GetOverlappedResult(handle, &ov, &mut transferred, 1) != 0 {
                    return Ok(transferred as usize);
                }
            }
            let err = io::Error::last_os_error();
            if wait == WAIT_TIMEOUT && err.raw_os_error() == Some(ERROR_OPERATION_ABORTED) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "DVC I/O timeout"));
            }
            return Err(err);
        }
        if unsafe { GetOverlappedResult(handle, &ov, &mut transferred, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(transferred as usize)
}

impl Read for WtsPipe {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        if target.is_empty() {
            return Ok(0);
        }
        while self.pending.is_empty() {
            if self.stopped.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "DVC disconnected",
                ));
            }
            let mut packet = [0u8; DVC_READ_CHUNK + 8];
            let n = match overlapped_transfer(
                self.file.0,
                packet.as_mut_ptr(),
                packet.len() as Dword,
                false,
            ) {
                Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                other => other?,
            };
            if n == 0 {
                return Ok(0);
            }
            if n < 8 {
                return Err(io::Error::other("truncated CHANNEL_PDU_HEADER"));
            }
            // MS-RDPEDYC WTS reads prepend an 8-byte CHANNEL_PDU_HEADER (length + flags).
            let total = u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]) as usize;
            let flags = u32::from_le_bytes([packet[4], packet[5], packet[6], packet[7]]);
            if flags & 1 != 0 {
                if self.remaining != 0 || total > MAX_DVC_FRAME_BYTES + 4 {
                    return Err(io::Error::other("invalid DVC PDU sequence"));
                }
                self.remaining = total;
            }
            let payload_len = n - 8;
            if payload_len > self.remaining {
                return Err(io::Error::other("DVC PDU payload exceeds declared length"));
            }
            self.remaining -= payload_len;
            if (flags & 2 != 0) != (self.remaining == 0) {
                return Err(io::Error::other("DVC PDU boundary mismatch"));
            }
            self.pending.extend(&packet[8..n]);
        }
        let take = target.len().min(self.pending.len());
        for slot in &mut target[..take] {
            *slot = self.pending.pop_front().unwrap();
        }
        Ok(take)
    }
}

impl Write for WtsPipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "DVC disconnected",
            ));
        }
        overlapped_transfer(
            self.file.0,
            bytes.as_ptr().cast_mut(),
            bytes.len().min(DVC_MAX_WRITE_CHUNK) as Dword,
            true,
        )
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the three independent WTS DVC listeners (`RdpUse.Control.v1`, `Maintenance.v1`,
/// `Tunnel.v1`) forever, reconnecting automatically across RDP disconnect/reconnect cycles.
pub fn run_wts_dvc_server(core: Arc<Mutex<CompanionCore>>) {
    let channels = [
        DVC_CHANNEL_CONTROL,
        DVC_CHANNEL_MAINTENANCE,
        DVC_CHANNEL_TUNNEL,
    ];
    let mut handles = Vec::with_capacity(channels.len());
    for channel_name in channels {
        let core = Arc::clone(&core);
        handles.push(thread::spawn(move || serve_channel(channel_name, core)));
    }
    for h in handles {
        let _ = h.join();
    }
}

fn serve_channel(channel_name: &'static str, core: Arc<Mutex<CompanionCore>>) {
    let mut epoch = 0u64;
    loop {
        let Ok((_channel, mut reader, mut writer)) = WtsChannel::open(channel_name) else {
            thread::sleep(RECONNECT_BACKOFF);
            continue;
        };
        epoch += 1;
        if let Ok(mut guard) = core.lock() {
            guard.set_channel_epoch_for(channel_name, epoch);
        }

        let mut rx_buf = Vec::with_capacity(64 * 1024);
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            rx_buf.extend_from_slice(&chunk[..n]);
            loop {
                match try_decode_frame::<DvcRequest>(&mut rx_buf) {
                    Ok(Some(req)) => {
                        let resp = match core.lock() {
                            Ok(mut guard) => guard.handle_on(channel_name, req),
                            Err(_) => break,
                        };
                        if let Ok(frame) = encode_frame(&resp) {
                            let mut write_failed = false;
                            for part in frame.chunks(DVC_MAX_WRITE_CHUNK) {
                                if writer.write_all(part).is_err() {
                                    write_failed = true;
                                    break;
                                }
                            }
                            if write_failed {
                                break;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        rx_buf.clear();
                        break;
                    }
                }
            }
        }
        thread::sleep(RECONNECT_BACKOFF);
    }
}

// ---------------------------------------------------------------------------
// Windows Task Scheduler autostart (HighestAvailable for interactive Users)
// ---------------------------------------------------------------------------

pub fn autostart_execute(args: &[String]) -> Result<Value, String> {
    let sub = args.first().map(String::as_str).unwrap_or_default();
    match sub {
        "install" => {
            let start = !args.iter().any(|a| a == "--no-start");
            autostart_install(start)
        }
        "status" => autostart_status(),
        "uninstall" => autostart_uninstall(),
        _ => Err(
            "usage: rdp-use-companion autostart install [--no-start] | status | uninstall".into(),
        ),
    }
}

fn require_elevated() -> Result<(), String> {
    if probe_elevation() == Some("elevated") {
        Ok(())
    } else {
        Err(
            "AUTOSTART_ELEVATION_REQUIRED: run from an elevated administrator process or SYSTEM"
                .into(),
        )
    }
}

fn autostart_install(start_now: bool) -> Result<Value, String> {
    require_elevated()?;
    let exe = std::env::current_exe().map_err(|e| format!("AUTOSTART_EXE_ERROR: {e}"))?;
    let exe_str = exe
        .to_str()
        .ok_or_else(|| "AUTOSTART_EXE_INVALID: non-UTF8 path".to_owned())?;
    let cwd = exe
        .parent()
        .and_then(Path::to_str)
        .ok_or_else(|| "AUTOSTART_CWD_INVALID".to_owned())?;

    let xml = build_task_xml(exe_str, cwd)?;
    let tmp_xml = std::env::temp_dir().join(format!("rdp-use-task-{}.xml", std::process::id()));
    let mut utf16 = Vec::with_capacity((xml.len() + 1) * 2);
    utf16.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM
    for unit in xml.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&tmp_xml, &utf16).map_err(|e| format!("AUTOSTART_XML_WRITE_FAILED: {e}"))?;

    let create = Command::new("schtasks.exe")
        .args(["/Create", "/TN", AUTOSTART_TASK_NAME, "/XML"])
        .arg(&tmp_xml)
        .arg("/F")
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = std::fs::remove_file(&tmp_xml);

    let out = create.map_err(|e| format!("AUTOSTART_SCHTASKS_FAILED: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "AUTOSTART_REGISTER_FAILED: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut started = false;
    if start_now {
        let run = Command::new("schtasks.exe")
            .args(["/Run", "/TN", AUTOSTART_TASK_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if let Ok(r) = run {
            started = r.status.success();
        }
    }
    let mut status = autostart_status()?;
    if let Some(obj) = status.as_object_mut() {
        obj.insert("started".to_owned(), json!(started));
        obj.insert("executable".to_owned(), json!(exe_str));
    }
    Ok(status)
}

fn autostart_status() -> Result<Value, String> {
    let out = Command::new("schtasks.exe")
        .args(["/Query", "/TN", AUTOSTART_TASK_NAME, "/FO", "LIST"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("AUTOSTART_QUERY_FAILED: {e}"))?;
    if !out.status.success() {
        return Ok(json!({
            "installed": false,
            "taskName": AUTOSTART_TASK_NAME,
        }));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let state = stdout
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            (k.trim().eq_ignore_ascii_case("Status")).then(|| v.trim().to_ascii_lowercase())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    Ok(json!({
        "installed": true,
        "taskName": AUTOSTART_TASK_NAME,
        "state": state,
    }))
}

fn autostart_uninstall() -> Result<Value, String> {
    require_elevated()?;
    let _ = Command::new("schtasks.exe")
        .args(["/End", "/TN", AUTOSTART_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let del = Command::new("schtasks.exe")
        .args(["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("AUTOSTART_DELETE_FAILED: {e}"))?;
    Ok(json!({
        "installed": false,
        "taskName": AUTOSTART_TASK_NAME,
        "removed": del.status.success(),
    }))
}

fn xml_escape(value: &str) -> Result<String, String> {
    if value.chars().any(|c| c < ' ') {
        return Err("AUTOSTART_PATH_INVALID".into());
    }
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;"))
}

fn build_task_xml(executable: &str, cwd: &str) -> Result<String, String> {
    let executable = xml_escape(executable)?;
    let cwd = xml_escape(cwd)?;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>rdp-use Windows guest companion: elevated any-user sign-in startup.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="CompanionUsers">
      <GroupId>S-1-5-32-545</GroupId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="CompanionUsers">
    <Exec>
      <Command>{executable}</Command>
      <Arguments>--background</Arguments>
      <WorkingDirectory>{cwd}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#
    ))
}
