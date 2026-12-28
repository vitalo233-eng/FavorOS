//! Finds speech in the sound and cuts it where the speaker pauses.

pub const RATE: usize = 16_000;
/// 20 ms.
pub const FRAME: usize = RATE / 50;

/// A piece ends after this much quiet.
const PAUSE: usize = 25;
/// …or here, so the text does not wait for a pause that never comes.
const LONGEST: usize = 6 * 50;
/// Shorter ones are clicks.
const SHORTEST: usize = 15;
/// Kept from before the first loud frame: the beginning of a word is quiet.
const BEFORE: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// In frames since the start.
    pub from: usize,
    pub to: usize,
    pub samples: Vec<i16>,
}

pub struct Cutter {
    /// How loud it is when nobody speaks; follows the room, the hum or the music.
    floor: f32,
    frame: usize,
    before: std::collections::VecDeque<Vec<i16>>,
    piece: Vec<i16>,
    from: usize,
    loud: usize,
    quiet: usize,
    /// Samples of an unfinished frame.
    rest: Vec<i16>,
}

impl Default for Cutter {
    fn default() -> Self {
        Cutter { floor: 0.004, frame: 0, before: Default::default(), piece: vec![], from: 0, loud: 0, quiet: 0, rest: vec![] }
    }
}

pub fn loudness(samples: &[i16]) -> f32 {
    let sum: f64 = samples.iter().map(|s| (f64::from(*s) / 32768.0).powi(2)).sum();
    (sum / samples.len().max(1) as f64).sqrt() as f32
}

impl Cutter {
    pub fn push(&mut self, samples: &[i16], out: &mut Vec<Piece>) {
        self.rest.extend_from_slice(samples);
        let all = std::mem::take(&mut self.rest);
        let mut frames = all.chunks_exact(FRAME);
        for f in &mut frames {
            self.one(f, out);
        }
        self.rest = frames.remainder().to_vec();
    }

    fn one(&mut self, f: &[i16], out: &mut Vec<Piece>) {
        let v = loudness(f);
        // Down at once, up slowly: a sentence must not become the new quiet.
        self.floor = if v < self.floor { v.max(0.0005) } else { self.floor + (v - self.floor) * 0.002 };
        // Somebody speaking over loud music is still to be heard.
        self.floor = self.floor.min(0.02);
        let speaks = v > (self.floor * 2.5).max(0.006);
        if self.piece.is_empty() {
            if speaks {
                self.from = self.frame - self.before.len();
                self.piece = self.before.drain(..).flatten().collect();
                self.piece.extend_from_slice(f);
                (self.loud, self.quiet) = (1, 0);
            } else {
                self.before.push_back(f.to_vec());
                if self.before.len() > BEFORE {
                    self.before.pop_front();
                }
            }
        } else {
            self.piece.extend_from_slice(f);
            if speaks {
                self.loud += 1;
                self.quiet = 0;
            } else {
                self.quiet += 1;
            }
            let long = self.piece.len() / FRAME;
            // Past two thirds even a short breath is a better place than the middle of a word.
            let enough = if long > LONGEST * 2 / 3 { 6 } else { PAUSE };
            if self.quiet >= enough || long >= LONGEST {
                self.end(out);
            }
        }
        self.frame += 1;
    }

    fn end(&mut self, out: &mut Vec<Piece>) {
        let samples = std::mem::take(&mut self.piece);
        if self.loud >= SHORTEST {
            out.push(Piece { from: self.from, to: self.from + samples.len() / FRAME, samples });
        }
    }
}

/// Mono, 16 bit, 16 kHz: what whisper.cpp reads.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&bytes.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, level: f32) -> Vec<i16> {
        (0..RATE * ms / 1000).map(|i| ((i as f32 * 0.12).sin() * level * 32767.0) as i16).collect()
    }

    fn cut(parts: &[Vec<i16>]) -> Vec<Piece> {
        let (mut c, mut out) = (Cutter::default(), vec![]);
        // Blocks of an odd size, as they come from a pipe.
        for b in parts.concat().chunks(777) {
            c.push(b, &mut out);
        }
        out
    }

    #[test]
    fn sentences_are_cut_at_the_pauses() {
        let p = cut(&[tone(500, 0.0), tone(1500, 0.3), tone(800, 0.0), tone(1000, 0.2), tone(800, 0.0)]);
        assert_eq!(p.len(), 2);
        // The 200 ms before belong to it.
        assert_eq!(p[0].from, 15);
        assert!((1500..=2300).contains(&(p[0].samples.len() * 1000 / RATE)));
        assert!(p[1].from * 20 >= 2500 && p[1].to > p[1].from);
    }

    #[test]
    fn silence_and_clicks_are_nothing() {
        assert!(cut(&[tone(5000, 0.0)]).is_empty());
        assert!(cut(&[tone(500, 0.0), tone(60, 0.6), tone(2000, 0.0)]).is_empty());
    }

    #[test]
    fn a_hum_becomes_the_quiet() {
        let p = cut(&[tone(30_000, 0.01), tone(1000, 0.3), tone(1000, 0.01)]);
        assert!(p.last().is_some_and(|l| l.from * 20 > 29_000 && l.to * 20 < 32_000));
    }

    #[test]
    fn speech_without_pauses_is_shown_on_the_way() {
        let p = cut(&[tone(20_000, 0.3)]);
        assert!(p.len() >= 3 && p.iter().all(|p| p.samples.len() <= LONGEST * FRAME));
    }

    #[test]
    fn a_sound_file_whisper_can_read() {
        let w = wav(&[0, 1000, -1000]);
        assert_eq!((&w[..4], &w[8..16], w.len()), (&b"RIFF"[..], &b"WAVEfmt "[..], 50));
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
    }
}
