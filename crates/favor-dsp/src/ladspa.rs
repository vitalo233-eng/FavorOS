//! LADSPA 1.1 interface (`ladspa_descriptor`), as PipeWire's filter-chain loads it.

use std::ffi::{c_char, c_int, c_ulong, c_void, CString};
use std::sync::OnceLock;

use crate::output::OutputChain;
use crate::voice::MicChain;
use crate::{Control, MIC_CONTROLS, OUTPUT_CONTROLS};

type Handle = *mut c_void;

const PORT_INPUT: c_int = 0x1;
const PORT_OUTPUT: c_int = 0x2;
const PORT_CONTROL: c_int = 0x4;
const PORT_AUDIO: c_int = 0x8;
const HINT_BOUNDED_BELOW: c_int = 0x1;
const HINT_BOUNDED_ABOVE: c_int = 0x2;
const HINT_TOGGLED: c_int = 0x4;
const HINT_DEFAULT_MINIMUM: c_int = 0x40;
const HINT_DEFAULT_MIDDLE: c_int = 0xC0;
const HINT_DEFAULT_MAXIMUM: c_int = 0x140;
const HINT_DEFAULT_0: c_int = 0x200;
const HINT_DEFAULT_1: c_int = 0x240;
const PROPERTY_HARD_RT_CAPABLE: c_int = 0x4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RangeHint {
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

struct Static(Descriptor);
// SAFETY: the descriptor and everything it points to is built once, leaked and never changed.
unsafe impl Sync for Static {}
// SAFETY: as above, read-only after construction.
unsafe impl Send for Static {}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Output,
    Mic,
}

/// Audio port names of a plugin, inputs first.
fn audio_ports(kind: Kind) -> (&'static [&'static str], &'static [&'static str]) {
    match kind {
        Kind::Output => (&["In L", "In R"], &["Out L", "Out R"]),
        Kind::Mic => (&["In"], &["Out"]),
    }
}

fn controls(kind: Kind) -> &'static [Control] {
    match kind {
        Kind::Output => &OUTPUT_CONTROLS,
        Kind::Mic => &MIC_CONTROLS,
    }
}

fn hint(c: &Control) -> RangeHint {
    let mut h = HINT_BOUNDED_BELOW | HINT_BOUNDED_ABOVE;
    if c.toggle {
        h |= HINT_TOGGLED | if c.default >= 0.5 { HINT_DEFAULT_1 } else { HINT_DEFAULT_0 };
    } else if c.default == 0.0 {
        h |= HINT_DEFAULT_0;
    } else if c.default == c.min {
        h |= HINT_DEFAULT_MINIMUM;
    } else if c.default == c.max {
        h |= HINT_DEFAULT_MAXIMUM;
    } else {
        h |= HINT_DEFAULT_MIDDLE;
    }
    RangeHint { hint: h, lower: c.min, upper: c.max }
}

fn leak_str(s: &str) -> *const c_char {
    CString::new(s).map(|c| c.into_raw() as *const c_char).unwrap_or(std::ptr::null())
}

fn build(kind: Kind) -> Static {
    let (ins, outs) = audio_ports(kind);
    let mut descs = Vec::new();
    let mut names = Vec::new();
    let mut hints = Vec::new();
    for n in ins {
        descs.push(PORT_INPUT | PORT_AUDIO);
        names.push(leak_str(n));
        hints.push(RangeHint { hint: 0, lower: 0.0, upper: 0.0 });
    }
    for n in outs {
        descs.push(PORT_OUTPUT | PORT_AUDIO);
        names.push(leak_str(n));
        hints.push(RangeHint { hint: 0, lower: 0.0, upper: 0.0 });
    }
    for c in controls(kind) {
        descs.push(PORT_INPUT | PORT_CONTROL);
        names.push(leak_str(c.name));
        hints.push(hint(c));
    }
    let count = descs.len() as c_ulong;
    let (id, label, name) = match kind {
        Kind::Output => (0x46A0_0001, "favor_output", "FavorOS sound effects"),
        Kind::Mic => (0x46A0_0002, "favor_mic", "FavorOS microphone"),
    };
    Static(Descriptor {
        unique_id: id,
        label: leak_str(label),
        properties: PROPERTY_HARD_RT_CAPABLE,
        name: leak_str(name),
        maker: leak_str("FavorOS"),
        copyright: leak_str("GPL-3.0-or-later"),
        port_count: count,
        port_descriptors: Box::leak(descs.into_boxed_slice()).as_ptr(),
        port_names: Box::leak(names.into_boxed_slice()).as_ptr(),
        port_range_hints: Box::leak(hints.into_boxed_slice()).as_ptr(),
        implementation_data: match kind {
            Kind::Output => std::ptr::null_mut(),
            Kind::Mic => 1 as *mut c_void,
        },
        instantiate,
        connect_port,
        activate: Some(activate),
        run,
        run_adding: None,
        set_run_adding_gain: None,
        deactivate: None,
        cleanup,
    })
}

