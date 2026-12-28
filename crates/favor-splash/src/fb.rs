//! Minimal Linux fbdev access: mmap `/dev/fb0` and blit tiny-skia pixmaps (32 bpp).

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;

use resvg::tiny_skia::Pixmap;

#[repr(C)]
#[derive(Default)]
struct Bitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Default)]
struct VarInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: Bitfield,
    green: Bitfield,
    blue: Bitfield,
    transp: Bitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct FixInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

pub struct Framebuffer {
    _file: std::fs::File,
    map: *mut u8,
    len: usize,
    w: u32,
    h: u32,
    stride: usize,
    red_shift: u32,
    blue_shift: u32,
    id: [u8; 16],
}

impl Framebuffer {
    pub fn open() -> Option<Self> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/fb0").ok()?;
        favor_sys::fbdev::switch_on(&file);
        let fd = file.as_raw_fd();
        let mut var = VarInfo::default();
        // SAFETY: FBIOGET_* ioctls fill the repr(C) structs matching <linux/fb.h>.
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        unsafe {
            if libc::ioctl(fd, FBIOGET_VSCREENINFO, &mut var) != 0 || libc::ioctl(fd, FBIOGET_FSCREENINFO, &mut fix) != 0 {
                return None;
            }
        }
        if var.bits_per_pixel != 32 || var.xres == 0 || var.yres == 0 {
            return None;
        }
        let len = fix.smem_len as usize;
        // SAFETY: shared writable mapping of the framebuffer memory reported by the driver.
        let map = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if map == libc::MAP_FAILED {
            return None;
        }
        Some(Framebuffer {
            _file: file,
            map: map as *mut u8,
            len,
            w: var.xres,
            h: var.yres,
            stride: fix.line_length as usize,
            red_shift: var.red.offset,
            blue_shift: var.blue.offset,
            id: fix.id,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// False once the driver behind /dev/fb0 changed (simpledrm → GPU driver).
    pub fn still_valid(&self) -> bool {
        let Some(f) = OpenOptions::new().read(true).open("/dev/fb0").ok() else { return false };
        // SAFETY: as in `open`.
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        unsafe { libc::ioctl(f.as_raw_fd(), FBIOGET_FSCREENINFO, &mut fix) == 0 && fix.id == self.id }
    }

    /// Copies `pm` (premultiplied RGBA, drawn over an opaque background) to (x, y).
    pub fn blit(&mut self, pm: &Pixmap, x: u32, y: u32) -> bool {
        let w = pm.width().min(self.w.saturating_sub(x)) as usize;
        let h = pm.height().min(self.h.saturating_sub(y)) as usize;
        let src = pm.data();
        let sw = pm.width() as usize * 4;
        for row in 0..h {
            let off = (y as usize + row) * self.stride + x as usize * 4;
            if off + w * 4 > self.len {
                return false;
            }
            // SAFETY: bounds checked against the mapping length above.
            let dst = unsafe { std::slice::from_raw_parts_mut(self.map.add(off), w * 4) };
            let s = &src[row * sw..row * sw + w * 4];
            for (d, p) in dst.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                let px = (u32::from(p[0]) << self.red_shift) | (u32::from(p[1]) << 8) | (u32::from(p[2]) << self.blue_shift) | 0xFF00_0000;
                d.copy_from_slice(&px.to_le_bytes());
            }
        }
        true
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        // SAFETY: unmapping the region mapped in `open`.
        unsafe { libc::munmap(self.map as *mut libc::c_void, self.len) };
    }
}
