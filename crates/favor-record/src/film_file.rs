//! Writes MP4 files: H.264 video and Opus sound. The numbers of all frames come at the end, as
//! phones do it.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Ticks in a second of the video.
pub const TICKS: u32 = 90_000;
pub const RATE: u32 = 48_000;

struct Piece {
    at: u64,
    size: u32,
    /// Its time in ticks of its track.
    time: u64,
    key: bool,
}

pub struct Mp4 {
    file: BufWriter<File>,
    at: u64,
    size: (u32, u32),
    video: Vec<Piece>,
    sound: Vec<Piece>,
    sets: Option<(Vec<u8>, Vec<u8>)>,
    channels: u16,
    /// Samples the sound encoder adds in front.
    lead: u16,
}

fn b(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let n: usize = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut v = Vec::with_capacity(n);
    v.extend((n as u32).to_be_bytes());
    v.extend(kind);
    parts.iter().for_each(|p| v.extend(*p));
    v
}

fn w32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// Parts of a stream of H.264 with marks between them.
pub fn units(s: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= s.len() {
        if s[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (k, a) in starts.iter().enumerate() {
        let mut e = starts.get(k + 1).copied().unwrap_or(s.len());
        while e > a + 3 && s[e - 1] == 0 {
            e -= 1;
        }
        if e > a + 3 {
            out.push(&s[a + 3..e]);
        }
    }
    out
}

impl Mp4 {
    pub fn create(path: &Path, size: (u32, u32), channels: u16, lead: u16) -> io::Result<Self> {
        let mut file = BufWriter::with_capacity(1 << 20, File::create(path)?);
        let head = b(b"ftyp", &[b"isom", &w32(&[0x200]), b"isomiso2avc1mp41"]);
        file.write_all(&head)?;
        // A box that may grow over four gigabytes; its size is written at the end.
        file.write_all(&w32(&[1]))?;
        file.write_all(b"mdat")?;
        file.write_all(&0u64.to_be_bytes())?;
        Ok(Self { file, at: head.len() as u64 + 16, size, video: Vec::new(), sound: Vec::new(), sets: None, channels, lead })
    }

    /// One encoded picture, `time` in ticks from the start.
    pub fn picture(&mut self, stream: &[u8], time: u64) -> io::Result<()> {
        let mut data = Vec::with_capacity(stream.len() + 16);
        let (mut sps, mut pps, mut key) = (None, None, false);
        for u in units(stream) {
            match u[0] & 31 {
                7 => sps = Some(u.to_vec()),
                8 => pps = Some(u.to_vec()),
                9 => {}
                k => {
                    key |= k == 5;
                    data.extend((u.len() as u32).to_be_bytes());
                    data.extend(u);
                }
            }
        }
        if let (Some(s), Some(p), None) = (sps, pps, &self.sets) {
            self.sets = Some((s, p));
        }
        // Nothing can be shown before the first whole picture.
        if data.is_empty() || (self.video.is_empty() && !key) {
            return Ok(());
        }
        let time = self.video.last().map_or(time, |l| time.max(l.time + 1));
        self.video.push(Piece { at: self.at, size: data.len() as u32, time, key });
        self.at += data.len() as u64;
        self.file.write_all(&data)
    }

    pub fn sound(&mut self, packet: &[u8], samples: u32) -> io::Result<()> {
        let time = self.sound.len() as u64 * samples as u64;
        self.sound.push(Piece { at: self.at, size: packet.len() as u32, time, key: true });
        self.at += packet.len() as u64;
        self.file.write_all(packet)
    }

    pub fn pictures(&self) -> usize {
        self.video.len()
    }

    fn table(list: &[Piece], entry: &[u8], last: u32, keys: bool) -> Vec<u8> {
        let mut stts: Vec<(u32, u32)> = Vec::new();
        for (i, p) in list.iter().enumerate() {
            let d = list.get(i + 1).map_or(last, |n| (n.time - p.time) as u32);
            match stts.last_mut() {
                Some(l) if l.1 == d => l.0 += 1,
                _ => stts.push((1, d)),
            }
        }
        let mut t = w32(&[0, stts.len() as u32]);
        stts.iter().for_each(|(n, d)| t.extend(w32(&[*n, *d])));
        let mut sizes = w32(&[0, 0, list.len() as u32]);
        list.iter().for_each(|p| sizes.extend(p.size.to_be_bytes()));
        let mut places = w32(&[0, list.len() as u32]);
        list.iter().for_each(|p| places.extend(p.at.to_be_bytes()));
        let mut all = vec![b(b"stsd", &[&w32(&[0, 1]), entry]), b(b"stts", &[&t]), b(b"stsc", &[&w32(&[0, 1, 1, 1, 1])]), b(b"stsz", &[&sizes]), b(b"co64", &[&places])];
        if keys {
            let k: Vec<u32> = list.iter().enumerate().filter(|(_, p)| p.key).map(|(i, _)| i as u32 + 1).collect();
            all.push(b(b"stss", &[&w32(&[0, k.len() as u32]), &w32(&k)]));
        }
        b(b"stbl", &[&all.concat()])
    }

    #[allow(clippy::too_many_arguments)]
    fn track(id: u32, scale: u32, long: u64, whole: u32, kind: &[u8; 4], size: (u32, u32), head: Vec<u8>, table: Vec<u8>, skip: u32) -> Vec<u8> {
        const ONE: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let volume = if kind == b"soun" { 0x0100_0000 } else { 0 };
        let tkhd = b(b"tkhd", &[&w32(&[3, 0, 0, id, 0, whole, 0, 0, 0, volume]), &w32(&ONE), &w32(&[size.0 << 16, size.1 << 16])]);
        let edit = if skip > 0 { b(b"edts", &[&b(b"elst", &[&w32(&[0, 1, whole, skip, 0x10000])])]) } else { Vec::new() };
        let mdhd = b(b"mdhd", &[&w32(&[0x0100_0000]), &0u64.to_be_bytes(), &0u64.to_be_bytes(), &scale.to_be_bytes(), &long.to_be_bytes(), &w32(&[0x55c4_0000])]);
        let hdlr = b(b"hdlr", &[&w32(&[0, 0]), kind, &w32(&[0, 0, 0]), b"FavorOS\0"]);
        let dinf = b(b"dinf", &[&b(b"dref", &[&w32(&[0, 1]), &b(b"url ", &[&w32(&[1])])])]);
        let mdia = b(b"mdia", &[&mdhd, &hdlr, &b(b"minf", &[&head, &dinf, &table])]);
        b(b"trak", &[&tkhd, &edit, &mdia])
    }

    /// Ends the file; without it the file cannot be read.
    pub fn end(mut self) -> io::Result<()> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "no pictures");
        let (sps, pps) = self.sets.take().ok_or_else(bad)?;
        let n = self.video.len();
        let first = self.video.first().ok_or_else(bad)?.time;
        let step = if n > 1 { (self.video[n - 1].time - first) / (n as u64 - 1) } else { TICKS as u64 / 30 };
        let long = self.video[n - 1].time - first + step;
        let ms = |v: u64, s: u32| (v * 1000 / s as u64) as u32;
        let (w, h) = self.size;

        let avcc = b(b"avcC", &[&[1, sps[1], sps[2], sps[3], 0xff, 0xe1], &(sps.len() as u16).to_be_bytes(), &sps, &[1], &(pps.len() as u16).to_be_bytes(), &pps]);
        let colour = b(b"colr", &[b"nclx", &[0, 1, 0, 1, 0, 1, 0]]);
        let avc1 = b(b"avc1", &[&w32(&[0, 1, 0, 0, 0, 0]), &(w as u16).to_be_bytes(), &(h as u16).to_be_bytes(), &w32(&[0x48_0000, 0x48_0000, 0]), &1u16.to_be_bytes(), &[0; 32], &[0, 0x18, 0xff, 0xff], &avcc, &colour]);
        let mut tracks = Self::track(1, TICKS, long, ms(long, TICKS), b"vide", self.size, b(b"vmhd", &[&w32(&[1, 0, 0])]), Self::table(&self.video, &avc1, step as u32, true), 0);
        let mut whole = ms(long, TICKS);
        if self.sound.len() > 1 {
            let each = self.sound[1].time as u32;
            let heard = (self.sound.len() as u64 * each as u64).saturating_sub(self.lead as u64);
            let dops = b(b"dOps", &[&[0, self.channels as u8], &self.lead.to_be_bytes(), &RATE.to_be_bytes(), &[0, 0, 0]]);
            let opus = b(b"Opus", &[&w32(&[0, 1, 0, 0]), &self.channels.to_be_bytes(), &16u16.to_be_bytes(), &w32(&[0, RATE << 16]), &dops]);
            whole = whole.max(ms(heard, RATE));
            tracks.extend(Self::track(2, RATE, heard + self.lead as u64, ms(heard, RATE), b"soun", (0, 0), b(b"smhd", &[&w32(&[0, 0])]), Self::table(&self.sound, &opus, each, false), self.lead as u32));
        }
        const ONE: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
        let mvhd = b(b"mvhd", &[&w32(&[0, 0, 0, 1000, whole, 0x10000, 0x0100_0000, 0, 0]), &w32(&ONE), &w32(&[0, 0, 0, 0, 0, 0, 3])]);
        self.file.write_all(&b(b"moov", &[&mvhd, &tracks]))?;
        self.file.flush()?;
        let mut f = self.file.into_inner().map_err(|e| e.into_error())?;
        let head = 32u64;
        f.seek(SeekFrom::Start(head + 8))?;
        f.write_all(&(self.at - head).to_be_bytes())?;
        f.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_falls_into_its_parts() {
        let s = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 0];
        assert_eq!(units(&s), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 9]]);
        assert!(units(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn boxes_lie_inside_each_other_and_point_to_the_pictures() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.mp4");
        let mut m = Mp4::create(&p, (640, 480), 2, 312).unwrap();
        // A picture that needs others in front is dropped at the start.
        m.picture(&[0, 0, 1, 0x41, 7], 0).unwrap();
        m.picture(&[0, 0, 1, 0x67, 66, 0, 30, 0, 0, 1, 0x68, 5, 0, 0, 1, 0x65, 1, 2, 3], 3000).unwrap();
        for i in 0..5 {
            m.sound(&[i; 10], 960).unwrap();
        }
        m.picture(&[0, 0, 1, 0x41, 9, 9], 6000).unwrap();
        assert_eq!(m.pictures(), 2);
        m.end().unwrap();
        let f = std::fs::read(&p).unwrap();
        let mut at = 0;
        let mut names = Vec::new();
        while at < f.len() {
            let mut n = u32::from_be_bytes(f[at..at + 4].try_into().unwrap()) as usize;
            if n == 1 {
                n = u64::from_be_bytes(f[at + 8..at + 16].try_into().unwrap()) as usize;
            }
            names.push(String::from_utf8_lossy(&f[at + 4..at + 8]).into_owned());
            at += n;
        }
        assert_eq!((at, names), (f.len(), vec!["ftyp".into(), "mdat".into(), "moov".into()]));
        let co = f.windows(4).position(|w| w == b"co64").unwrap();
        let first = u64::from_be_bytes(f[co + 12..co + 20].try_into().unwrap()) as usize;
        assert_eq!(f[first..first + 8], [0, 0, 0, 4, 0x65, 1, 2, 3]);
    }
}
