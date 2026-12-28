//! QTEE objects through the generic TEE interface of the kernel (`include/uapi/linux/tee.h`).
//!
//! QTEE calls objects of ours too: the credentials of the client and whatever is given with
//! [`Tee::serve`]. Any other call is refused and written to the log.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::thread::JoinHandleExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const fn ior(nr: u64, size: u64) -> u64 {
    (2 << 30) | (size << 16) | (0xa4 << 8) | nr
}
const VERSION: u64 = ior(0, 12);
const SHM_ALLOC: u64 = ior(1, 16) | (1 << 30);
const SUPPL_RECV: u64 = ior(6, 16);
const SUPPL_SEND: u64 = ior(7, 16);
const OBJECT_INVOKE: u64 = ior(10, 16);

const IMPL_QTEE: u32 = 4;
const NULL: u64 = u64::MAX;
const OP_RELEASE: u32 = 0xffff;
/// Generic object errors (`qcomtee_msg.h`).
pub const ERROR_INVALID: u32 = 2;
/// `IIO`: reading behind the end.
const ERROR_OFFSET: u32 = 10;

const VALUE_OUTPUT: u64 = 2;
const VALUE_INOUT: u64 = 3;
const UBUF_INPUT: u64 = 8;
const UBUF_OUTPUT: u64 = 9;
const OBJREF_INPUT: u64 = 11;
const OBJREF_OUTPUT: u64 = 12;
const META: u64 = 0x100;

const FLAG_TEE: u64 = 1;
const FLAG_USER: u64 = 2;
const FLAG_MEM: u64 = 4;

/// An object of ours. QTEE calls it from a thread of the [`Tee`].
pub trait Served: Send {
    /// The bytes for each output buffer (`rooms` are their sizes), or an error.
    fn call(&mut self, op: u32, input: Option<&[u8]>, rooms: &[usize]) -> Result<Vec<Vec<u8>>, u32>;
}

type Objects = Arc<Mutex<HashMap<u64, Box<dyn Served>>>>;

/// A call of QTEE to one of our objects. `None`: it let go of the object, and there is no answer.
fn called(objects: &Objects, id: u64, op: u32, input: Option<&[u8]>, rooms: &[usize]) -> Option<Result<Vec<Vec<u8>>, u32>> {
    let mut o = lock(objects);
    if op == OP_RELEASE {
        o.remove(&id);
        return None;
    }
    Some(o.get_mut(&id).map_or(Err(ERROR_INVALID), |o| o.call(op, input, rooms)))
}

fn lock(o: &Objects) -> MutexGuard<'_, HashMap<u64, Box<dyn Served>>> {
    o.lock().unwrap_or_else(|e| e.into_inner())
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Param {
    attr: u64,
    a: u64,
    b: u64,
    c: u64,
}

#[repr(C)]
struct BufData {
    ptr: u64,
    len: u64,
}