enum Chain {
    Output(Box<OutputChain>),
    Mic(Box<MicChain>),
}

struct Instance {
    kind: Kind,
    rate: f32,
    ports: Vec<*mut f32>,
    chain: Chain,
    scratch: [Vec<f32>; 2],
    board: Option<crate::meters::Board>,
    /// Samples until the readings are written again.
    next: usize,
}

impl Instance {
    fn fresh_chain(kind: Kind, rate: f32) -> Chain {
        match kind {
            Kind::Output => Chain::Output(Box::new(OutputChain::new(rate))),
            Kind::Mic => Chain::Mic(Box::new(MicChain::new(rate))),
        }
    }

    fn control(&self, i: usize) -> Option<f32> {
        let (ins, outs) = audio_ports(self.kind);
        let p = *self.ports.get(ins.len() + outs.len() + i)?;
        // SAFETY: the host connected this port to a valid float for the plugin's lifetime.
        (!p.is_null()).then(|| unsafe { *p })
    }
}

unsafe extern "C" fn instantiate(d: *const Descriptor, rate: c_ulong) -> Handle {
    // SAFETY: `d` is one of our descriptors.
    let kind = if unsafe { (*d).implementation_data }.is_null() { Kind::Output } else { Kind::Mic };
    let rate = rate as f32;
    let (ins, outs) = audio_ports(kind);
    let n = ins.len() + outs.len() + controls(kind).len();
    let inst = Instance {
        kind,
        rate,
        ports: vec![std::ptr::null_mut(); n],
        chain: Instance::fresh_chain(kind, rate),
        scratch: [Vec::with_capacity(8192), Vec::with_capacity(8192)],
        board: std::env::var_os(crate::meters::VARIABLE).and_then(|p| crate::meters::Board::open(p.as_ref())),
        next: 0,
    };
    Box::into_raw(Box::new(inst)) as Handle
}

unsafe extern "C" fn connect_port(h: Handle, port: c_ulong, data: *mut f32) {
    // SAFETY: `h` came from `instantiate`.
    let inst = unsafe { &mut *(h as *mut Instance) };
    if let Some(p) = inst.ports.get_mut(port as usize) {
        *p = data;
    }
}

unsafe extern "C" fn activate(h: Handle) {
    // SAFETY: `h` came from `instantiate`.
    let inst = unsafe { &mut *(h as *mut Instance) };
    inst.chain = Instance::fresh_chain(inst.kind, inst.rate);
    let values: Vec<f32> = (0..controls(inst.kind).len()).map(|i| inst.control(i).unwrap_or(controls(inst.kind)[i].default)).collect();
    match &mut inst.chain {
        Chain::Output(c) => c.set_now(&values),
        Chain::Mic(c) => c.set_now(&values),
    }
}

/// Flush denormals to zero while processing (x86-64), restoring the caller's mode after.
struct Ftz(#[allow(dead_code)] u32);

impl Ftz {
    fn on() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            let mut old: u32 = 0;
            // SAFETY: reads and writes the SSE control register only.
            unsafe {
                std::arch::asm!("stmxcsr [{}]", in(reg) &mut old, options(nostack));
                let new = old | 0x8040;
                std::arch::asm!("ldmxcsr [{}]", in(reg) &new, options(nostack));
            }
            Ftz(old)
        }
        #[cfg(not(target_arch = "x86_64"))]
        Ftz(0)
    }
}

impl Drop for Ftz {
    fn drop(&mut self) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: restores the value read in `on`.
        unsafe {
            std::arch::asm!("ldmxcsr [{}]", in(reg) &self.0, options(nostack));
        }
    }
}

