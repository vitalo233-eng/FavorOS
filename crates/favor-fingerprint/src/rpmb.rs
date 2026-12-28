//! The replay-protected memory of the UFS storage (RPMB), for the applications of QTEE.
//!
//! QTEE signs what it writes and cannot reach the storage by itself: it asks the listener
//! [`ID`] with one block of shared memory. Layout as in `librpmbservice` of qualcomm/minkipc
//! (BSD-3-Clause-Clear). Every frame is looked at before it goes to the storage: writing is
//! refused unless it is allowed at that moment and goes into the table of the password check
//! ([`Table`]), and setting the key of the storage always is. Who asks is not said in a request:
//! the bounds keep out another application that asks at the same moment.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::listen::{word, Listen};

pub const ID: u32 = 0x2000;
/// The shared block.
pub const BLOCK: usize = 20040;

pub const FRAME: usize = 512;
const DATA: usize = 228;
const NONCE: usize = 484;
const COUNTER: usize = 500;
const ADDRESS: usize = 504;
/// How many blocks; UFS wants it for a reading too.
const COUNT: usize = 506;
const RESULT: usize = 508;
const KIND: usize = 510;

/// Kinds of requests (JEDEC).
const READ_COUNTER: u16 = 2;
const WRITE: u16 = 3;
const READ: u16 = 4;
const READ_RESULT: u16 = 5;

fn half(f: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([f[at], f[at + 1]])
}

fn counter_of(f: &[u8]) -> u32 {
    u32::from_be_bytes([f[COUNTER], f[COUNTER + 1], f[COUNTER + 2], f[COUNTER + 3]])
}

/// The way frames go to the storage and back.
pub trait Storage: Send {
    /// Size of the area in units of 512 bytes, and the most frames in one transfer.
    fn size(&self) -> (u32, u32);
    fn put(&mut self, frames: &[u8]) -> Result<()>;
    fn get(&mut self, frames: &mut [u8]) -> Result<()>;
}

/// How often the storage was ever written, as it says itself. Changes nothing.
pub fn write_counter(s: &mut dyn Storage) -> Result<u32> {
    let mut f = [0; FRAME];
    File::open("/dev/urandom")?.read_exact(&mut f[NONCE..NONCE + 16])?;
    f[KIND..].copy_from_slice(&READ_COUNTER.to_be_bytes());
    s.put(&f)?;
    let mut r = [0; FRAME];
    s.get(&mut r)?;
    if half(&r, KIND) != READ_COUNTER << 8 || r[NONCE..NONCE + 16] != f[NONCE..NONCE + 16] {
        return Err(Error::new(ErrorKind::InvalidData, "not an answer to the question for the counter"));
    }
    match half(&r, RESULT) {
        0 => Ok(counter_of(&r)),
        7 => Err(Error::other("the storage has no key yet")),
        e => Err(Error::other(format!("counter: error {e:#x} of the storage"))),
    }
}

// ---- UFS ----

#[repr(C)]
#[derive(Default)]
struct SgIo {
    guard: i32,
    protocol: u32,
    subprotocol: u32,
    request_len: u32,
    request: u64,
    request_tag: u64,
    request_attr: u32,
    request_priority: u32,
    request_extra: u32,
    max_response_len: u32,
    response: u64,
    dout_iovec_count: u32,
    dout_xfer_len: u32,
    din_iovec_count: u32,
    din_xfer_len: u32,
    dout_xferp: u64,
    din_xferp: u64,
    timeout: u32,
    flags: u32,
    usr_ptr: u64,
    spare_in: u32,
    driver_status: u32,
    transport_status: u32,
    device_status: u32,
    retry_delay: u32,
    info: u32,
    duration: u32,
    response_len: u32,
    din_resid: i32,
    dout_resid: i32,
    generated_tag: u64,
    spare_out: u32,
    padding: u32,
}
const _: () = assert!(std::mem::size_of::<SgIo>() == 160);

