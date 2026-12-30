//! The network that tells whose face it is, in a library of its own (os-builder/build-facenet.sh):
//! the same answers as [`rten`] gives, about three times sooner. An image without it still works.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

pub const PLACE: &str = "/usr/lib/favoros/facenet";
const NET: [(&str, u64); 2] = [("auraface.param", 13_652), ("auraface.bin", 130_475_808)];
/// More of them gain nothing.
const THREADS: usize = 4;

type Load = unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> *mut c_void;
type Read = unsafe extern "C" fn(*mut c_void, *const f32, *mut f32, c_int) -> c_int;
type Free = unsafe extern "C" fn(*mut c_void);

pub struct Fast {
    net: NonNull<c_void>,
    read: Read,
    free: Free,
}

// SAFETY: a loaded network is only read; every call of `facenet_read` has working memory of its own.
unsafe impl Send for Fast {}
unsafe impl Sync for Fast {}

impl Fast {
    pub fn load(dir: &Path) -> Result<Self, String> {
        for (name, size) in NET {
            if !std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() == size) {
                return Err(format!("no {name}"));
            }
        }
        let c = |name: &str| CString::new(dir.join(name).as_os_str().as_bytes()).map_err(|e| e.to_string());
        let (lib, param, bin) = (c("libfavor-facenet.so")?, c(NET[0].0)?, c(NET[1].0)?);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(THREADS);
        // SAFETY: a library of the system with exactly these three functions (os-builder/facenet/facenet.cpp); it is
        // never closed, so the functions stay.
        unsafe {
            let handle = libc::dlopen(lib.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                let e = libc::dlerror();
                return Err(if e.is_null() { "no library".into() } else { CStr::from_ptr(e).to_string_lossy().into_owned() });
            }
            let find = |name: &CStr| NonNull::new(libc::dlsym(handle, name.as_ptr())).ok_or(format!("no {name:?}"));
            let load: Load = std::mem::transmute(find(c"facenet_load")?.as_ptr());
            let read: Read = std::mem::transmute(find(c"facenet_read")?.as_ptr());
            let free: Free = std::mem::transmute(find(c"facenet_free")?.as_ptr());
            let net = NonNull::new(load(param.as_ptr(), bin.as_ptr(), threads as c_int)).ok_or("the network does not load")?;
            Ok(Self { net, read, free })
        }
    }

    /// The numbers of a face: three planes of 112 x 112 dots, from -1 to 1, red first.
    pub fn read(&self, planes: &[f32]) -> Result<Vec<f32>, String> {
        assert_eq!(planes.len(), 3 * 112 * 112);
        let mut out = vec![0.0f32; 512];
        // SAFETY: both have the lengths that `facenet_read` goes by.
        let r = unsafe { (self.read)(self.net.as_ptr(), planes.as_ptr(), out.as_mut_ptr(), out.len() as c_int) };
        if r == 0 && out.iter().all(|x| x.is_finite()) { Ok(out) } else { Err("the network gave no answer".into()) }
    }
}

impl Drop for Fast {
    fn drop(&mut self) {
        // SAFETY: made by `facenet_load`, and nobody else has it.
        unsafe { (self.free)(self.net.as_ptr()) }
    }
}
