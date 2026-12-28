//! LADSPA 1.1 interface (`ladspa_descriptor`), as PipeWire's filter-chain loads it: one sound
//! in, one out, one control.

use std::ffi::{c_char, c_int, c_ulong, c_void};

use crate::worker::Denoiser;

type Handle = *mut c_void;

/// Input | audio, output | audio, input | control.
static PORTS: [c_int; 3] = [0x1 | 0x8, 0x2 | 0x8, 0x1 | 0x4];
/// Bounded below and above, the maximum by default.
static HINTS: [RangeHint; 3] = [
    RangeHint { hint: 0, lower: 0.0, upper: 0.0 },
    RangeHint { hint: 0, lower: 0.0, upper: 0.0 },
    RangeHint { hint: 0x1 | 0x2 | 0x140, lower: 0.0, upper: 1.0 },
];
static NAMES: Names = Names([c"In".as_ptr(), c"Out".as_ptr(), c"strength".as_ptr()]);

struct Names([*const c_char; 3]);
// SAFETY: pointers to constants.
unsafe impl Sync for Names {}

#[repr(C)]
struct RangeHint {
    hint: c_int,
    lower: f32,
    upper: f32,
}

#[repr(C)]
pub struct Descriptor {
    unique_id: c_ulong,
    label: *const c_char,
    properties: c_int,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    port_count: c_ulong,
    port_descriptors: *const c_int,
    port_names: *const *const c_char,
    port_range_hints: *const RangeHint,
    implementation_data: *mut c_void,
    instantiate: unsafe extern "C" fn(*const Descriptor, c_ulong) -> Handle,
    connect_port: unsafe extern "C" fn(Handle, c_ulong, *mut f32),
    activate: Option<unsafe extern "C" fn(Handle)>,
    run: unsafe extern "C" fn(Handle, c_ulong),
    run_adding: Option<unsafe extern "C" fn(Handle, c_ulong)>,
    set_run_adding_gain: Option<unsafe extern "C" fn(Handle, f32)>,
    deactivate: Option<unsafe extern "C" fn(Handle)>,
    cleanup: unsafe extern "C" fn(Handle),
}
// SAFETY: read-only, all pointers are to constants.
unsafe impl Sync for Descriptor {}

static DESCRIPTOR: Descriptor = Descriptor {
    unique_id: 0x46A0_0003,
    label: c"favor_denoise".as_ptr(),
    // Hard real time: the net works in a thread of its own.
    properties: 0x4,
    name: c"FavorOS noise suppression (DeepFilterNet)".as_ptr(),
    maker: c"FavorOS".as_ptr(),
    copyright: c"GPL-3.0-or-later".as_ptr(),
    port_count: 3,
    port_descriptors: PORTS.as_ptr(),
    port_names: NAMES.0.as_ptr(),
    port_range_hints: HINTS.as_ptr(),
    implementation_data: std::ptr::null_mut(),
    instantiate,
    connect_port,
    activate: None,
    run,
    run_adding: None,
    set_run_adding_gain: None,
    deactivate: None,
    cleanup,
};

struct Instance {
    /// None at a rate the net does not know: the sound goes through as it is.
    net: Option<Denoiser>,
    ports: [*mut f32; 3],
}

unsafe extern "C" fn instantiate(_: *const Descriptor, rate: c_ulong) -> Handle {
    let net = (rate == crate::RATE as c_ulong)
        .then(|| Denoiser::new(crate::model(), std::env::var_os(crate::METERS_VARIABLE).map(Into::into)))
        .flatten();
    Box::into_raw(Box::new(Instance { net, ports: [std::ptr::null_mut(); 3] })) as Handle
}

unsafe extern "C" fn connect_port(h: Handle, port: c_ulong, data: *mut f32) {
    // SAFETY: `h` came from `instantiate`.
    let inst = unsafe { &mut *(h as *mut Instance) };
    if let Some(p) = inst.ports.get_mut(port as usize) {
        *p = data;
    }
}

unsafe extern "C" fn run(h: Handle, count: c_ulong) {
    // SAFETY: `h` came from `instantiate`.
    let inst = unsafe { &mut *(h as *mut Instance) };
    let [from, to, strength] = inst.ports;
    let n = count as usize;
    if to.is_null() {
        return;
    }
    // SAFETY: the host gives `count` samples on each connected sound port and one value on the
    // control; input and output may be the same memory, so nothing is borrowed until it is copied.
    let out = unsafe {
        if from.is_null() {
            std::ptr::write_bytes(to, 0, n);
        } else {
            std::ptr::copy(from, to, n);
        }
        std::slice::from_raw_parts_mut(to, n)
    };
    if let Some(net) = &mut inst.net {
        if !strength.is_null() {
            // SAFETY: as above.
            net.set_strength(unsafe { *strength });
        }
        net.run(out);
    }
}

unsafe extern "C" fn cleanup(h: Handle) {
    if !h.is_null() {
        // SAFETY: `h` came from `instantiate` and is freed once.
        drop(unsafe { Box::from_raw(h as *mut Instance) });
    }
}

/// LADSPA entry point.
///
/// # Safety
/// Called by the host; returns a pointer valid for the life of the process.
#[no_mangle]
pub unsafe extern "C" fn ladspa_descriptor(index: c_ulong) -> *const Descriptor {
    if index == 0 {
        &DESCRIPTOR
    } else {
        std::ptr::null()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without the model the microphone still works, only with its noise.
    #[test]
    fn without_the_model_the_sound_goes_through() {
        // SAFETY: exercising the C interface as a host would.
        unsafe {
            std::env::set_var(crate::MODEL_VARIABLE, "/nonexistent");
            let d = &*ladspa_descriptor(0);
            assert!(ladspa_descriptor(1).is_null());
            for rate in [48000, 44100] {
                let h = (d.instantiate)(d, rate);
                let mut x: Vec<f32> = (0..256).map(|i| i as f32 / 256.0).collect();
                let same = x.clone();
                let mut s = 1.0;
                (d.connect_port)(h, 0, x.as_mut_ptr());
                (d.connect_port)(h, 1, x.as_mut_ptr());
                (d.connect_port)(h, 2, &mut s);
                for _ in 0..200 {
                    x.copy_from_slice(&same);
                    (d.run)(h, 256);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                assert_eq!(x, same);
                (d.cleanup)(h);
            }
        }
    }
}
