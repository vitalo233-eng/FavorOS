//! The modem of a phone reads a card only when the main processor says which one to work with.
//! ModemManager does not say it and takes the slot for an empty one. So the first card that is
//! there is opened here, at the start and when it is put in later.

use crate::qrtr::{left, Socket};
use crate::status::{ask, message, CARD};
use crate::storage::fields;
use std::io::Result;
use std::os::unix::net::UnixDatagram;
use std::time::Duration;

/// `favor-celld` hears here that the card is another one now: ModemManager looks for it only once.
const HEARD_AT: &str = "/run/favor-cell/card.sock";

const REGISTER: u16 = 0x2e;
const STATUS: u16 = 0x2f;
const STATUS_CHANGED: u16 = 0x32;
const OPEN: u16 = 0x38;

const TRIES: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
enum Card {
    None,
    /// Closed: the slot and the name of what the network needs of it.
    Closed(u8, Vec<u8>),
    Open,
}

/// The "card status" field: four sessions, then the slots with the programs of their cards.
fn read(f: &[u8]) -> Option<Card> {
    // The slot in the high byte; nothing is open: all ones.
    if f.get(..2)? != [0xff, 0xff] {
        return Some(Card::Open);
    }
    let mut at = 9;
    for slot in 1..=*f.get(8)? {
        let there = *f.get(at)? == 1;
        let programs = *f.get(at + 5)?;
        at += 6;
        for _ in 0..programs {
            let kind = *f.get(at)?;
            let id = f.get(at + 7..at + 7 + usize::from(*f.get(at + 6)?))?;
            // The SIM or USIM of a card.
            if there && matches!(kind, 1 | 2) {
                return Some(Card::Closed(slot, id.to_vec()));
            }
            at += 7 + id.len() + 7;
        }
    }
    Some(Card::None)
}

fn field(kind: u8, value: &[u8]) -> Vec<u8> {
    [&[kind][..], &(value.len() as u16).to_le_bytes(), value].concat()
}

/// Works with this card as the first one.
fn open(slot: u8, id: &[u8]) -> Result<()> {
    let which = [&[slot, id.len() as u8][..], id].concat();
    ask(CARD, OPEN, &[field(1, &[0, 1]), field(0x10, &which)].concat()).map(drop)
}

fn tell(there: bool) {
    if let Ok(s) = UnixDatagram::unbound() {
        // Nobody there yet: ModemManager will find the card by itself.
        let _ = s.send_to(if there { b"1" } else { b"0" }, HEARD_AT);
    }
}

/// Until the modem goes away.
fn watch(was: &mut Option<bool>) -> Result<()> {
    let s = Socket::new()?;
    s.patience(Duration::from_secs(5))?;
    let modem = s.find(CARD)?;
    s.send(&message(REGISTER, &field(1, &1u32.to_le_bytes())), &modem)?;
    s.patience(Duration::ZERO)?;
    let mut tries = 0;
    let mut buf = vec![0; 65536];
    loop {
        let now = ask(CARD, STATUS, &[])?.get(&0x10).and_then(|f| read(f));
        match now {
            Some(Card::Closed(slot, id)) if tries < TRIES => {
                tries += 1;
                match open(slot, &id) {
                    Ok(()) => continue,
                    Err(e) => eprintln!("favor-modem: the card in slot {slot}: {e}"),
                }
            }
            Some(c @ (Card::None | Card::Open)) => {
                tries = 0;
                let there = c == Card::Open;
                if was.replace(there) != Some(there) {
                    println!("favor-modem: {}", if there { "the card is open" } else { "no card" });
                    tell(there);
                }
            }
            _ => {}
        }
        loop {
            let (m, from) = s.receive(&mut buf)?;
            if from.is_control() {
                // The service of the cards went away. What else is told here is no news.
                if left(m, CARD) {
                    return Ok(());
                }
                continue;
            }
            if from == modem && m.len() >= 7 && m[0] == 4 && m[3..5] == STATUS_CHANGED.to_le_bytes() && !fields(m).is_empty() {
                break;
            }
        }
    }
}

pub fn follow() {
    let mut was = None;
    loop {
        // The service of the cards comes some seconds after the start of the modem.
        let _ = watch(&mut was);
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two slots: a card with an ISIM and a USIM, and an empty one.
    fn status(session: [u8; 2], state: u8) -> Vec<u8> {
        let mut f = session.to_vec();
        f.extend_from_slice(&[0xff; 6]);
        f.push(2);
        f.extend_from_slice(&[state, 0, 0, 0, 0, 2]);
        for (kind, id) in [(5, &[9u8, 9][..]), (2, &[1, 2, 3])] {
            f.extend_from_slice(&[kind, 1, 0, 0, 0, 0, id.len() as u8]);
            f.extend_from_slice(id);
            f.extend_from_slice(&[0; 7]);
        }
        f.extend_from_slice(&[2, 0, 0, 0, 3, 0]);
        f
    }

    #[test]
    fn the_card_to_open_is_found() {
        assert_eq!(read(&status([0xff, 0xff], 1)), Some(Card::Closed(1, vec![1, 2, 3])));
        assert_eq!(read(&status([0, 1], 1)), Some(Card::Open));
        assert_eq!(read(&status([0xff, 0xff], 0)), Some(Card::None));
        let f = status([0xff, 0xff], 1);
        assert_eq!(read(&f[..12]), None);
        assert_eq!(read(&[]), None);
    }

    #[test]
    fn the_message_that_opens_it() {
        let which = [&[1, 3][..], &[7, 8, 9]].concat();
        assert_eq!([field(1, &[0, 1]), field(0x10, &which)].concat(), [1, 2, 0, 0, 1, 0x10, 5, 0, 1, 3, 7, 8, 9]);
    }
}