enum Data<'a> {
    To(&'a [u8]),
    From(&'a mut [u8]),
}

fn sg(f: &File, transport: bool, request: &[u8], reply: &mut [u8], data: Data<'_>) -> Result<()> {
    let mut io = SgIo {
        guard: i32::from(b'Q'),
        subprotocol: if transport { 2 } else { 0 },
        request_len: request.len() as u32,
        request: request.as_ptr() as u64,
        max_response_len: reply.len() as u32,
        response: reply.as_mut_ptr() as u64,
        timeout: 30_000,
        ..SgIo::default()
    };
    match data {
        Data::To(d) => (io.dout_xferp, io.dout_xfer_len) = (d.as_ptr() as u64, d.len() as u32),
        Data::From(d) => (io.din_xferp, io.din_xfer_len) = (d.as_mut_ptr() as u64, d.len() as u32),
    }
    const SG_IO: u64 = 0x2285;
    // SAFETY: the structure of the kernel for this request; the buffers in it live until it returns.
    if unsafe { libc::ioctl(f.as_raw_fd(), SG_IO as _, &mut io) } != 0 {
        return Err(Error::last_os_error());
    }
    if io.info & 1 != 0 || io.driver_status | io.transport_status | io.device_status != 0 {
        return Err(Error::other(format!(
            "storage error: driver {:#x}, transport {:#x}, device {:#x}, sense {:#x}",
            io.driver_status,
            io.transport_status,
            io.device_status,
            reply.get(2).map_or(0, |b| b & 15)
        )));
    }
    Ok(())
}

/// The RPMB unit of the UFS storage.
pub struct Ufs {
    unit: File,
    size: (u32, u32),
}

impl Ufs {
    pub fn open() -> Result<Self> {
        let find = |fits: &dyn Fn(&str) -> bool| -> Result<PathBuf> {
            std::fs::read_dir("/dev/bsg")?
                .flatten()
                .find(|e| fits(&e.file_name().to_string_lossy()))
                .map(|e| e.path())
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "no RPMB of a UFS storage in /dev/bsg"))
        };
        let open = |p: PathBuf| OpenOptions::new().read(true).write(true).open(p);
        let host = open(find(&|n| n.starts_with("ufs-bsg"))?)?;
        // Well-known unit 0xc4.
        let unit = open(find(&|n| n.ends_with(":49476"))?)?;
        let device = descriptor(&host, 0, 0, 0x40)?;
        let geometry = descriptor(&host, 7, 0, 0x48)?;
        let rpmb = descriptor(&host, 2, 0xc4, 0x23)?;
        let sectors = if half(&device, 16) < 0x300 {
            u32::from_be_bytes([rpmb[15], rpmb[16], rpmb[17], rpmb[18]]) / 2
        } else {
            // Region 0, in units of 128 KB.
            u32::from(rpmb[19]) * 256
        };
        let frames = u32::from(geometry[23]);
        if sectors == 0 || frames == 0 {
            return Err(Error::new(ErrorKind::InvalidData, "the storage does not say how large its RPMB is"));
        }
        // REQUEST SENSE: takes away the note of the last reset, which would fail the first command.
        sg(&unit, false, &[3, 0, 0, 0, 18, 0], &mut [0; 96], Data::From(&mut [0; 18]))?;
        Ok(Self { unit, size: (sectors, frames) })
    }

    fn security(&self, code: u8, len: usize, data: Data<'_>) -> Result<()> {
        let mut cdb = [0u8; 12];
        // Security protocol 0xec (UFS), RPMB region 0.
        (cdb[0], cdb[1], cdb[3]) = (code, 0xec, 1);
        cdb[6..10].copy_from_slice(&(len as u32).to_be_bytes());
        sg(&self.unit, false, &cdb, &mut [0; 96], data)
    }
}

fn descriptor(host: &File, kind: u8, index: u8, len: usize) -> Result<Vec<u8>> {
    // struct ufs_bsg_request: a query that reads a descriptor.
    let mut q = [0u8; 36];
    q[..4].copy_from_slice(&0x16u32.to_ne_bytes());
    (q[4], q[4 + 5]) = (0x16, 1);
    q[4 + 10..4 + 12].copy_from_slice(&(len as u16).to_be_bytes());
    (q[16], q[17], q[18]) = (1, kind, index);
    q[22..24].copy_from_slice(&(len as u16).to_be_bytes());
    let (mut reply, mut out) = ([0; 40], vec![0; len]);
    sg(host, true, &q, &mut reply, Data::From(&mut out))?;
    if reply[..4] != [0; 4] {
        return Err(Error::other("the storage does not give its description"));
    }
    Ok(out)
}

