//! Windows: the system's own WinUSB driver. Most loaders ask Windows for it themselves; for the others
//! `put_driver` chooses the same driver that came with Windows, so nothing is downloaded or signed here.

use std::ffi::c_void;
use std::io;
use std::os::windows::process::CommandExt;
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Usb::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::{Found, Link, Reach};

/// The interface of Android devices, as Google's driver names it: {F72FE0D4-CBCB-407D-8814-9ED673D0DD6B}.
const ANDROID: GUID = GUID::from_u128(0xf72fe0d4_cbcb_407d_8814_9ed673d0dd6b);
const ANDROID_TEXT: &str = "{F72FE0D4-CBCB-407D-8814-9ED673D0DD6B}";
/// The class «USB devices»: {88BAE032-5A81-49F0-BC3D-A4FF138216D6}.
const USB_DEVICES: &str = "{88BAE032-5A81-49F0-BC3D-A4FF138216D6}";
const LOADER: &str = "USB\\CLASS_FF&SUBCLASS_42&PROT_03";
/// What the driver for any device is called inside winusb.inf, in every language of Windows.
const ANY_WINUSB: &str = "USB\\MS_COMP_WINUSB";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn text(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

fn texts(w: &[u16]) -> Vec<String> {
    w.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

struct Set(HDEVINFO);

impl Drop for Set {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..unsafe { std::mem::zeroed() } }
}

impl Set {
    fn present() -> Option<Set> {
        let h = unsafe { SetupDiGetClassDevsW(null(), wide("USB").as_ptr(), null_mut(), DIGCF_PRESENT | DIGCF_ALLCLASSES) };
        (h != INVALID_HANDLE_VALUE as HDEVINFO).then_some(Set(h))
    }

    fn all(&self) -> Vec<SP_DEVINFO_DATA> {
        let one = |i| {
            let mut d = info();
            (unsafe { SetupDiEnumDeviceInfo(self.0, i, &mut d) } != 0).then_some(d)
        };
        (0..).map_while(one).collect()
    }

    fn property(&self, d: &SP_DEVINFO_DATA, what: SETUP_DI_REGISTRY_PROPERTY) -> Vec<String> {
        let mut b = [0u16; 2048];
        let ok = unsafe { SetupDiGetDeviceRegistryPropertyW(self.0, d, what, null_mut(), b.as_mut_ptr().cast(), (b.len() * 2) as u32, null_mut()) };
        if ok != 0 { texts(&b) } else { vec![] }
    }

    fn id(&self, d: &SP_DEVINFO_DATA) -> Option<String> {
        let mut b = [0u16; 512];
        (unsafe { SetupDiGetDeviceInstanceIdW(self.0, d, b.as_mut_ptr(), b.len() as u32, null_mut()) } != 0).then(|| text(&b))
    }

    /// The interfaces the driver opens for programs, from the device's own settings.
    fn interfaces(&self, d: &SP_DEVINFO_DATA) -> Vec<GUID> {
        let mut out = vec![ANDROID];
        let key = unsafe { SetupDiOpenDevRegKey(self.0, d, DICS_FLAG_GLOBAL, 0, DIREG_DEV, KEY_READ) };
        if key == INVALID_HANDLE_VALUE as HKEY {
            return out;
        }
        for name in ["DeviceInterfaceGUIDs", "DeviceInterfaceGUID"] {
            let (mut b, mut n) = ([0u16; 512], 1022u32);
            if unsafe { RegQueryValueExW(key, wide(name).as_ptr(), null(), null_mut(), b.as_mut_ptr().cast(), &mut n) } == ERROR_SUCCESS {
                out.extend(texts(&b).iter().filter_map(|t| guid(t)));
            }
        }
        unsafe { RegCloseKey(key) };
        out
    }

    /// The address a program opens the device at.
    fn path(&self, d: &SP_DEVINFO_DATA) -> Option<Vec<u16>> {
        let id = wide(&self.id(d)?);
        self.interfaces(d).iter().find_map(|g| {
            let mut b = [0u16; 1024];
            let r = unsafe { CM_Get_Device_Interface_ListW(g, id.as_ptr(), b.as_mut_ptr(), b.len() as u32, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) };
            (r == CR_SUCCESS && b[0] != 0).then(|| wide(&text(&b)))
        })
    }

    fn loader(&self, d: &SP_DEVINFO_DATA) -> bool {
        self.property(d, SPDRP_COMPATIBLEIDS).iter().any(|c| c.eq_ignore_ascii_case(LOADER))
    }
}

/// «{88BAE032-5A81-49F0-BC3D-A4FF138216D6}»
fn guid(t: &str) -> Option<GUID> {
    let t = t.trim().strip_prefix('{')?.strip_suffix('}')?;
    let shape = t.len() == 36 && t.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
    shape.then(|| u128::from_str_radix(&t.replace('-', ""), 16).ok().map(GUID::from_u128))?
}

pub fn list() -> Vec<Found> {
    let Some(set) = Set::present() else { return vec![] };
    let mut out: Vec<Found> = set.all().iter().filter(|d| set.loader(d))
        .filter_map(|d| {
            let reach = if set.path(d).is_some() { Reach::Open } else { Reach::NoDriver };
            Some(Found { id: set.id(d)?, reach })
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn near() -> bool {
    let ours = |id: String| ["VID_2717", "VID_18D1", "VID_05C6"].iter().any(|v| id.to_ascii_uppercase().contains(v));
    Set::present().is_some_and(|s| s.all().iter().any(|d| s.id(d).is_some_and(ours)))
}

fn failed(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

/// Starts this program once more with the rights of an administrator (Windows asks the person) for one
/// thing: the driver of this device.
pub fn give_access(found: &Found) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if found.id.contains(['"', ' ']) {
        return Err("a wrong name of a device".into());
    }
    let (verb, file, args) = (wide("runas"), wide(&me.to_string_lossy()), wide(&format!("--driver {}", found.id)));
    let mut e: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    e.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    e.fMask = SEE_MASK_NOCLOSEPROCESS;
    (e.lpVerb, e.lpFile, e.lpParameters, e.nShow) = (verb.as_ptr(), file.as_ptr(), args.as_ptr(), SW_HIDE as i32);
    if unsafe { ShellExecuteExW(&mut e) } == 0 || e.hProcess.is_null() {
        return Err(failed("Windows"));
    }
    let mut code = 1;
    unsafe {
        WaitForSingleObject(e.hProcess, INFINITE);
        GetExitCodeProcess(e.hProcess, &mut code);
        CloseHandle(e.hProcess);
    }
    if code == 0 { Ok(()) } else { Err(format!("Windows: {}", io::Error::from_raw_os_error(code as i32))) }
}

/// In the process with the rights: puts WinUSB, which every Windows since 8 has, on a device in the mode
/// of its boot loader and on nothing else.
pub fn put_driver(id: &str) -> Result<(), u32> {
    let last = || unsafe { GetLastError() }.max(1);
    let set = Set::present().ok_or_else(last)?;
    let mut d = *set.all().iter().find(|d| set.id(d).is_some_and(|i| i.eq_ignore_ascii_case(id)) && set.loader(d)).ok_or(ERROR_NOT_FOUND)?;
    unsafe {
        // Under this name the programs find it afterwards.
        let key = SetupDiCreateDevRegKeyW(set.0, &d, DICS_FLAG_GLOBAL, 0, DIREG_DEV, null(), null());
        if key == INVALID_HANDLE_VALUE as HKEY {
            return Err(last());
        }
        let mut names = wide(ANDROID_TEXT);
        names.push(0);
        let r = RegSetValueExW(key, wide("DeviceInterfaceGUIDs").as_ptr(), 0, REG_MULTI_SZ, names.as_ptr().cast(), (names.len() * 2) as u32);
        RegCloseKey(key);
        if r != ERROR_SUCCESS {
            return Err(r);
        }
        // The drivers of a class are listed for a device of that class.
        let class = wide(USB_DEVICES);
        if SetupDiSetDeviceRegistryPropertyW(set.0, &mut d, SPDRP_CLASSGUID, class.as_ptr().cast(), (class.len() * 2) as u32) == 0 {
            return Err(last());
        }
        let mut p: SP_DEVINSTALL_PARAMS_W = std::mem::zeroed();
        p.cbSize = size_of::<SP_DEVINSTALL_PARAMS_W>() as u32;
        if SetupDiGetDeviceInstallParamsW(set.0, &d, &mut p) == 0 {
            return Err(last());
        }
        p.Flags |= DI_ENUMSINGLEINF;
        p.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        let n = GetWindowsDirectoryW(p.DriverPath.as_mut_ptr(), 200) as usize;
        for (to, c) in p.DriverPath[n..].iter_mut().zip(wide("\\inf\\winusb.inf")) {
            *to = c;
        }
        if SetupDiSetDeviceInstallParamsW(set.0, &d, &p) == 0 || SetupDiBuildDriverInfoList(set.0, &mut d, SPDIT_CLASSDRIVER) == 0 {
            return Err(last());
        }
        let mut chosen = None;
        for i in 0.. {
            let mut v: SP_DRVINFO_DATA_V2_W = std::mem::zeroed();
            v.cbSize = size_of::<SP_DRVINFO_DATA_V2_W>() as u32;
            if SetupDiEnumDriverInfoW(set.0, &d, SPDIT_CLASSDRIVER, i, &mut v) == 0 {
                break;
            }
            // The names of the hardware follow the structure.
            let mut room = [0u64; 1024];
            let detail = room.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
            (*detail).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
            SetupDiGetDriverInfoDetailW(set.0, &d, &v, detail, size_of_val(&room) as u32, null_mut());
            let from = std::mem::offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID);
            let names = std::slice::from_raw_parts(room.as_ptr().cast::<u8>().add(from).cast::<u16>(), (size_of_val(&room) - from) / 2);
            if texts(names).iter().any(|t| t.eq_ignore_ascii_case(ANY_WINUSB)) {
                chosen = Some(v);
                break;
            }
        }
        let mut v = chosen.ok_or(ERROR_FILE_NOT_FOUND)?;
        let mut again = 0;
        if SetupDiSetSelectedDriverW(set.0, &mut d, &mut v) == 0 || DiInstallDevice(null_mut(), set.0, &d, &v, 0, &mut again) == 0 {
            return Err(last());
        }
    }
    Ok(())
}

pub struct Pipes {
    file: HANDLE,
    usb: WINUSB_INTERFACE_HANDLE,
    input: u8,
    output: u8,
}

pub fn open(id: &str) -> io::Result<Pipes> {
    let gone = || io::Error::from(io::ErrorKind::NotFound);
    let set = Set::present().ok_or_else(gone)?;
    let path = set.all().iter().find(|d| set.id(d).as_deref() == Some(id)).and_then(|d| set.path(d)).ok_or_else(gone)?;
    unsafe {
        let file = CreateFileW(path.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED, null_mut());
        if file == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut usb = null_mut();
        if WinUsb_Initialize(file, &mut usb) == 0 {
            let e = io::Error::last_os_error();
            CloseHandle(file);
            return Err(e);
        }
        let mut p = Pipes { file, usb, input: 0, output: 0 };
        for i in 0..8 {
            let mut one: WINUSB_PIPE_INFORMATION = std::mem::zeroed();
            if WinUsb_QueryPipe(usb, 0, i, &mut one) == 0 {
                break;
            }
            if one.PipeType == UsbdPipeTypeBulk {
                let end = if one.PipeId & 0x80 != 0 { &mut p.input } else { &mut p.output };
                if *end == 0 {
                    *end = one.PipeId;
                }
            }
        }
        if p.input == 0 || p.output == 0 { Err(gone()) } else { Ok(p) }
    }
}

impl Pipes {
    fn patience(&self, pipe: u8, wait: Duration) -> io::Result<()> {
        let ms = wait.as_millis() as u32;
        let ok = unsafe { WinUsb_SetPipePolicy(self.usb, pipe, PIPE_TRANSFER_TIMEOUT, 4, (&ms as *const u32).cast::<c_void>()) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
}

impl Link for Pipes {
    fn send(&mut self, mut data: &[u8], wait: Duration) -> io::Result<()> {
        self.patience(self.output, wait)?;
        while !data.is_empty() {
            let mut done = 0;
            let n = data.len().min(1 << 20) as u32;
            if unsafe { WinUsb_WritePipe(self.usb, self.output, data.as_ptr(), n, &mut done, null_mut()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if done == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            data = &data[done as usize..];
        }
        Ok(())
    }

    fn receive(&mut self, into: &mut [u8], wait: Duration) -> io::Result<usize> {
        self.patience(self.input, wait)?;
        let mut done = 0;
        if unsafe { WinUsb_ReadPipe(self.usb, self.input, into.as_mut_ptr(), into.len() as u32, &mut done, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(done as usize)
    }
}

impl Drop for Pipes {
    fn drop(&mut self) {
        unsafe {
            WinUsb_Free(self.usb);
            CloseHandle(self.file);
        }
    }
}

/// Opens a page in the browser of the person.
pub fn browse(url: &str) {
    let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_interfaces() {
        let g = guid(ANDROID_TEXT).unwrap();
        assert_eq!((g.data1, g.data2, g.data3, g.data4), (ANDROID.data1, ANDROID.data2, ANDROID.data3, ANDROID.data4));
        for bad in ["", "{}", "F72FE0D4-CBCB-407D-8814-9ED673D0DD6B", "{F72FE0D4-CBCB-407D-8814-9ED673D0DD6}"] {
            assert!(guid(bad).is_none(), "{bad}");
        }
        assert_eq!(texts(&wide("A\0B\0")), ["A", "B"]);
    }

    /// What this computer has on USB: `-- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn what_is_there() {
        let set = Set::present().unwrap();
        for d in set.all() {
            println!("{:?} {:?} {:?}", set.id(&d), set.property(&d, SPDRP_SERVICE), set.property(&d, SPDRP_COMPATIBLEIDS));
        }
        println!("{:?}, near: {}", list(), near());
    }
}
