//! Windows side: the game process, its UDP ports, the promiscuous capture, elevation and small UI helpers.

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedUdpTable, UDP_TABLE_OWNER_PID};
use windows_sys::Win32::Networking::WinSock::{WSAIoctl, SOCKET_ERROR};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;

use crate::flows::{parse_game_packet, FlowAggregator, FlowStat};

const GAME_EXECUTABLE: &str = "sotgame.exe";

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

/// PIDs of the running Sea of Thieves processes (Steam and Microsoft Store builds are both SoTGame.exe).
pub fn find_game_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if name.eq_ignore_ascii_case(GAME_EXECUTABLE) {
                pids.push(entry.th32ProcessID);
            }
            ok = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    pids
}

/// Rows of the IPv4 (AF_INET = 2) or IPv6 (AF_INET6 = 23) UDP table: (local port, owning pid).
fn udp_table(family: u32) -> Vec<(u16, u32)> {
    // Row layouts of MIB_UDPROW_OWNER_PID / MIB_UDP6ROW_OWNER_PID: offsets of dwLocalPort and dwOwningPid.
    let (row_size, port_offset, pid_offset) = if family == 2 { (12, 4, 8) } else { (28, 20, 24) };
    let mut size: u32 = 0;
    let mut buffer: Vec<u32> = Vec::new();
    for _ in 0..3 {
        let result = unsafe {
            GetExtendedUdpTable(
                if buffer.is_empty() { std::ptr::null_mut() } else { buffer.as_mut_ptr() as *mut c_void },
                &mut size,
                0,
                family,
                UDP_TABLE_OWNER_PID,
                0,
            )
        };
        if result == 0 && !buffer.is_empty() {
            break;
        }
        // ERROR_INSUFFICIENT_BUFFER: grow (with margin, the table can grow between the two calls) and retry.
        buffer = vec![0u32; (size as usize).div_ceil(4) + 64];
        size = (buffer.len() * 4) as u32;
    }
    if buffer.is_empty() {
        return Vec::new();
    }
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, buffer.len() * 4) };
    let count = u32::from_ne_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let mut rows = Vec::with_capacity(count);
    for i in 0..count {
        let row = 4 + i * row_size;
        if row + row_size > bytes.len() {
            break;
        }
        // The port is in network byte order in the low 16 bits.
        let port = u16::from_be_bytes([bytes[row + port_offset], bytes[row + port_offset + 1]]);
        let pid = u32::from_ne_bytes(bytes[row + pid_offset..row + pid_offset + 4].try_into().unwrap());
        rows.push((port, pid));
    }
    rows
}

/// Local UDP ports owned by the given processes (IPv4 and dual-stack IPv6 sockets).
pub fn udp_ports_of(pids: &[u32]) -> Vec<u16> {
    let mut ports: HashSet<u16> = HashSet::new();
    for family in [2, 23] {
        for (port, pid) in udp_table(family) {
            if pids.contains(&pid) {
                ports.insert(port);
            }
        }
    }
    let mut ports: Vec<u16> = ports.into_iter().collect();
    ports.sort_unstable();
    ports
}

/// Local IPv4 addresses to capture on: those of the host name, plus the one of the default route.
pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = Vec::new();
    let mut push = |ip: IpAddr| {
        if let IpAddr::V4(v4) = ip {
            if !v4.is_loopback() && !v4.is_unspecified() && !v4.is_link_local() && !ips.contains(&v4) {
                ips.push(v4);
            }
        }
    };
    // The route to a public address gives the main interface (nothing is sent: UDP connect only picks a route).
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("1.1.1.1:53").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                push(addr.ip());
            }
        }
    }
    if let Some(host) = computer_name() {
        if let Ok(addrs) = (host.as_str(), 0).to_socket_addrs() {
            for addr in addrs {
                push(addr.ip());
            }
        }
    }
    ips
}

fn computer_name() -> Option<String> {
    let mut size: u32 = 256;
    let mut buffer = vec![0u16; size as usize];
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, buffer.as_mut_ptr(), &mut size) };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..size as usize]))
}