impl Storage for Ufs {
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn put(&mut self, frames: &[u8]) -> Result<()> {
        self.security(0xb5, frames.len(), Data::To(frames))
    }
    fn get(&mut self, frames: &mut [u8]) -> Result<()> {
        self.security(0xa2, frames.len(), Data::From(frames))
    }
}

// ---- the listener ----

/// The table of the password check of `keymaster64`: two blocks of a header and [`PLACES`]
/// blocks of one user each. It is recognised when the application reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub start: u16,
    /// Blocks seen so far, in a row.
    seen: u16,
    /// Numbers of the users that have a place.
    pub users: Vec<u32>,
}

pub const PLACES: u16 = 46;
const HEADER: u16 = 2;
const MAGIC: [u8; 12] = [0x32, 0x32, 0x4b, 0x47, 0, 0, 0, 0, 0, 0, 0, 0];

impl Table {
    /// Known from before.
    pub fn at(start: u16) -> Self {
        Self { start, seen: HEADER + PLACES, users: Vec::new() }
    }

    pub fn is_whole(&self) -> bool {
        self.seen == HEADER + PLACES
    }

    fn holds(&self, from: u16, blocks: usize) -> bool {
        self.is_whole() && from >= self.start && usize::from(from - self.start) + blocks <= usize::from(self.seen)
    }

    /// Whether these blocks are places of users, not the header.
    pub fn is_places(&self, from: u16, blocks: usize) -> bool {
        self.holds(from, blocks) && from - self.start >= HEADER
    }

    /// Looks for the table in blocks read from `from` on.
    fn look(found: &mut Option<Self>, from: u16, frames: &[u8]) {
        for (n, f) in frames.chunks(FRAME).enumerate() {
            let Some(at) = u16::try_from(n).ok().and_then(|n| from.checked_add(n)) else { return };
            let data = &f[DATA..DATA + 256];
            if data.starts_with(&MAGIC) {
                *found = Some(Self { start: at, seen: 1, users: Vec::new() });
            } else if let Some(t) = found.as_mut().filter(|t| !t.is_whole() && t.start.checked_add(t.seen) == Some(at)) {
                t.seen += 1;
                // The number of the user, tries, and the secure number: 0 is a free place.
                if t.seen > HEADER && data[8..16] != [0; 8] {
                    t.users.push(word(data, 0));
                }
            }
        }
    }
}

/// What QTEE asked for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Seen {
    pub reads: u32,
    pub writes: u32,
    pub refused: u32,
    /// Where writings would have gone that came while none was allowed: first block, how many.
    pub wanted: Vec<(u16, usize)>,
    pub table: Option<Table>,
    pub log: Vec<String>,
}

pub type Record = Arc<Mutex<Seen>>;

/// What QTEE may write now: the record of one user, this many times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permit {
    pub user: u32,
    pub writes: u32,
}

/// None: nothing.
pub type Allowed = Arc<Mutex<Option<Permit>>>;

/// The application writes places in pairs, 512 bytes, though it changes one of the two.
const PAIR: usize = 2;

/// A free place has no secure number.
fn is_free(record: &[u8]) -> bool {
    record[8..16] == [0; 8]
}

/// Whether `new` in place of `old`, both a pair of places, changes the record of `user` alone.
fn only_of(user: u32, old: &[u8], new: &[u8]) -> bool {
    let its = |d: &[u8]| !is_free(d) && word(d, 0) == user;
    let pairs = || old.chunks(256).zip(new.chunks(256));
    old.len() == new.len() && pairs().all(|(o, n)| o == n || its(n) && (is_free(o) || its(o))) && pairs().filter(|(_, n)| its(n)).count() == 1
}

pub struct Listener<S: Storage> {
    storage: S,
    allowed: Allowed,
    seen: Record,
}

impl<S: Storage> Listener<S> {
    /// All writing is refused but for what is `allowed`.
    pub fn new(storage: S, allowed: Allowed) -> (Self, Record) {
        let seen = Record::default();
        (Self { storage, allowed, seen: seen.clone() }, seen)
    }

    fn note(&self, count: impl FnOnce(&mut Seen), text: impl Into<Option<String>>) {
        let mut s = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        count(&mut s);
        s.log.extend(text.into());
    }

