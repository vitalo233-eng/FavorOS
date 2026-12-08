//! Rust client & ABI bindings for the FavorOS Linux kernel module (`favor_nt.ko` / `/dev/favor_nt`).
//!
//! Uses direct `ioctl` + zero-syscall `mmap` telemetry when `/dev/favor_nt` is
//! loaded in the Linux kernel, and transparently falls back to an identical
//! in-memory implementation on development hosts without root/kmod loaded.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::mem::size_of;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub const FAVOR_NT_DEVICE_PATH: &str = "/dev/favor_nt";
pub const FAVOR_NT_SHM_MAGIC: u32 = 0x574E_5431; // "WNT1"
pub const FAVOR_NT_API_VERSION: u32 = 1;

pub const FAVOR_NT_KEY_MAX: usize = 256;
pub const FAVOR_NT_VAL_MAX: usize = 128;
pub const FAVOR_NT_DATA_MAX: usize = 512;
pub const FAVOR_NT_PIPE_NAME: usize = 128;
pub const FAVOR_NT_PIPE_IO: usize = 1024;
pub const FAVOR_PIPE_NONBLOCK: u32 = 1 << 0;

#[derive(Debug, Error)]
pub enum NtError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("registry key or value not found")]
    NotFound,
    #[error("object already exists")]
    AlreadyExists,
    #[error("invalid NT handle: {0}")]
    InvalidHandle(u32),
    #[error("operation would block")]
    WouldBlock,
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u32)]
pub enum RegHive {
    Hklm = 0,
    Hkcu = 1,
    Hkcr = 2,
    Hku = 3,
}

