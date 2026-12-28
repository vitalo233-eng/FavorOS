//! Listeners: services of this system that applications in the secure world ask for. A listener
//! is a number, a block of shared memory and an object that is told «there is a request in the
//! block». Numbers and layout as in qualcomm/minkipc (BSD-3-Clause-Clear).

use std::sync::Arc;

use crate::tee::{Arg, Memory, Object, Served, Tee, TeeError, ERROR_INVALID};

const REGISTER: u32 = 87;

/// Answers the request in the block with one in its place.
pub trait Listen: Send {
    fn answer(&mut self, block: &mut [u8]);
}

impl Listen for Box<dyn Listen> {
    fn answer(&mut self, block: &mut [u8]) {
        (**self).answer(block);
    }
}

struct Block<L: Listen> {
    listener: L,
    memory: Memory,
    copy: Vec<u8>,
}

impl<L: Listen> Served for Block<L> {
    fn call(&mut self, op: u32, _: Option<&[u8]>, rooms: &[usize]) -> Result<Vec<Vec<u8>>, u32> {
        match op {
            0 => {
                // Only the copy is looked at: the block itself may change meanwhile.
                self.memory.read(0, &mut self.copy);
                self.listener.answer(&mut self.copy);
                self.memory.write(0, &self.copy);
                self.copy.fill(0);
                // No further memory: an empty list of offsets, and 0 for «64 bits».
                Ok(rooms.iter().map(|r| if *r == 4 { vec![0; 4] } else { Vec::new() }).collect())
            }
            // Requests come one after another, there is nothing to wait for.
            1 => Ok(Vec::new()),
            _ => Err(ERROR_INVALID),
        }
    }
}

/// Offers `listener` to the secure world as `id` until the returned object goes.
pub fn listen<L: Listen + 'static>(tee: &Arc<Tee>, id: u32, block: usize, listener: L) -> Result<Object, TeeError> {
    let register = tee.client()?.get("registration of listeners", 0, &mut [Arg::In(&REGISTER.to_ne_bytes()), Arg::New])?;
    let memory = tee.memory(block)?;
    let shared = memory.id();
    let ours = tee.serve(Box::new(Block { listener, memory, copy: vec![0; block] }));
    register.call("registration of a listener", 0, &mut [Arg::In(&id.to_ne_bytes()), ours, Arg::MemoryId(shared)])?;
    Ok(register)
}

pub fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