    fn serve(&mut self, b: &mut [u8]) {
        let (command, size) = (word(b, 0), self.storage.size());
        let reply = |b: &mut [u8], words: &[u32]| {
            for (n, w) in words.iter().enumerate() {
                b[4 * n..4 * n + 4].copy_from_slice(&w.to_le_bytes());
            }
        };
        const FAILED: u32 = u32::MAX;
        match command {
            0x101 => {
                let version = word(b, 4).clamp(1, 2);
                self.note(|_| {}, format!("size asked (version {version}): {} x 512 bytes, {} frames at once", size.0, size.1));
                let words = [command, version, 0, size.0, size.1, 9, 0, 0, 0, 0];
                reply(b, &words[..if version == 1 { 5 } else { 10 }]);
            }
            0x102 | 0x103 => {
                let version = word(b, 16);
                let done = if command == 0x102 { self.read(b) } else { self.write(b) };
                let frames = done.unwrap_or_else(|e| {
                    self.note(|_| {}, format!("not done: {e}"));
                    Vec::new()
                });
                let status = if frames.is_empty() { FAILED } else { 0 };
                reply(b, &[command, status, frames.len() as u32, 20, version]);
                b[20..20 + frames.len()].copy_from_slice(&frames);
            }
            // No table of fixed areas, as on the devices themselves.
            0x104 => {
                self.note(|_| {}, "table of areas asked: none".to_string());
                reply(b, &[command, FAILED, 0, 16]);
            }
            _ => {
                self.note(|s| s.refused += 1, format!("unknown request {command:#x} refused"));
                reply(b, &[command, FAILED]);
            }
        }
    }

    /// `count` frames of the request.
    fn frames(b: &[u8], count: usize) -> Result<Vec<u8>> {
        let at = word(b, 12) as usize;
        let end = count.checked_mul(FRAME).and_then(|n| n.checked_add(at));
        end.and_then(|end| b.get(at..end)).filter(|f| !f.is_empty()).map(<[u8]>::to_vec).ok_or_else(|| Error::other("size of the request"))
    }

    fn read(&mut self, b: &[u8]) -> Result<Vec<u8>> {
        let (blocks, most) = (word(b, 4) as usize, self.storage.size().1 as usize);
        if blocks == 0 || blocks * FRAME > BLOCK - 20 {
            return Err(Error::other("size of the request"));
        }
        // One request frame for every transfer.
        let requests = Self::frames(b, blocks.div_ceil(most))?;
        if let Some(f) = requests.chunks(FRAME).find(|f| !matches!(half(f, KIND), READ | READ_COUNTER)) {
            // Would change the storage under the name of a reading.
            self.note(|s| s.refused += 1, format!("REFUSED: request of kind {} sent as a reading", half(f, KIND)));
            return Err(Error::other("not a reading"));
        }
        let mut out = vec![0; blocks * FRAME];
        for (q, r) in requests.chunks(FRAME).zip(out.chunks_mut(most * FRAME)) {
            self.storage.put(q)?;
            self.storage.get(r)?;
            if half(q, KIND) == READ && half(r, RESULT) == 0 {
                self.note(|s| Table::look(&mut s.table, half(q, ADDRESS), r), None);
            }
        }
        let what = if half(&requests, KIND) == READ_COUNTER {
            format!("write counter read: {}", counter_of(&out))
        } else {
            format!("read: {blocks} blocks from {}, result {:#x}", half(&requests, ADDRESS), half(&out, RESULT))
        };
        self.note(|s| s.reads += 1, what);
        Ok(out)
    }

    /// What is in the storage now, one block of data after the other. Reading needs no key.
    fn current(&mut self, from: u16, blocks: usize) -> Result<Vec<u8>> {
        let mut ask = [0; FRAME];
        ask[COUNT..COUNT + 2].copy_from_slice(&1u16.to_be_bytes());
        ask[KIND..].copy_from_slice(&READ.to_be_bytes());
        let mut out = vec![0; blocks * FRAME];
        for (n, f) in out.chunks_mut(FRAME).enumerate() {
            let at = from.checked_add(n as u16).ok_or_else(|| Error::other("address"))?;
            ask[ADDRESS..ADDRESS + 2].copy_from_slice(&at.to_be_bytes());
            self.storage.put(&ask)?;
            self.storage.get(f)?;
            if half(f, RESULT) != 0 {
                return Err(Error::other(format!("reading of block {at}: result {:#x}", half(f, RESULT))));
            }
        }
        Ok(out.chunks(FRAME).flat_map(|f| f[DATA..DATA + 256].to_vec()).collect())
    }