unsafe extern "C" fn run(h: Handle, count: c_ulong) {
    // SAFETY: `h` came from `instantiate`.
    let inst = unsafe { &mut *(h as *mut Instance) };
    let n = count as usize;
    let _ftz = Ftz::on();
    for i in 0..controls(inst.kind).len() {
        if let Some(v) = inst.control(i) {
            match &mut inst.chain {
                Chain::Output(c) => c.set(i, v),
                Chain::Mic(c) => c.set(i, v),
            }
        }
    }
    let (ins, outs) = audio_ports(inst.kind);
    let chans = ins.len();
    // Inputs may share memory with outputs (in-place hosts): copy to scratch first.
    for ch in 0..chans {
        let src = inst.ports[ch];
        let buf = &mut inst.scratch[ch];
        buf.resize(n, 0.0);
        if src.is_null() {
            buf.fill(0.0);
        } else {
            // SAFETY: the host gives `count` valid samples on each connected audio port.
            buf.copy_from_slice(unsafe { std::slice::from_raw_parts(src, n) });
        }
    }
    let [a, b] = &mut inst.scratch;
    match &mut inst.chain {
        Chain::Output(c) => {
            if let Some(board) = &inst.board {
                board.before(a, b);
            }
            c.run(a, b);
            if let Some(board) = &mut inst.board {
                board.after(a, b);
            }
        }
        // The voice of the person is not written anywhere.
        Chain::Mic(c) => c.run(a),
    }
    if let Some(b) = &inst.board {
        // About a hundred times a second.
        if inst.next <= n {
            inst.next = (inst.rate * 0.01) as usize;
            match &inst.chain {
                Chain::Output(c) => b.write(&c.meters().to_array()),
                Chain::Mic(c) => b.write(&c.meters().to_array()),
            }
        } else {
            inst.next -= n;
        }
    }
    for ch in 0..outs.len() {
        let dst = inst.ports[ins.len() + ch];
        if !dst.is_null() {
            // SAFETY: as above, for output ports.
            unsafe { std::slice::from_raw_parts_mut(dst, n) }.copy_from_slice(&inst.scratch[ch][..n]);
        }
    }
}

unsafe extern "C" fn cleanup(h: Handle) {
    if !h.is_null() {
        // SAFETY: `h` came from `instantiate` and is freed once.
        drop(unsafe { Box::from_raw(h as *mut Instance) });
    }
}

static OUTPUT: OnceLock<Static> = OnceLock::new();
static MIC: OnceLock<Static> = OnceLock::new();

/// LADSPA entry point.
///
/// # Safety
/// Called by the host; returns a pointer valid for the life of the process.
#[no_mangle]
pub unsafe extern "C" fn ladspa_descriptor(index: c_ulong) -> *const Descriptor {
    match index {
        0 => &OUTPUT.get_or_init(|| build(Kind::Output)).0,
        1 => &MIC.get_or_init(|| build(Kind::Mic)).0,
        _ => std::ptr::null(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_round_trip() {
        // SAFETY: exercising the C interface as a host would.
        unsafe {
            let d = ladspa_descriptor(0);
            assert!(!d.is_null());
            assert_eq!((*d).port_count as usize, 4 + OUTPUT_CONTROLS.len());
            let h = ((*d).instantiate)(d, 48000);
            let mut inl = vec![0.25f32; 256];
            let mut inr = vec![-0.25f32; 256];
            let mut outl = vec![0f32; 256];
            let mut outr = vec![0f32; 256];
            let mut ctls: Vec<f32> = OUTPUT_CONTROLS.iter().map(|c| c.default).collect();
            ((*d).connect_port)(h, 0, inl.as_mut_ptr());
            ((*d).connect_port)(h, 1, inr.as_mut_ptr());
            ((*d).connect_port)(h, 2, outl.as_mut_ptr());
            ((*d).connect_port)(h, 3, outr.as_mut_ptr());
            for (i, c) in ctls.iter_mut().enumerate() {
                ((*d).connect_port)(h, 4 + i as c_ulong, c);
            }
            ((*d).activate.unwrap())(h);
            ((*d).run)(h, 256);
            // The limiter looks 3 ms ahead: the sound comes out that much later.
            assert!(outl[100] == 0.0 && (outl[200] - 0.25).abs() < 1e-5 && (outr[200] + 0.25).abs() < 1e-5);
            ((*d).cleanup)(h);
            let m = ladspa_descriptor(1);
            assert_eq!((*m).port_count as usize, 2 + MIC_CONTROLS.len());
            assert!(ladspa_descriptor(2).is_null());
        }
    }
}