/// Promiscuous raw socket on one interface: receives every IP packet it sees (needs administrator rights).
fn open_capture_socket(ip: Ipv4Addr) -> std::io::Result<Socket> {
    const SIO_RCVALL: u32 = 0x9800_0001;
    let socket = Socket::new(Domain::IPV4, Type::RAW, Some(Protocol::from(0)))?;
    socket.bind(&SocketAddr::new(IpAddr::V4(ip), 0).into())?;
    let enable: u32 = 1;
    let mut returned: u32 = 0;
    let rc = unsafe {
        WSAIoctl(
            socket.as_raw_socket() as usize,
            SIO_RCVALL,
            &enable as *const u32 as *const c_void,
            4,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(std::io::Error::last_os_error());
    }
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    Ok(socket)
}

/// Errors a promiscuous socket raises routinely and that must not end the capture: timeouts, truncated datagrams
/// (WSAEMSGSIZE), ICMP-induced resets (WSAENETRESET, WSAECONNRESET), momentary buffer exhaustion (WSAENOBUFS).
fn is_recoverable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted
    ) || matches!(error.raw_os_error(), Some(10040) | Some(10052) | Some(10054) | Some(10055))
}

pub struct Capture {
    pub flows: Vec<FlowStat>,
    /// Interfaces whose capture socket opened: 0 means no capture at all (no administrator rights).
    pub opened: usize,
    /// Packets received before the game-port filter.
    pub raw_packets: u64,
}

/// Captures the game's UDP traffic on every local interface for `window`.
pub fn capture(game_ports: &[u16], window: Duration) -> Capture {
    let ports: HashSet<u16> = game_ports.iter().copied().collect();
    let ips = local_ipv4s();
    let aggregator = Mutex::new(FlowAggregator::default());
    let opened = AtomicUsize::new(0);
    let raw_packets = AtomicU64::new(0);
    let start = Instant::now();
    std::thread::scope(|scope| {
        for ip in ips {
            let (ports, aggregator, opened, raw_packets) = (&ports, &aggregator, &opened, &raw_packets);
            scope.spawn(move || {
                let socket = match open_capture_socket(ip) {
                    Ok(socket) => socket,
                    Err(error) => {
                        crate::log(&format!("capture socket on {ip} failed: {error}"));
                        return;
                    }
                };
                opened.fetch_add(1, Ordering::Relaxed);
                let mut buffer = [MaybeUninit::<u8>::uninit(); 65_535];
                while start.elapsed() < window {
                    match socket.recv(&mut buffer) {
                        Ok(0) => {}
                        Ok(len) => {
                            raw_packets.fetch_add(1, Ordering::Relaxed);
                            // SAFETY: recv initialised the first `len` bytes; MaybeUninit<u8> has the layout of u8.
                            let data = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, len) };
                            if let Some((local, remote_ip, remote_port, inbound)) = parse_game_packet(data, ports) {
                                aggregator.lock().unwrap().observe(local, &remote_ip, remote_port, len, inbound);
                            }
                        }
                        Err(error) if is_recoverable(&error) => {}
                        Err(error) => {
                            crate::log(&format!("capture on {ip} stopped: {error}"));
                            break;
                        }
                    }
                }
            });
        }
    });
    let flows = aggregator.into_inner().unwrap().take_sorted();
    Capture { flows, opened: opened.into_inner(), raw_packets: raw_packets.into_inner() }
}

/// Whether this process runs with administrator rights.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let mut returned: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

/// Runs this executable again with administrator rights (UAC prompt) and waits for it. `None` if the prompt was
/// refused or the launch failed, else the exit code.
pub fn run_elevated(args: &str) -> Option<u32> {
    let exe = std::env::current_exe().ok()?;
    let file = wide(&exe.to_string_lossy());
    let verb = wide("runas");
    let params = wide(args);
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = 0;
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return None;
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code: u32 = 1;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        Some(code)
    }
}

/// Holds a named mutex for the life of the process; `None` if another instance already holds it.
pub fn single_instance(name: &str) -> Option<HANDLE> {
    let name = wide(name);
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            if !handle.is_null() {
                CloseHandle(handle);
            }
            return None;
        }
        Some(handle)
    }
}

/// Lets `println!` reach the console the program was started from (it is a GUI-subsystem program).
pub fn attach_parent_console() {
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub const MB_OK: u32 = 0x0;
pub const MB_YESNO: u32 = 0x4;
pub const MB_YESNOCANCEL: u32 = 0x3;
pub const MB_ICONERROR: u32 = 0x10;
pub const MB_ICONQUESTION: u32 = 0x20;
pub const MB_ICONINFORMATION: u32 = 0x40;
pub const IDYES: i32 = 6;
pub const IDNO: i32 = 7;

pub fn message_box(text: &str, flags: u32) -> i32 {
    let text = wide(text);
    let caption = wide("sot-server");
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), flags) }
}