    /// What `frames` would change: for each block whose it is, and which bytes are other ones.
    /// The contents stay out of it, but for the numbers of the users.
    fn changes(&mut self, frames: &[u8]) -> Vec<String> {
        let from = half(frames, ADDRESS);
        let start = self.seen.lock().unwrap_or_else(|e| e.into_inner()).table.as_ref().map(|t| t.start);
        let now = match self.current(from, frames.len() / FRAME) {
            Ok(n) => n,
            Err(e) => return vec![format!("  not compared: {e}")],
        };
        let whose = |d: &[u8]| if is_free(d) { "free".to_string() } else { format!("user {:#x}", word(d, 0)) };
        frames
            .chunks(FRAME)
            .map(|f| &f[DATA..DATA + 256])
            .zip(now.chunks(256))
            .enumerate()
            .map(|(n, (new, old))| {
                let at = usize::from(from) + n;
                let what = match start.and_then(|s| at.checked_sub(s.into())) {
                    Some(p) if p < HEADER.into() => format!("header {p}"),
                    Some(p) if p < (HEADER + PLACES).into() => format!("place {}: {} -> {}", p - usize::from(HEADER) + 1, whose(old), whose(new)),
                    _ => "not in the table".into(),
                };
                let other: Vec<usize> = (0..256).filter(|i| new[*i] != old[*i]).collect();
                let bytes = match (other.first(), other.last()) {
                    (Some(a), Some(b)) => format!("{} bytes change, between {a} and {b}", other.len()),
                    _ => "nothing changes".into(),
                };
                format!("  block {at}, {what}; {bytes}")
            })
            .collect()
    }

    fn write(&mut self, b: &[u8]) -> Result<Vec<u8>> {
        let (blocks, at_once) = (word(b, 4) as usize, word(b, 20) as usize);
        let frames = Self::frames(b, blocks)?;
        let what = format!("{blocks} blocks to {}, counter {}", half(&frames, ADDRESS), counter_of(&frames));
        if let Some(f) = frames.chunks(FRAME).find(|f| half(f, KIND) != WRITE) {
            self.note(|s| s.refused += 1, format!("REFUSED: request of kind {} sent as a writing", half(f, KIND)));
            return Err(Error::other("not a writing of data"));
        }
        // Held to the end: a permission that is taken back is not used any more after that.
        let allowed = self.allowed.clone();
        let mut allowed = allowed.lock().unwrap_or_else(|e| e.into_inner());
        let Some(permit) = allowed.as_mut().filter(|p| p.writes > 0) else {
            let to = (half(&frames, ADDRESS), blocks);
            self.note(
                |s| {
                    s.refused += 1;
                    s.wanted.push(to);
                },
                format!("REFUSED: write of {what}"),
            );
            let changes = self.changes(&frames);
            self.note(|s| s.log.extend(changes), None);
            return Err(Error::other("writing is not allowed now"));
        };
        let inside = {
            let s = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            let addresses = || frames.chunks(FRAME).map(|f| half(f, ADDRESS));
            s.table.as_ref().is_some_and(|t| {
                addresses().all(|a| t.holds(a, 1))
                    && t.is_places(half(&frames, ADDRESS), blocks)
                    && usize::from(half(&frames, ADDRESS) - t.start) % PAIR == 0
            })
        };
        if !inside || blocks != PAIR {
            self.note(|s| s.refused += 1, format!("REFUSED: write that is not of two places in the table of the password check: {what}"));
            return Err(Error::other("not into the table of the password check"));
        }
        if at_once == 0 || at_once > self.storage.size().1 as usize || blocks % at_once != 0 {
            return Err(Error::other("size of the request"));
        }
        let now = self.current(half(&frames, ADDRESS), blocks)?;
        let new: Vec<u8> = frames.chunks(FRAME).flat_map(|f| f[DATA..DATA + 256].to_vec()).collect();
        let changes = self.changes(&frames);
        if !only_of(permit.user, &now, &new) {
            self.note(
                |s| {
                    s.refused += 1;
                    s.log.push(format!("REFUSED: write of more than the record of this user: {what}"));
                    s.log.extend(changes);
                },
                None,
            );
            return Err(Error::other("more than the record of this user"));
        }
        permit.writes -= 1;
        let mut answer = vec![0; FRAME];
        for f in frames.chunks(at_once * FRAME) {
            let mut ask = [0; FRAME];
            ask[KIND..].copy_from_slice(&READ_RESULT.to_be_bytes());
            self.storage.put(f)?;
            self.storage.put(&ask)?;
            self.storage.get(&mut answer)?;
            if half(&answer, RESULT) != 0 {
                break;
            }
        }
        self.note(
            |s| {
                s.writes += 1;
                s.log.push(format!("WRITTEN: {what}; result {:#x}, counter now {}", half(&answer, RESULT), counter_of(&answer)));
                s.log.extend(changes);
            },
            None,
        );
        Ok(answer)
    }
}

