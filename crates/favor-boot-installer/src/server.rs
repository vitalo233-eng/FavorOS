//! The list of devices and their images on the FavorOS server. The list is signed with the key of the
//! updates and carries the sums of the images, so nothing else than what we published reaches a device.

use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

const BASE: &str = "https://favoros.pp.ua/releases/arm64/boot/";
/// The key of `favor-sys/src/signing.rs` (a test compares them).
const KEY: [u8; 32] = [
    0x4c, 0x82, 0x4f, 0xb2, 0xb2, 0x9b, 0xc8, 0x73, 0xa3, 0x90, 0x9f, 0x5f, 0x38, 0x9c, 0xba, 0x13, 0xe5, 0x52, 0x48, 0x4d, 0xf0, 0xab, 0x11, 0xae,
    0xf4, 0xac, 0x97, 0x9d, 0x84, 0x47, 0x3a, 0x8b,
];
/// The newest shape of the list this program understands.
const FORMAT: u32 = 1;
/// A boot loader writes nothing else for this program, whatever the list says.
const PARTITIONS: [&str; 3] = ["boot", "init_boot", "vendor_boot"];
const LARGEST: u64 = 512 << 20;

#[derive(Clone, Debug, Deserialize)]
pub struct List {
    format: u32,
    /// Of the system these images belong to.
    pub version: String,
    pub devices: Vec<Device>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Device {
    /// As the boot loader calls it.
    pub product: String,
    pub name: String,
    #[serde(default)]
    pub tablet: bool,
    /// The maker's page about unlocking its boot loader; the list of the first program had none.
    #[serde(default)]
    pub unlock: Option<String>,
    /// Bytes `userdata` must have for the system.
    #[serde(default)]
    pub room: u64,
    /// In the order of writing, the kernel last.
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Part {
    /// Without the letter of the slot.
    pub partition: String,
    pub file: String,
    /// Packed, as it is downloaded.
    pub packed: u64,
    pub size: u64,
    pub sha256: String,
    /// The image is the whole partition: its signature lies in the last bytes.
    #[serde(default)]
    pub whole: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// No way to the server.
    Net(String),
    /// Something else came than was published.
    Wrong,
    /// Made for a newer program.
    Newer,
    /// The person closed the window or turned back.
    Stopped,
}

fn agent() -> ureq::Agent {
    // The second time it is there already.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(10))).timeout_recv_body(Some(Duration::from_secs(900)))
        .timeout_recv_response(Some(Duration::from_secs(20))).build().into()
}

fn net(e: impl std::fmt::Display) -> Trouble {
    Trouble::Net(e.to_string())
}

fn small(a: &ureq::Agent, name: &str) -> Result<Vec<u8>, Trouble> {
    let mut out = vec![];
    a.get(format!("{BASE}{name}")).header("Cache-Control", "no-cache").call().map_err(net)?
        .into_body().into_reader().take(1 << 20).read_to_end(&mut out).map_err(net)?;
    Ok(out)
}

pub fn list() -> Result<List, Trouble> {
    let a = agent();
    let (text, sign) = (small(&a, "list.json")?, small(&a, "list.json.sig")?);
    read(&text, &sign, &KEY)
}

fn read(text: &[u8], sign: &[u8], key: &[u8]) -> Result<List, Trouble> {
    let sign = unhex(std::str::from_utf8(sign).unwrap_or_default().trim()).ok_or(Trouble::Wrong)?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(text, &sign).map_err(|_| Trouble::Wrong)?;
    let format = |v: &serde_json::Value| v["format"].as_u64().unwrap_or(0);
    let v: serde_json::Value = serde_json::from_slice(text).map_err(|_| Trouble::Wrong)?;
    if format(&v) > FORMAT as u64 {
        return Err(Trouble::Newer);
    }
    let l: List = serde_json::from_value(v).map_err(|_| Trouble::Wrong)?;
    let fits = |p: &Part| PARTITIONS.contains(&p.partition.as_str()) && p.size > 0 && p.size <= LARGEST && p.packed <= LARGEST && !p.file.contains("..");
    let good = |d: &Device| d.unlock.as_deref().is_none_or(|u| u.starts_with("https://")) && !d.parts.is_empty() && d.parts.iter().all(fits) && d.parts.last().is_some_and(|p| p.partition == "boot");
    if l.format == FORMAT && l.devices.iter().all(good) { Ok(l) } else { Err(Trouble::Wrong) }
}

fn unhex(t: &str) -> Option<Vec<u8>> {
    (t.len() % 2 == 0 && t.is_ascii()).then(|| (0..t.len() / 2).map(|i| u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()).collect())?
}

/// An image, unpacked and compared. `moved` gets the bytes that came; false stops.
pub fn image(part: &Part, moved: &mut dyn FnMut(u64) -> bool) -> Result<Vec<u8>, Trouble> {
    let a = agent();
    let mut packed: Vec<u8> = Vec::with_capacity(part.packed as usize);
    let mut tries = 0;
    while (packed.len() as u64) < part.packed {
        let before = packed.len();
        match more(&a, part, &mut packed, moved) {
            Err(Trouble::Net(_)) if packed.len() > before || tries < 4 => {
                tries = if packed.len() > before { 0 } else { tries + 1 };
                std::thread::sleep(Duration::from_secs(1 + tries));
            }
            r => r?,
        }
    }
    unpack(part, &packed)
}

fn more(a: &ureq::Agent, part: &Part, packed: &mut Vec<u8>, moved: &mut dyn FnMut(u64) -> bool) -> Result<(), Trouble> {
    let mut ask = a.get(format!("{BASE}{}", part.file));
    if !packed.is_empty() {
        ask = ask.header("Range", format!("bytes={}-", packed.len()));
    }
    let answer = ask.call().map_err(net)?;
    if answer.status() != 206 {
        packed.clear();
    }
    let mut r = answer.into_body().into_reader();
    let mut b = vec![0; 128 << 10];
    loop {
        let n = r.read(&mut b).map_err(net)?;
        if n == 0 {
            return if packed.len() as u64 == part.packed { Ok(()) } else { Err(Trouble::Net("the connection was cut".into())) };
        }
        packed.extend_from_slice(&b[..n]);
        if packed.len() as u64 > part.packed {
            return Err(Trouble::Wrong);
        }
        if !moved(packed.len() as u64) {
            return Err(Trouble::Stopped);
        }
    }
}

fn unpack(part: &Part, packed: &[u8]) -> Result<Vec<u8>, Trouble> {
    let mut out = Vec::with_capacity(part.size as usize);
    flate2::read::GzDecoder::new(packed).take(part.size + 1).read_to_end(&mut out).map_err(|_| Trouble::Wrong)?;
    let sum = ring::digest::digest(&ring::digest::SHA256, &out);
    let same = out.len() as u64 == part.size && unhex(&part.sha256).is_some_and(|s| s == sum.as_ref());
    if same { Ok(out) } else { Err(Trouble::Wrong) }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::io::Write;

    pub fn part(partition: &str, image: &[u8]) -> (Part, Vec<u8>) {
        let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        z.write_all(image).unwrap();
        let packed = z.finish().unwrap();
        let sum = ring::digest::digest(&ring::digest::SHA256, image);
        let sha256 = sum.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        (Part { partition: partition.into(), file: "x".into(), packed: packed.len() as u64, size: image.len() as u64, sha256, whole: false }, packed)
    }

    #[test]
    fn the_key_is_the_one_of_the_updates() {
        let source = include_str!("../../favor-sys/src/signing.rs");
        let b64 = "MCowBQYDK2VwAyEA";
        let line = source.lines().find(|l| l.starts_with(b64)).unwrap();
        let mut bits = String::new();
        for c in line.bytes().filter(|c| *c != b'=') {
            let v = match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, _ => 63 };
            bits += &format!("{v:06b}");
        }
        let bytes: Vec<u8> = (0..bits.len() / 8).map(|i| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap()).collect();
        assert_eq!(bytes[bytes.len() - 32..], KEY, "{:02x?}", &bytes[bytes.len() - 32..]);
    }

    #[test]
    fn only_a_signed_list_with_known_partitions_is_taken() {
        let key = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let sign = |t: &str| key.sign(t.as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let take = |t: &str| read(t.as_bytes(), sign(t).as_bytes(), key.public_key().as_ref());
        let list = |format: u32, part: &str| format!(
            r#"{{"format":{format},"version":"0.7.1","devices":[{{"product":"cupid","name":"Xiaomi 12","parts":[{{"partition":"{part}","file":"a","packed":1,"size":2,"sha256":"00"}}]}}]}}"#);
        assert_eq!(take(&list(1, "boot")).unwrap().devices[0].name, "Xiaomi 12");
        assert_eq!(take(&list(2, "boot")).unwrap_err(), Trouble::Newer);
        for bad in ["persist", "vbmeta", "vendor_boot"] {
            assert_eq!(take(&list(1, bad)).unwrap_err(), Trouble::Wrong, "{bad}");
        }
        let lenovo = |u: &str| list(1, "boot").replace(r#""name":"Xiaomi 12","#, &format!(r#""name":"Lenovo","unlock":"{u}","#));
        assert_eq!(take(&lenovo("https://www.zui.com/iunlock")).unwrap().devices[0].unlock.as_deref(), Some("https://www.zui.com/iunlock"));
        assert_eq!(take(&lenovo("file:///etc/passwd")).unwrap_err(), Trouble::Wrong);
        let (t, s) = (list(1, "boot"), sign(&list(1, "boot")));
        assert_eq!(read(t.replace("Xiaomi", "Xiaome").as_bytes(), s.as_bytes(), key.public_key().as_ref()).unwrap_err(), Trouble::Wrong);
        assert_eq!(read(t.as_bytes(), b"", key.public_key().as_ref()).unwrap_err(), Trouble::Wrong);
    }

    #[test]
    fn an_image_is_compared() {
        let (p, packed) = part("boot", &[5; 9000]);
        assert_eq!(unpack(&p, &packed).unwrap(), [5; 9000]);
        assert_eq!(unpack(&Part { size: 8999, ..p.clone() }, &packed), Err(Trouble::Wrong));
        assert_eq!(unpack(&Part { sha256: "00".repeat(32), ..p.clone() }, &packed), Err(Trouble::Wrong));
        assert_eq!(unpack(&p, &packed[..20]), Err(Trouble::Wrong));
    }

    /// With the internet: `cargo test -p favor-boot-installer -- --ignored`.
    #[test]
    #[ignore]
    fn what_the_server_has_now() {
        let l = list().unwrap();
        for d in &l.devices {
            for p in &d.parts {
                let mut came = 0;
                let i = image(p, &mut |n| { came = n; true }).unwrap();
                println!("{} {}: {} bytes, {came} on the way", d.name, p.partition, i.len());
            }
        }
        assert_eq!(image(&l.devices[0].parts[0], &mut |_| false), Err(Trouble::Stopped));
    }
}