#[derive(Debug)]
pub enum TeeError {
    Io(&'static str, io::Error),
    /// QTEE or an object there answered with an error.
    Refused(&'static str, i32),
    /// The answer is not what was asked for.
    Answer(&'static str),
    Other(String),
}

impl std::fmt::Display for TeeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(what, e) => write!(f, "{what}: {e}"),
            Self::Refused(what, code) => write!(f, "{what}: refused by QTEE, error {code}"),
            Self::Answer(what) => write!(f, "{what}: unexpected answer of QTEE"),
            Self::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for TeeError {}

fn ioctl<T>(fd: &impl AsRawFd, request: u64, arg: &mut T) -> io::Result<i32> {
    // SAFETY: every request is called with the structure the kernel defines for it; the
    // pointers inside refer to buffers that outlive the call.
    let r = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, arg as *mut T) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// A header of 8-byte words followed by parameters, as the kernel takes them.
fn message(header: &[u64], params: &[Param]) -> Vec<u64> {
    let mut v = header.to_vec();
    for p in params {
        v.extend([p.attr, p.a, p.b, p.c]);
    }
    v
}

fn params_of(message: &[u64], header: usize, count: usize) -> Vec<Param> {
    message[header..].as_chunks::<4>().0.iter().take(count).map(|w| Param { attr: w[0], a: w[1], b: w[2], c: w[3] }).collect()
}

/// Two 32-bit fields of a structure in one word.
fn pair(low: u32, high: u32) -> u64 {
    let (l, h) = (low.to_ne_bytes(), high.to_ne_bytes());
    u64::from_ne_bytes([l[0], l[1], l[2], l[3], h[0], h[1], h[2], h[3]])
}

fn unpair(w: u64) -> (u32, u32) {
    let b = w.to_ne_bytes();
    (u32::from_ne_bytes([b[0], b[1], b[2], b[3]]), u32::from_ne_bytes([b[4], b[5], b[6], b[7]]))
}

fn with_buf(fd: &impl AsRawFd, request: u64, message: &mut [u64]) -> io::Result<()> {
    let mut d = BufData { ptr: message.as_mut_ptr() as u64, len: std::mem::size_of_val(message) as u64 };
    ioctl(fd, request, &mut d).map(|_| ())
}

/// Who asks, in CBOR: `{1: uid, 6: time in ms}`, the numbers in full width.
fn credentials(uid: u32, time_ms: u64) -> Vec<u8> {
    let mut v = vec![0xa2, 1, 0x1a];
    v.extend(uid.to_be_bytes());
    v.extend([6, 0x1b]);
    v.extend(time_ms.to_be_bytes());
    v
}

/// Who the client is (`IIO`: 0 the length, 1 a piece from an offset).
struct Credentials(Vec<u8>);

impl Served for Credentials {
    fn call(&mut self, op: u32, input: Option<&[u8]>, rooms: &[usize]) -> Result<Vec<Vec<u8>>, u32> {
        let room = rooms.first().copied().unwrap_or(0);
        match (op, input) {
            (0, None) if room >= 8 => Ok(vec![(self.0.len() as u64).to_ne_bytes().to_vec()]),
            (1, Some(at)) => {
                let at = u64::from_ne_bytes(at.try_into().map_err(|_| ERROR_INVALID)?);
                let rest = usize::try_from(at).ok().and_then(|at| self.0.get(at..)).filter(|r| !r.is_empty());
                rest.map(|r| vec![r[..r.len().min(room)].to_vec()]).ok_or(ERROR_OFFSET)
            }
            _ => Err(ERROR_INVALID),
        }
    }
}

/// Answers the requests of QTEE until told to stop.
fn answering(fd: Arc<File>, stop: Arc<AtomicBool>, objects: Objects) {
    const PARAMS: usize = 65;
    let mut input = vec![0u64; 1024];
    while !stop.load(Ordering::Acquire) {
        let mut params = [Param::default(); PARAMS];
        params[0] =
            Param { attr: VALUE_INOUT | META, a: input.as_mut_ptr() as u64, b: std::mem::size_of_val(&input[..]) as u64, c: 0 };
        let mut m = message(&[pair(0, PARAMS as u32)], &params);
        if let Err(e) = with_buf(&*fd, SUPPL_RECV, &mut m) {
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("fingerprint: requests of QTEE cannot be read: {e}");
            return;
        }
        let (op, count) = unpair(m[0]);
        let mut p = params_of(&m, 1, (count as usize).min(PARAMS));
        let Some((meta, args)) = p.split_first_mut() else { continue };
        let (object, request) = (meta.a, meta.b);
        let bytes = args.iter().find(|a| a.attr == UBUF_INPUT).and_then(|a| {
            let at = (a.a as usize).checked_sub(input.as_ptr() as usize)?;
            // SAFETY: only a range inside `input` is taken, which nothing writes meanwhile.
            let all = unsafe { std::slice::from_raw_parts(input.as_ptr().cast::<u8>(), std::mem::size_of_val(&input[..])) };
            all.get(at..at.checked_add(a.b as usize)?)
        });
        let rooms: Vec<usize> = args.iter().filter(|a| a.attr == UBUF_OUTPUT).map(|a| a.b as usize).collect();
        let Some(reply) = called(&objects, object, op, bytes, &rooms) else { continue };
        let code = match &reply {
            Ok(_) => 0,
            Err(ERROR_OFFSET) => ERROR_OFFSET,
            Err(code) => {
                eprintln!("fingerprint: request {op} of QTEE to object {object} refused");
                *code
            }
        };
        // The answer repeats every argument of the request.
        let mut out = reply.iter().flatten();
        for a in args.iter_mut() {
            match a.attr {
                UBUF_OUTPUT => (a.a, a.b) = out.next().map_or((0, 0), |r| (r.as_ptr() as u64, r.len() as u64)),
                OBJREF_OUTPUT => (a.a, a.b) = (NULL, 0),
                _ => {}
            }
        }
        *meta = Param { attr: VALUE_OUTPUT | META, a: request, ..Param::default() };
        let mut m = message(&[pair(code, p.len() as u32)], &p);
        if let Err(e) = with_buf(&*fd, SUPPL_SEND, &mut m) {
            eprintln!("fingerprint: answer to QTEE: {e}");
        }
    }
}

extern "C" fn woken(_: i32) {}

/// Interrupts a blocking call of a thread and does nothing else.
fn wake_signal() -> i32 {
    let s = libc::SIGRTMIN() + 5;
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler does nothing; without SA_RESTART the interrupted call returns.
    ONCE.call_once(|| unsafe {
        let mut a: libc::sigaction = std::mem::zeroed();
        a.sa_sigaction = woken as extern "C" fn(i32) as usize;
        libc::sigemptyset(&mut a.sa_mask);
        libc::sigaction(s, &a, std::ptr::null_mut());
    });
    s
}

/// The connection to QTEE. Everything obtained through it is given back when it goes.
pub struct Tee {
    fd: Arc<File>,
    stop: Arc<AtomicBool>,
    objects: Objects,
    next: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl Tee {
    /// The first `/dev/tee*` that is QTEE (another one may be OP-TEE).
    pub fn open() -> Result<Arc<Self>, TeeError> {
        let mut last = io::Error::from_raw_os_error(libc::ENOENT);
        for n in 0..8 {
            let fd = match OpenOptions::new().read(true).write(true).open(format!("/dev/tee{n}")) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            let mut version = [0u32; 3];
            if ioctl(&fd, VERSION, &mut version).is_ok() && version[0] == IMPL_QTEE {
                return Self::start(fd);
            }
        }
        Err(TeeError::Io("/dev/tee* of QTEE", last))
    }

    fn start(fd: File) -> Result<Arc<Self>, TeeError> {
        wake_signal();
        let (fd, stop) = (Arc::new(fd), Arc::new(AtomicBool::new(false)));
        let objects = Objects::default();
        let (f, s, o) = (fd.clone(), stop.clone(), objects.clone());
        let thread = std::thread::Builder::new()
            .name("qtee-requests".into())
            .spawn(move || answering(f, s, o))
            .map_err(|e| TeeError::Io("thread", e))?;
        Ok(Arc::new(Self { fd, stop, objects, next: AtomicU64::new(1), thread: Some(thread) }))
    }

    /// Lets QTEE call `object`; the argument stands for it in a call. It goes when QTEE lets go of it.
    pub fn serve(&self, object: Box<dyn Served>) -> Arg<'static> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.objects).insert(id, object);
        Arg::Ours(id)
    }

    /// The services of QTEE, for this program with its credentials.
    pub fn client(self: &Arc<Self>) -> Result<Object, TeeError> {
        // `registerAsClient`, as the open supplicant of Qualcomm does: QTEE reads the credentials
        // and lets go of them, so they are new every time. (5 wants names of the program and of
        // its package instead, which only Android has.)
        const REGISTER: u32 = 2;
        // SAFETY: geteuid is always safe.
        let uid = unsafe { libc::geteuid() };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let me = self.serve(Box::new(Credentials(credentials(uid, now))));
        self.invoke("registration as a client", NULL, REGISTER, &mut [me, Arg::New])?.pop().flatten().ok_or(TeeError::Answer("registration as a client"))
    }

    /// Calls `op` of an object and returns the objects it gave, in order.
    fn invoke(self: &Arc<Self>, what: &'static str, id: u64, op: u32, args: &mut [Arg<'_>]) -> Result<Vec<Option<Object>>, TeeError> {
        let params: Vec<Param> = args.iter_mut().map(Arg::param).collect();
        let mut m = message(&[id, pair(op, 0), pair(params.len() as u32, 0)], &params);
        loop {
            match with_buf(&*self.fd, OBJECT_INVOKE, &mut m) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(TeeError::Io(what, e)),
                Ok(()) => break,
            }
        }
        let (_, code) = unpair(m[1]);
        if code != 0 {
            return Err(TeeError::Refused(what, code as i32));
        }
        let mut given = Vec::new();
        for (a, p) in args.iter_mut().zip(params_of(&m, 3, params.len())) {
            match a {
                Arg::Out(_, used) => *used = p.b as usize,
                Arg::New => given.push((p.a != NULL && p.b & FLAG_TEE != 0).then(|| Object { tee: self.clone(), id: p.a })),
                _ => {}
            }
        }
        Ok(given)
    }

    /// Memory QTEE and its applications can be given: one physical range below 4 GB.
    pub fn memory(self: &Arc<Self>, size: usize) -> Result<Memory, TeeError> {
        #[repr(C)]
        struct Alloc {
            size: u64,
            flags: u32,
            id: i32,
        }
        let mut a = Alloc { size: size as u64, flags: 0, id: 0 };
        let fd = ioctl(&*self.fd, SHM_ALLOC, &mut a).map_err(|e| TeeError::Io("memory for QTEE", e))?;
        // SAFETY: the kernel has just returned this descriptor to us.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let size = a.size as usize;
        // SAFETY: a new shared mapping of the whole buffer, unmapped in Drop.
        let at = unsafe {
            libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if at == libc::MAP_FAILED {
            return Err(TeeError::Io("memory for QTEE", io::Error::last_os_error()));
        }
        Ok(Memory { _fd: fd, id: a.id, at: at.cast(), size })
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let Some(t) = self.thread.take() else { return };
        while !t.is_finished() {
            // SAFETY: the thread has not been joined, so its handle is valid; the signal is harmless.
            unsafe { libc::pthread_kill(t.as_pthread_t(), wake_signal()) };
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = t.join();
    }
}

pub enum Arg<'a> {
    In(&'a [u8]),
    /// A buffer to fill, and how much of it was.
    Out(&'a mut [u8], usize),
    Memory(Option<&'a Memory>),
    /// Memory that somebody else holds, by [`Memory::id`].
    MemoryId(i32),
    Ours(u64),
    /// Room for an object QTEE gives.
    New,
}

impl Arg<'_> {
    fn param(&mut self) -> Param {
        let (attr, a, b) = match self {
            Self::In(d) => (UBUF_INPUT, d.as_ptr() as u64, d.len() as u64),
            Self::Out(d, _) => (UBUF_OUTPUT, d.as_mut_ptr() as u64, d.len() as u64),
            Self::Memory(Some(m)) => (OBJREF_INPUT, m.id as u64, FLAG_MEM),
            Self::MemoryId(id) => (OBJREF_INPUT, *id as u64, FLAG_MEM),
            Self::Memory(None) => (OBJREF_INPUT, NULL, 0),
            Self::Ours(id) => (OBJREF_INPUT, *id, FLAG_USER),
            Self::New => (OBJREF_OUTPUT, 0, 0),
        };
        Param { attr, a, b, c: 0 }
    }
}

/// An object inside QTEE.
pub struct Object {
    tee: Arc<Tee>,
    id: u64,
}

impl Object {
    pub fn tee(&self) -> &Arc<Tee> {
        &self.tee
    }

    pub fn call(&self, what: &'static str, op: u32, args: &mut [Arg<'_>]) -> Result<Vec<Option<Object>>, TeeError> {
        self.tee.invoke(what, self.id, op, args)
    }

    /// A call that gives one object.
    pub fn get(&self, what: &'static str, op: u32, args: &mut [Arg<'_>]) -> Result<Object, TeeError> {
        self.call(what, op, args)?.pop().flatten().ok_or(TeeError::Answer(what))
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        let _ = self.tee.invoke("release", self.id, OP_RELEASE, &mut []);
    }
}

/// Memory shared with QTEE.
pub struct Memory {
    _fd: OwnedFd,
    id: i32,
    at: *mut u8,
    size: usize,
}

// SAFETY: the mapping belongs to this value alone; access follows the borrow of it.
unsafe impl Send for Memory {}

impl Memory {
    pub fn id(&self) -> i32 {
        self.id
    }

    pub fn len(&self) -> usize {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }

    pub fn write(&mut self, at: usize, data: &[u8]) {
        assert!(at.checked_add(data.len()).is_some_and(|end| end <= self.size));
        // SAFETY: inside the mapping, which cannot overlap `data`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.at.add(at), data.len()) }
    }

    pub fn read(&self, at: usize, data: &mut [u8]) {
        assert!(at.checked_add(data.len()).is_some_and(|end| end <= self.size));
        // SAFETY: as in `write`.
        unsafe { std::ptr::copy_nonoverlapping(self.at.add(at), data.as_mut_ptr(), data.len()) }
    }

    /// Wipes the first `len` bytes.
    pub fn clear(&mut self, len: usize) {
        // SAFETY: inside the mapping; volatile, so it is not left out before the memory goes.
        (0..len.min(self.size)).for_each(|i| unsafe { self.at.add(i).write_volatile(0) });
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `Tee::memory`.
        unsafe { libc::munmap(self.at.cast(), self.size) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_the_kernel() {
        assert_eq!(
            [VERSION, SHM_ALLOC, SUPPL_RECV, SUPPL_SEND, OBJECT_INVOKE],
            [0x800c_a400, 0xc010_a401, 0x8010_a406, 0x8010_a407, 0x8010_a40a]
        );
        assert_eq!(std::mem::size_of::<Param>(), 32);
    }

    #[test]
    fn message_layout() {
        let p = Param { attr: 1, a: 2, b: 3, c: 4 };
        let m = message(&[9, pair(5, 0), pair(1, 0)], &[p]);
        // struct tee_ioctl_object_invoke_arg is 24 bytes.
        assert_eq!(m.len(), 3 + 4);
        assert_eq!(params_of(&m, 3, 1), [p]);
        assert_eq!(unpair(pair(5, 7)), (5, 7));
    }

    #[test]
    fn credentials_in_cbor() {
        assert_eq!(credentials(1000, 5), [0xa2, 1, 0x1a, 0, 0, 3, 0xe8, 6, 0x1b, 0, 0, 0, 0, 0, 0, 0, 5]);
    }

    #[test]
    fn an_object_let_go_of_is_gone_and_the_others_stay() {
        let objects = Objects::default();
        for id in [1, 2] {
            lock(&objects).insert(id, Box::new(Credentials(vec![id as u8])));
        }
        let ask = |id| called(&objects, id, 0, None, &[8]);
        assert!(matches!(ask(1), Some(Ok(_))));
        assert_eq!(called(&objects, 1, OP_RELEASE, None, &[]), None);
        assert_eq!(ask(1), Some(Err(ERROR_INVALID)));
        assert!(matches!(ask(2), Some(Ok(_))));
    }

    #[test]
    fn credentials_are_read_in_pieces() {
        let mut c = Credentials(vec![1, 2, 3, 4, 5]);
        assert_eq!(c.call(0, None, &[8]), Ok(vec![5u64.to_ne_bytes().to_vec()]));
        assert_eq!(c.call(1, Some(&1u64.to_ne_bytes()), &[3]), Ok(vec![vec![2, 3, 4]]));
        assert_eq!(c.call(1, Some(&5u64.to_ne_bytes()), &[3]), Err(ERROR_OFFSET));
        assert_eq!(c.call(1, Some(&u64::MAX.to_ne_bytes()), &[3]), Err(ERROR_OFFSET));
        assert_eq!(c.call(7, None, &[8]), Err(ERROR_INVALID));
    }
}