impl<S: Storage> Listen for Listener<S> {
    fn answer(&mut self, block: &mut [u8]) {
        self.serve(block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A storage that checks nothing and remembers what it got.
    #[derive(Default)]
    struct Fake {
        got: Arc<Mutex<Vec<(u16, usize)>>>,
        nonce: [u8; 16],
        kind: u16,
        counter: u32,
    }

    impl Storage for Fake {
        fn size(&self) -> (u32, u32) {
            (32768, 2)
        }
        fn put(&mut self, f: &[u8]) -> Result<()> {
            self.kind = half(f, KIND);
            self.nonce.copy_from_slice(&f[NONCE..NONCE + 16]);
            self.counter += u32::from(self.kind == WRITE);
            self.got.lock().unwrap().push((self.kind, f.len() / FRAME));
            Ok(())
        }
        fn get(&mut self, out: &mut [u8]) -> Result<()> {
            for (n, f) in out.chunks_mut(FRAME).enumerate() {
                f[0] = n as u8 + 1;
                f[NONCE..NONCE + 16].copy_from_slice(&self.nonce);
                f[COUNTER..COUNTER + 4].copy_from_slice(&self.counter.to_be_bytes());
                f[KIND..KIND + 2].copy_from_slice(&(self.kind << 8).to_be_bytes());
            }
            Ok(())
        }
    }

    fn request(command: u32, blocks: u32, at_once: u32, kinds: &[u16]) -> Vec<u8> {
        let mut b = vec![0; BLOCK];
        for (n, w) in [command, blocks, 0, 24, 2, at_once].iter().enumerate() {
            b[4 * n..4 * n + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (n, k) in kinds.iter().enumerate() {
            let at = 24 + n * FRAME + KIND;
            b[at..at + 2].copy_from_slice(&k.to_be_bytes());
        }
        b
    }

    const USER: u32 = 0x4600_03e8;

    fn permit(writes: u32) -> Allowed {
        Arc::new(Mutex::new(Some(Permit { user: USER, writes })))
    }

    /// Puts the record of `user` into block `n` of a request.
    fn record(b: &mut [u8], n: usize, user: u32) {
        let at = 24 + n * FRAME + DATA;
        b[at..at + 4].copy_from_slice(&user.to_le_bytes());
        b[at + 8] = 1;
    }

    fn run(write: bool, mut b: Vec<u8>) -> (Vec<u8>, Seen, Vec<(u16, usize)>) {
        let s = Fake::default();
        let got = s.got.clone();
        let (mut l, seen) = Listener::new(s, permit(if write { 9 } else { 0 }));
        seen.lock().unwrap().table = Some(Table::at(0));
        let writing = word(&b, 0) == 0x103;
        l.answer(&mut b);
        // A refused writing is still compared with what is there.
        let got = got.lock().unwrap().iter().copied().filter(|g| !writing || g.0 != READ).collect();
        let seen = seen.lock().unwrap().clone();
        (b, seen, got)
    }

    #[test]
    fn says_the_size() {
        let (b, ..) = run(false, request(0x101, 2, 0, &[]));
        assert_eq!([word(&b, 0), word(&b, 4), word(&b, 8), word(&b, 12), word(&b, 16), word(&b, 20)], [0x101, 2, 0, 32768, 2, 9]);
    }

    #[test]
    fn a_try_goes_into_a_place() {
        let t = Table::at(392);
        assert!(t.is_places(396, 2) && t.is_places(394, 2) && t.is_places(438, 2));
        assert!(!t.is_places(392, 2) && !t.is_places(393, 2) && !t.is_places(439, 2) && !t.is_places(391, 48));
        let mut b = request(0x103, 2, 2, &[WRITE, WRITE]);
        for n in 0..2 {
            b[24 + n * FRAME + ADDRESS..][..2].copy_from_slice(&396u16.to_be_bytes());
        }
        let (_, seen, got) = run(false, b);
        assert_eq!((seen.wanted, seen.writes, got.len()), (vec![(396, 2)], 0, 0));
    }

    #[test]
    fn reads_in_pieces() {
        let (b, seen, got) = run(false, request(0x102, 3, 0, &[READ, READ]));
        assert_eq!([word(&b, 4), word(&b, 8), word(&b, 12), word(&b, 16)], [0, 1536, 20, 2]);
        assert_eq!([b[20], b[20 + 512], b[20 + 1024]], [1, 2, 1]);
        assert_eq!((seen.reads, got), (1, vec![(READ, 1), (READ, 1)]));
    }

    #[test]
    fn refuses_to_write() {
        let (b, seen, got) = run(false, request(0x103, 2, 2, &[WRITE, WRITE]));
        assert_eq!((word(&b, 4), word(&b, 8)), (u32::MAX, 0));
        assert_eq!((seen.writes, seen.refused, got.len()), (0, 1, 0));
    }

    #[test]
    fn the_key_is_never_set() {
        for write in [false, true] {
            for b in [
                request(0x103, 1, 1, &[1]),
                request(0x103, 2, 2, &[WRITE, 1]),
                // Under the name of a reading.
                request(0x102, 1, 1, &[1]),
                request(0x102, 1, 1, &[WRITE]),
                request(0x102, 3, 1, &[READ, WRITE]),
            ] {
                let (b, seen, got) = run(write, b);
                assert_eq!((word(&b, 4), seen.refused, seen.writes, got.len()), (u32::MAX, 1, 0, 0));
            }
        }
    }

    #[test]
    fn writes_when_allowed() {
        let mut b = write_to(4, 2);
        record(&mut b, 1, USER);
        let (b, seen, got) = run(true, b);
        assert_eq!((word(&b, 4), word(&b, 8)), (0, 512));
        assert_eq!(seen.writes, 1);
        assert_eq!(got, [(WRITE, 2), (READ_RESULT, 1)]);
        assert!(seen.log[0].contains("counter now 1"), "{:?}", seen.log);
        assert!(seen.log[1].contains("nothing changes") && seen.log[2].contains("place 4: free -> user 0x460003e8; "), "{:?}", seen.log);
    }

    #[test]
    fn only_the_record_of_the_user() {
        let record = |user: u32, tries: u8| {
            let mut r = [0u8; 256];
            r[..4].copy_from_slice(&user.to_le_bytes());
            (r[4], r[8]) = (tries, 1);
            r
        };
        let (free, other, mine, tried) = ([0; 256], record(5, 0), record(USER, 0), record(USER, 1));
        let may = |old: [[u8; 256]; 2], new: [[u8; 256]; 2]| only_of(USER, &old.concat(), &new.concat());
        assert!(may([free, free], [mine, free]) && may([other, free], [other, mine]) && may([mine, other], [tried, other]));
        // As it is already: harmless.
        assert!(may([mine, free], [mine, free]));
        for (old, new) in [
            ([free, free], [free, free]),
            ([free, free], [other, free]),
            ([other, free], [mine, free]),
            ([other, free], [free, mine]),
            ([mine, free], [free, free]),
            ([free, free], [mine, tried]),
            ([other, mine], [record(5, 1), tried]),
        ] {
            assert!(!may(old, new));
        }
        assert!(!only_of(USER, &free, &[mine, free].concat()));
    }

    #[test]
    fn as_often_as_allowed() {
        let allowed = permit(2);
        let (mut l, seen) = Listener::new(Fake::default(), allowed.clone());
        seen.lock().unwrap().table = Some(Table::at(0));
        let mut ask = |user| {
            let mut b = write_to(2, 2);
            record(&mut b, 0, user);
            l.answer(&mut b);
            word(&b, 4) == 0
        };
        assert!(!ask(USER + 1), "somebody else");
        assert!(ask(USER) && ask(USER) && !ask(USER));
        *allowed.lock().unwrap() = None;
        assert!(!ask(USER));
    }

    /// Writes of `blocks` blocks to `to`.
    fn write_to(to: u16, blocks: u32) -> Vec<u8> {
        let mut b = request(0x103, blocks, blocks, &[WRITE; 39][..blocks as usize]);
        for f in b[24..24 + blocks as usize * FRAME].chunks_mut(FRAME) {
            f[ADDRESS..ADDRESS + 2].copy_from_slice(&to.to_be_bytes());
        }
        b
    }

    #[test]
    fn writes_only_into_the_table() {
        let s = Fake::default();
        let got = s.got.clone();
        let (mut l, seen) = Listener::new(s, permit(9));
        let mut ask = |to, blocks| {
            let mut b = write_to(to, blocks);
            record(&mut b, 0, USER);
            l.answer(&mut b);
            word(&b, 4) == 0
        };
        assert!(!ask(102, 2), "the table is not known yet");
        seen.lock().unwrap().table = Some(Table { seen: 47, ..Table::at(100) });
        assert!(!ask(102, 2), "only a part of it");
        seen.lock().unwrap().table = Some(Table::at(100));
        for (to, blocks) in [(99, 1), (99, 2), (147, 2), (148, 1), (0, 1), (u16::MAX, 2), (100, 2), (103, 2), (102, 1), (102, 4)] {
            assert!(!ask(to, blocks), "{to} {blocks}");
        }
        assert!(got.lock().unwrap().is_empty());
        assert!(ask(102, 2) && ask(146, 2));
        let seen = seen.lock().unwrap();
        assert_eq!((seen.refused, seen.writes), (12, 2));
    }

    /// The application of a reader asks all the time while a password is checked.
    #[test]
    fn another_application_never_gets_through() {
        let allowed = Allowed::default();
        let s = Fake::default();
        let (got, w) = (s.got.clone(), allowed.clone());
        let (l, seen) = Listener::new(s, allowed);
        seen.lock().unwrap().table = Some(Table::at(100));
        let l = Mutex::new(l);
        let ask = |to| {
            let mut b = write_to(to, 2);
            record(&mut b, 0, USER);
            l.lock().unwrap().answer(&mut b);
            word(&b, 4) == 0
        };
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| (0..2000).for_each(|n| assert!(!ask(5000 + n % 50))));
            }
            for _ in 0..500 {
                *w.lock().unwrap() = Some(Permit { user: USER, writes: 1 });
                assert!(ask(102));
                *w.lock().unwrap() = None;
                assert!(!ask(102));
            }
        });
        let seen = seen.lock().unwrap();
        assert_eq!((seen.writes, seen.refused), (500, 6500));
        assert_eq!(got.lock().unwrap().iter().filter(|g| g.0 == WRITE).count(), 500);
    }

