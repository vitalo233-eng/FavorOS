//! What the modem says of itself: radio, SIM card, network. Never the numbers of the phone or card.

use crate::qrtr::Socket;
use crate::storage::fields;
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::time::Duration;

const DEVICE: u32 = 2;
const NETWORK: u32 = 3;
pub const CARD: u32 = 11;

pub type Fields = HashMap<u8, Vec<u8>>;

pub fn message(id: u16, body: &[u8]) -> Vec<u8> {
    [&[0, 1, 0][..], &id.to_le_bytes(), &(body.len() as u16).to_le_bytes(), body].concat()
}

/// One question to `service`. QMI answers begin with a result (field 2).
pub fn ask(service: u32, id: u16, body: &[u8]) -> Result<Fields> {
    let s = Socket::new()?;
    s.patience(Duration::from_secs(5))?;
    let to = s.find(service)?;
    s.send(&message(id, body), &to)?;
    let mut buf = vec![0; 65536];
    loop {
        let (m, from) = s.receive(&mut buf)?;
        if from != to || m.len() < 7 || m[0] != 2 || m[3..5] != id.to_le_bytes() {
            continue;
        }
        let f: Fields = fields(m).into_iter().map(|(k, v)| (k, v.to_vec())).collect();
        return match f.get(&2).map(Vec::as_slice) {
            Some([0, 0, ..]) => Ok(f),
            Some([_, _, a, b]) => Err(Error::other(format!("the modem refused: {}", u16::from_le_bytes([*a, *b])))),
            _ => Err(ErrorKind::InvalidData.into()),
        };
    }
}

fn name(names: &[&'static str], n: Option<&u8>) -> &'static str {
    n.and_then(|n| names.get(usize::from(*n))).copied().unwrap_or("unknown")
}

/// The state of each card slot, from the "card status" field.
fn cards(f: &[u8]) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut at = 9;
    for _ in 0..f.get(8).copied().unwrap_or(0) {
        out.push(match (f.get(at), f.get(at + 4)) {
            // Nothing answered in the slot, or what was there is gone: an empty slot too.
            (Some(2), Some(3 | 6)) => "no card",
            (state, _) => name(&["no card", "card present", "card error"], state),
        });
        let apps = usize::from(f.get(at + 5).copied().unwrap_or(0));
        at += 6;
        for _ in 0..apps {
            // Type, state, three of personalisation, the identifier, then seven of PIN and PUK.
            let id = usize::from(f.get(at + 6).copied().unwrap_or(0));
            at += 7 + id + 7;
        }
    }
    out
}

pub fn print() -> Result<()> {
    let mode = ask(DEVICE, 0x2d, &[])?;
    println!("radio: {}", name(&["on", "low power", "factory test", "off", "resetting", "shutting down", "low power for good", "low power"], mode.get(&1).and_then(|v| v.first())));
    match ask(CARD, 0x2f, &[]) {
        Ok(f) => println!("SIM: {}", cards(f.get(&0x10).map_or(&[], Vec::as_slice)).join(", ")),
        Err(e) => println!("SIM: {e}"),
    }
    let n = ask(NETWORK, 0x24, &[])?;
    println!("network: {}", name(&["not registered", "registered", "searching", "denied"], n.get(&1).and_then(|v| v.first())));
    Ok(())
}

pub fn online() -> Result<()> {
    ask(DEVICE, 0x2e, &[1, 1, 0, 0]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_told_apart() {
        let mut f = vec![0; 8];
        f.push(2);
        // A card with one application of a three-byte identifier.
        f.extend_from_slice(&[1, 0, 3, 10, 0, 1]);
        f.extend_from_slice(&[2, 7, 0, 0, 0, 0, 3, 1, 2, 3, 0, 0, 0, 0, 0, 0, 0]);
        f.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        assert_eq!(cards(&f), ["card present", "no card"]);
        assert_eq!(cards(&[]), Vec::<&str>::new());
        assert_eq!(cards(&f[..9]), ["unknown", "unknown"]);
    }
}