impl RegHive {
    pub fn short_name(self) -> &'static str {
        match self {
            RegHive::Hklm => "HKLM",
            RegHive::Hkcu => "HKCU",
            RegHive::Hkcr => "HKCR",
            RegHive::Hku => "HKU",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegValue {
    Sz(String),
    Dword(u32),
    Qword(u64),
    Binary(Vec<u8>),
}

impl RegValue {
    pub fn type_code(&self) -> u32 {
        match self {
            RegValue::Sz(_) => 1,
            RegValue::Binary(_) => 3,
            RegValue::Dword(_) => 4,
            RegValue::Qword(_) => 11,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            RegValue::Sz(_) => "REG_SZ",
            RegValue::Binary(_) => "REG_BINARY",
            RegValue::Dword(_) => "REG_DWORD",
            RegValue::Qword(_) => "REG_QWORD",
        }
    }

    pub fn display_value(&self) -> String {
        match self {
            RegValue::Sz(s) => s.clone(),
            RegValue::Dword(v) => format!("0x{v:08x} ({v})"),
            RegValue::Qword(v) => format!("0x{v:016x} ({v})"),
            RegValue::Binary(b) => format!("{} байт", b.len()),
        }
    }

    fn to_raw_bytes(&self) -> Vec<u8> {
        match self {
            RegValue::Sz(s) => {
                let mut v = s.as_bytes().to_vec();
                v.push(0);
                v
            }
            RegValue::Dword(d) => d.to_le_bytes().to_vec(),
            RegValue::Qword(q) => q.to_le_bytes().to_vec(),
            RegValue::Binary(b) => b.clone(),
        }
    }

    fn from_raw(reg_type: u32, raw: &[u8]) -> Self {
        match reg_type {
            1 => {
                let trimmed = raw
                    .iter()
                    .position(|&b| b == 0)
                    .map(|p| &raw[..p])
                    .unwrap_or(raw);
                RegValue::Sz(String::from_utf8_lossy(trimmed).into_owned())
            }
            4 if raw.len() >= 4 => {
                RegValue::Dword(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
            11 if raw.len() >= 8 => RegValue::Qword(u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ])),
            _ => RegValue::Binary(raw.to_vec()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegEntrySnapshot {
    pub hive: RegHive,
    pub key_path: String,
    pub value_name: String,
    pub value: RegValue,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct NtTelemetry {
    pub kernel_accelerated: bool,
    pub api_version: u32,
    pub reg_entries: u64,
    pub reg_lookups: u64,
    pub reg_writes: u64,
    pub pipe_count: u64,
    pub pipe_messages: u64,
    pub handles_open: u64,
}

// ---------- Exact C UAPI Structs matching kernel/favor_nt/favor_nt_uapi.h ----------

#[repr(C)]
struct FavorNtShmStatsRaw {
    magic: u32,
    api_version: u32,
    reg_entries: AtomicU64,
    reg_lookups: AtomicU64,
    reg_writes: AtomicU64,
    pipe_count: AtomicU64,
    pipe_messages: AtomicU64,
    handles_open: AtomicU64,
}

#[repr(C)]
struct FavorNtRegOp {
    hive: u32,
    reg_type: u32,
    data_len: u32,
    flags: u32,
    key_path: [u8; FAVOR_NT_KEY_MAX],
    value_name: [u8; FAVOR_NT_VAL_MAX],
    data: [u8; FAVOR_NT_DATA_MAX],
}

#[repr(C)]
struct FavorNtPipeOpen {
    name: [u8; FAVOR_NT_PIPE_NAME],
    out_handle: u32,
    flags: u32,
}

#[repr(C)]
struct FavorNtPipeIo {
    handle: u32,
    len: u32,
    flags: u32,
    reserved: u32,
    data: [u8; FAVOR_NT_PIPE_IO],
}

#[repr(C)]
struct FavorNtCloseHandle {
    handle: u32,
}

const fn ioc(dir: u32, magic: u8, nr: u8, size: usize) -> libc::c_ulong {
    (((dir as u64) << 30)
        | (((size as u64) & 0x3FFF) << 16)
        | ((magic as u64) << 8)
        | (nr as u64)) as libc::c_ulong
}

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const FAVOR_NT_IOC_REG_SET: libc::c_ulong =
    ioc(IOC_WRITE, b'W', 0x01, size_of::<FavorNtRegOp>());
const FAVOR_NT_IOC_REG_GET: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'W', 0x02, size_of::<FavorNtRegOp>());
const FAVOR_NT_IOC_REG_DEL: libc::c_ulong =
    ioc(IOC_WRITE, b'W', 0x03, size_of::<FavorNtRegOp>());
const FAVOR_NT_IOC_PIPE_CREATE: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'W', 0x10, size_of::<FavorNtPipeOpen>());
const FAVOR_NT_IOC_PIPE_OPEN: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'W', 0x11, size_of::<FavorNtPipeOpen>());
const FAVOR_NT_IOC_PIPE_SEND: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'W', 0x12, size_of::<FavorNtPipeIo>());
const FAVOR_NT_IOC_PIPE_RECV: libc::c_ulong =
    ioc(IOC_READ | IOC_WRITE, b'W', 0x13, size_of::<FavorNtPipeIo>());
const FAVOR_NT_IOC_CLOSE_HANDLE: libc::c_ulong =
    ioc(IOC_WRITE, b'W', 0x20, size_of::<FavorNtCloseHandle>());

struct KernelDevice {
    file: File,
    shm_ptr: *const FavorNtShmStatsRaw,
    shm_len: usize,
}

// SAFETY: File descriptor and read-only mmap telemetry page are thread-safe to transfer.
unsafe impl Send for KernelDevice {}

impl Drop for KernelDevice {
    fn drop(&mut self) {
        if !self.shm_ptr.is_null() {
            unsafe {
                libc::munmap(self.shm_ptr as *mut libc::c_void, self.shm_len);
            }
        }
    }
}

struct FallbackState {
    registry: BTreeMap<(RegHive, String, String), RegEntrySnapshot>,
    pipes: BTreeMap<String, VecDeque<u8>>,
    handles: BTreeMap<u32, String>,
    next_handle: u32,
    reg_lookups: u64,
    reg_writes: u64,
    pipe_messages: u64,
}

impl FallbackState {
    fn new_seeded() -> Self {
        let mut s = Self {
            registry: BTreeMap::new(),
            pipes: BTreeMap::new(),
            handles: BTreeMap::new(),
            next_handle: 1,
            reg_lookups: 0,
            reg_writes: 0,
            pipe_messages: 0,
        };
        let defaults = [
            (
                RegHive::Hklm,
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                "ProductName",
                RegValue::Sz("FavorOS 11 (Linux NT Kernel)".into()),
            ),
            (
                RegHive::Hklm,
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                "CurrentBuildNumber",
                RegValue::Sz("26100".into()),
            ),
            (
                RegHive::Hklm,
                r"SOFTWARE\FavorOS",
                "Version",
                RegValue::Sz("0.3.0".into()),
            ),
            (
                RegHive::Hklm,
                r"SOFTWARE\FavorOS\Graphics",
                "DirectX12Backend",
                RegValue::Sz("VKD3D-Proton (Vulkan)".into()),
            ),
            (
                RegHive::Hklm,
                r"SOFTWARE\FavorOS\Graphics",
                "DirectX11Backend",
                RegValue::Sz("DXVK (Vulkan)".into()),
            ),
            (
                RegHive::Hklm,
                r"SYSTEM\CurrentControlSet\Control\Session Manager",
                "FavorOSKernel",
                RegValue::Sz("linux-ntsync-favor_nt".into()),
            ),
            (
                RegHive::Hkcu,
                r"Environment",
                "Path",
                RegValue::Sz(r"C:\Windows\System32;C:\Windows;C:\Program Files".into()),
            ),
            (
                RegHive::Hkcu,
                r"Software\FavorOS\Desktop",
                "CasefoldDriveC",
                RegValue::Dword(1),
            ),
        ];
        for (hive, key, val, data) in defaults {
            let k = (hive, key.to_ascii_lowercase(), val.to_ascii_lowercase());
            s.registry.insert(
                k,
                RegEntrySnapshot {
                    hive,
                    key_path: key.to_string(),
                    value_name: val.to_string(),
                    value: data,
                },
            );
            s.reg_writes += 1;
        }
        s
    }
}

/// High-level client to FavorOS's in-kernel NT accelerator (`/dev/favor_nt`),
/// seamlessly falling back to an identical local store when the kmod isn't loaded.
pub struct FavorNtClient {
    kernel: Option<KernelDevice>,
    mirror: FallbackState,
}

impl FavorNtClient {
    /// Connects to `/dev/favor_nt` if available, otherwise initializes the compatible fallback.
    pub fn connect() -> Self {
        let kernel = try_open_kernel_device(Path::new(FAVOR_NT_DEVICE_PATH));
        Self {
            kernel,
            mirror: FallbackState::new_seeded(),
        }
    }

    /// Creates a pure local instance (for deterministic unit testing).
    pub fn new_local() -> Self {
        Self {
            kernel: None,
            mirror: FallbackState::new_seeded(),
        }
    }

    pub fn is_kernel_accelerated(&self) -> bool {
        self.kernel.is_some()
    }

    /// Reads zero-syscall `mmap` kernel telemetry (or local fallback counters).
    pub fn telemetry(&self) -> NtTelemetry {
        if let Some(ref dev) = self.kernel {
            if !dev.shm_ptr.is_null() {
                // SAFETY: Valid read-only mmap page verified against FAVOR_NT_SHM_MAGIC.
                let stats = unsafe { &*dev.shm_ptr };
                return NtTelemetry {
                    kernel_accelerated: true,
                    api_version: stats.api_version,
                    reg_entries: stats.reg_entries.load(Ordering::Relaxed),
                    reg_lookups: stats.reg_lookups.load(Ordering::Relaxed),
                    reg_writes: stats.reg_writes.load(Ordering::Relaxed),
                    pipe_count: stats.pipe_count.load(Ordering::Relaxed),
                    pipe_messages: stats.pipe_messages.load(Ordering::Relaxed),
                    handles_open: stats.handles_open.load(Ordering::Relaxed),
                };
            }
        }
        NtTelemetry {
            kernel_accelerated: false,
            api_version: FAVOR_NT_API_VERSION,
            reg_entries: self.mirror.registry.len() as u64,
            reg_lookups: self.mirror.reg_lookups,
            reg_writes: self.mirror.reg_writes,
            pipe_count: self.mirror.pipes.len() as u64,
            pipe_messages: self.mirror.pipe_messages,
            handles_open: self.mirror.handles.len() as u64,
        }
    }

    pub fn reg_set(
        &mut self,
        hive: RegHive,
        key_path: &str,
        value_name: &str,
        value: RegValue,
    ) -> Result<(), NtError> {
        let raw = value.to_raw_bytes();
        if raw.len() > FAVOR_NT_DATA_MAX {
            return Err(NtError::InvalidArgument("registry data exceeds 512 bytes"));
        }

        if let Some(ref dev) = self.kernel {
            let mut op = make_reg_op(hive, key_path, value_name);
            op.reg_type = value.type_code();
            op.data_len = raw.len() as u32;
            op.data[..raw.len()].copy_from_slice(&raw);
            let rc = unsafe { libc::ioctl(dev.file.as_raw_fd(), FAVOR_NT_IOC_REG_SET as _, &op) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
        }

        let k = (
            hive,
            key_path.to_ascii_lowercase(),
            value_name.to_ascii_lowercase(),
        );
        self.mirror.registry.insert(
            k,
            RegEntrySnapshot {
                hive,
                key_path: key_path.to_string(),
                value_name: value_name.to_string(),
                value,
            },
        );
        self.mirror.reg_writes += 1;
        Ok(())
    }

    pub fn reg_get(
        &mut self,
        hive: RegHive,
        key_path: &str,
        value_name: &str,
    ) -> Result<RegValue, NtError> {
        if let Some(ref dev) = self.kernel {
            let mut op = make_reg_op(hive, key_path, value_name);
            let rc =
                unsafe { libc::ioctl(dev.file.as_raw_fd(), FAVOR_NT_IOC_REG_GET as _, &mut op) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
            let len = (op.data_len as usize).min(FAVOR_NT_DATA_MAX);
            return Ok(RegValue::from_raw(op.reg_type, &op.data[..len]));
        }

        self.mirror.reg_lookups += 1;
        let k = (
            hive,
            key_path.to_ascii_lowercase(),
            value_name.to_ascii_lowercase(),
        );
        self.mirror
            .registry
            .get(&k)
            .map(|e| e.value.clone())
            .ok_or(NtError::NotFound)
    }

    pub fn reg_delete(
        &mut self,
        hive: RegHive,
        key_path: &str,
        value_name: &str,
    ) -> Result<(), NtError> {
        if let Some(ref dev) = self.kernel {
            let op = make_reg_op(hive, key_path, value_name);
            let rc = unsafe { libc::ioctl(dev.file.as_raw_fd(), FAVOR_NT_IOC_REG_DEL as _, &op) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
        }

        let k = (
            hive,
            key_path.to_ascii_lowercase(),
            value_name.to_ascii_lowercase(),
        );
        self.mirror
            .registry
            .remove(&k)
            .map(|_| ())
            .ok_or(NtError::NotFound)
    }

    /// Returns a snapshot of registry entries for inspection in FavorOS System Monitor.
    pub fn list_registry_entries(&self) -> Vec<RegEntrySnapshot> {
        self.mirror.registry.values().cloned().collect()
    }

    pub fn pipe_create(&mut self, name: &str) -> Result<u32, NtError> {
        self.pipe_create_or_open(name, true)
    }

    pub fn pipe_open(&mut self, name: &str) -> Result<u32, NtError> {
        self.pipe_create_or_open(name, false)
    }

    fn pipe_create_or_open(&mut self, name: &str, create: bool) -> Result<u32, NtError> {
        if name.is_empty() {
            return Err(NtError::InvalidArgument("empty pipe name"));
        }
        if let Some(ref dev) = self.kernel {
            let mut req = FavorNtPipeOpen {
                name: [0; FAVOR_NT_PIPE_NAME],
                out_handle: 0,
                flags: 0,
            };
            copy_cstr(&mut req.name, name);
            let cmd = if create {
                FAVOR_NT_IOC_PIPE_CREATE
            } else {
                FAVOR_NT_IOC_PIPE_OPEN
            };
            let rc = unsafe { libc::ioctl(dev.file.as_raw_fd(), cmd as _, &mut req) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
            return Ok(req.out_handle);
        }

        let key = name.to_ascii_lowercase();
        if create {
            if self.mirror.pipes.contains_key(&key) {
                return Err(NtError::AlreadyExists);
            }
            self.mirror.pipes.insert(key.clone(), VecDeque::new());
        } else if !self.mirror.pipes.contains_key(&key) {
            return Err(NtError::NotFound);
        }

        let h = self.mirror.next_handle;
        self.mirror.next_handle += 1;
        self.mirror.handles.insert(h, key);
        Ok(h)
    }

    pub fn pipe_send(&mut self, handle: u32, payload: &[u8], nonblock: bool) -> Result<(), NtError> {
        if payload.is_empty() || payload.len() > FAVOR_NT_PIPE_IO {
            return Err(NtError::InvalidArgument("invalid pipe payload size"));
        }
        if let Some(ref dev) = self.kernel {
            let mut io = FavorNtPipeIo {
                handle,
                len: payload.len() as u32,
                flags: if nonblock { FAVOR_PIPE_NONBLOCK } else { 0 },
                reserved: 0,
                data: [0; FAVOR_NT_PIPE_IO],
            };
            io.data[..payload.len()].copy_from_slice(payload);
            let rc = unsafe { libc::ioctl(dev.file.as_raw_fd(), FAVOR_NT_IOC_PIPE_SEND as _, &io) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
            return Ok(());
        }

        let pipe_key = self
            .mirror
            .handles
            .get(&handle)
            .cloned()
            .ok_or(NtError::InvalidHandle(handle))?;
        let buf = self
            .mirror
            .pipes
            .get_mut(&pipe_key)
            .ok_or(NtError::InvalidHandle(handle))?;
        buf.extend(payload);
        self.mirror.pipe_messages += 1;
        Ok(())
    }

    pub fn pipe_recv(
        &mut self,
        handle: u32,
        max_len: usize,
        nonblock: bool,
    ) -> Result<Vec<u8>, NtError> {
        let cap = max_len.clamp(1, FAVOR_NT_PIPE_IO);
        if let Some(ref dev) = self.kernel {
            let mut io = FavorNtPipeIo {
                handle,
                len: cap as u32,
                flags: if nonblock { FAVOR_PIPE_NONBLOCK } else { 0 },
                reserved: 0,
                data: [0; FAVOR_NT_PIPE_IO],
            };
            let rc =
                unsafe { libc::ioctl(dev.file.as_raw_fd(), FAVOR_NT_IOC_PIPE_RECV as _, &mut io) };
            if rc < 0 {
                return Err(map_last_os_error());
            }
            let got = (io.len as usize).min(FAVOR_NT_PIPE_IO);
            return Ok(io.data[..got].to_vec());
        }

        let pipe_key = self
            .mirror
            .handles
            .get(&handle)
            .cloned()
            .ok_or(NtError::InvalidHandle(handle))?;
        let buf = self
            .mirror
            .pipes
            .get_mut(&pipe_key)
            .ok_or(NtError::InvalidHandle(handle))?;
        if buf.is_empty() {
            return Err(NtError::WouldBlock);
        }
        let n = cap.min(buf.len());
        let out: Vec<u8> = buf.drain(..n).collect();
        Ok(out)
    }

    pub fn close_handle(&mut self, handle: u32) -> Result<(), NtError> {
        if let Some(ref dev) = self.kernel {
            let req = FavorNtCloseHandle { handle };
            let rc = unsafe {
                libc::ioctl(
                    dev.file.as_raw_fd(),
                    FAVOR_NT_IOC_CLOSE_HANDLE as _,
                    &req,
                )
            };
            if rc < 0 {
                return Err(map_last_os_error());
            }
            return Ok(());
        }

        self.mirror
            .handles
            .remove(&handle)
            .map(|_| ())
            .ok_or(NtError::InvalidHandle(handle))
    }
}

fn try_open_kernel_device(path: &Path) -> Option<KernelDevice> {
    let file = OpenOptions::new().read(true).write(true).open(path).ok()?;
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize;
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            page_size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Some(KernelDevice {
            file,
            shm_ptr: ptr::null(),
            shm_len: 0,
        });
    }
    let stats_ptr = ptr as *const FavorNtShmStatsRaw;
    let valid = unsafe { (*stats_ptr).magic == FAVOR_NT_SHM_MAGIC };
    if !valid {
        unsafe { libc::munmap(ptr, page_size) };
        return None;
    }
    Some(KernelDevice {
        file,
        shm_ptr: stats_ptr,
        shm_len: page_size,
    })
}

fn make_reg_op(hive: RegHive, key_path: &str, value_name: &str) -> FavorNtRegOp {
    let mut op = FavorNtRegOp {
        hive: hive as u32,
        reg_type: 0,
        data_len: 0,
        flags: 0,
        key_path: [0; FAVOR_NT_KEY_MAX],
        value_name: [0; FAVOR_NT_VAL_MAX],
        data: [0; FAVOR_NT_DATA_MAX],
    };
    copy_cstr(&mut op.key_path, key_path);
    copy_cstr(&mut op.value_name, value_name);
    op
}

fn copy_cstr(dst: &mut [u8], src: &str) {
    let bytes = src.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
}

fn map_last_os_error() -> NtError {
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENOENT) => NtError::NotFound,
        Some(libc::EEXIST) => NtError::AlreadyExists,
        Some(libc::EBADF) => NtError::InvalidHandle(0),
        Some(libc::EAGAIN) => NtError::WouldBlock,
        _ => NtError::Io(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uapi_struct_sizes_match_c_header() {
        assert_eq!(size_of::<FavorNtShmStatsRaw>(), 56);
        assert_eq!(size_of::<FavorNtRegOp>(), 16 + 256 + 128 + 512);
        assert_eq!(size_of::<FavorNtPipeOpen>(), 128 + 8);
        assert_eq!(size_of::<FavorNtPipeIo>(), 16 + 1024);
        assert_eq!(size_of::<FavorNtCloseHandle>(), 4);
    }

    #[test]
    fn registry_is_case_insensitive_like_windows() {
        let mut nt = FavorNtClient::new_local();
        let prod = nt
            .reg_get(
                RegHive::Hklm,
                r"software\microsoft\windows nt\CURRENTVERSION",
                "productname",
            )
            .unwrap();
        assert_eq!(prod, RegValue::Sz("FavorOS 11 (Linux NT Kernel)".into()));

        nt.reg_set(
            RegHive::Hkcu,
            r"Software\MyApp",
            "RefreshRate",
            RegValue::Dword(144),
        )
        .unwrap();
        assert_eq!(
            nt.reg_get(RegHive::Hkcu, r"SOFTWARE\MYAPP", "refreshrate")
                .unwrap(),
            RegValue::Dword(144)
        );
        nt.reg_delete(RegHive::Hkcu, r"software\myapp", "RefreshRate")
            .unwrap();
        assert!(matches!(
            nt.reg_get(RegHive::Hkcu, r"Software\MyApp", "RefreshRate"),
            Err(NtError::NotFound)
        ));
    }

    #[test]
    fn named_pipe_ipc_is_case_insensitive_and_tracks_handles() {
        let mut nt = FavorNtClient::new_local();
        let server_h = nt.pipe_create(r"\Device\NamedPipe\FavorOS_Test").unwrap();
        let client_h = nt.pipe_open(r"\device\namedpipe\favoros_test").unwrap();

        nt.pipe_send(client_h, b"Hello FavorOS Kernel IPC", true)
            .unwrap();
        let msg = nt.pipe_recv(server_h, 64, true).unwrap();
        assert_eq!(msg, b"Hello FavorOS Kernel IPC");

        let stats = nt.telemetry();
        assert_eq!(stats.pipe_count, 1);
        assert_eq!(stats.pipe_messages, 1);
        assert_eq!(stats.handles_open, 2);

        nt.close_handle(client_h).unwrap();
        nt.close_handle(server_h).unwrap();
        assert_eq!(nt.telemetry().handles_open, 0);
    }
}