    #[test]
    fn finds_the_table() {
        let mut all = vec![0; 60 * FRAME];
        let mut set = |block: usize, at: usize, b: &[u8]| all[block * FRAME + DATA + at..][..b.len()].copy_from_slice(b);
        set(5, 0, &MAGIC);
        // The second block of the header is no user; users 0 and 0x460003e8, and a user after the table.
        set(6, 8, &[9]);
        set(7, 8, &[1]);
        set(9, 0, &0x4600_03e8u32.to_le_bytes());
        set(9, 15, &[1]);
        set(5 + 48, 8, &[1]);
        let mut t = None;
        Table::look(&mut t, 200, &all[..20 * FRAME]);
        assert!(!t.as_ref().unwrap().is_whole());
        // A piece that does not follow counts for nothing.
        Table::look(&mut t, 230, &all[30 * FRAME..40 * FRAME]);
        Table::look(&mut t, 220, &all[20 * FRAME..]);
        assert_eq!(t, Some(Table { start: 205, seen: 48, users: vec![0, 0x4600_03e8] }));
    }

    #[test]
    fn broken_requests() {
        let mut far = request(0x102, 1, 1, &[READ]);
        far[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        for b in [far, request(0x102, 0, 0, &[]), request(0x102, 40, 0, &[]), request(0x103, u32::MAX, 1, &[]), request(0x103, 1, 0, &[WRITE]), request(0x777, 0, 0, &[])] {
            let (b, _, got) = run(true, b);
            assert_eq!((word(&b, 4), got.len()), (u32::MAX, 0));
        }
    }

    #[test]
    fn the_counter() {
        assert_eq!(write_counter(&mut Fake { counter: 77, ..Fake::default() }).unwrap(), 77);
    }
}
