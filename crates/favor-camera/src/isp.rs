//! Makes the picture out of what a sensor saw: the finder many times a second and a photo with
//! everything the sensor gave. Runs on the video card of any vendor.

use crate::frame::{lights, Made};
use crate::gl::{Gl, Program, Store, Texture, V};
use crate::hw::v4l::{Bayer, Layout, Raw};
use crate::shaders;
use crate::tuning::{Tuning, GRID};

/// How the picture should look; all of it can be changed by hand.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// Dark places brought up and bright ones brought down, 0..1.
    pub shadows: f32,
    pub highlights: f32,
    pub contrast: f32,
    pub colour: f32,
    /// Warmer above zero, colder below.
    pub warmth: f32,
    pub mono: bool,
    pub sharp: f32,
    /// How much noise is taken away: 1 is what the sensor makes.
    pub calm: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self { shadows: 0.35, highlights: 0.4, contrast: 1.08, colour: 1.08, warmth: 0.0, mono: false, sharp: 0.7, calm: 1.0 }
    }
}

/// Where a picture is taken from and how it is turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// Quarters clockwise.
    pub turn: u32,
    pub mirror: bool,
    /// Left, top, width and height of the part shown, of one.
    pub crop: [f32; 4],
    pub zebra: bool,
    pub peak: bool,
}

impl Default for View {
    fn default() -> Self {
        Self { turn: 0, mirror: false, crop: [0.0, 0.0, 1.0, 1.0], zebra: false, peak: false }
    }
}

impl View {
    /// The part of a `w`×`h` frame that fills a picture `aspect` wide against its height (as seen,
    /// after the turn), `zoom` times nearer, around `centre`.
    pub fn part(mut self, w: u32, h: u32, aspect: f32, zoom: f32, centre: [f32; 2]) -> Self {
        let a = if self.turn % 2 == 0 { aspect } else { 1.0 / aspect };
        let own = w as f32 / h as f32;
        let (cw, ch) = if a > own { (1.0, own / a) } else { (a / own, 1.0) };
        let z = zoom.max(1.0);
        let (cw, ch) = (cw / z, ch / z);
        self.crop = [(centre[0] - cw / 2.0).clamp(0.0, 1.0 - cw), (centre[1] - ch / 2.0).clamp(0.0, 1.0 - ch), cw, ch];
        self
    }

    /// Size of the picture in pixels of the frame.
    pub fn size(&self, w: u32, h: u32) -> (u32, u32) {
        let even = |v: f32| ((v.round() as u32) & !1).max(2);
        let (a, b) = (even(self.crop[2] * w as f32), even(self.crop[3] * h as f32));
        if self.turn % 2 == 0 { (a, b) } else { (b, a) }
    }
}

/// What the measurements say about the light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    /// Red and blue against green.
    pub white: [f32; 2],
    pub kelvin: f32,
    /// Added after the sensor.
    pub gain: f32,
    /// Noise of a frame: with the light, and always.
    pub noise: [f32; 2],
}

const SMALL: (u32, u32) = (160, 120);

struct Programs {
    planes: Program,
    made: Program,
    four: Program,
    whole: Program,
    steady: Program,
    small: Program,
    blur: Program,
    line: Program,
    view: Program,
    green: Program,
    colours: Program,
    flat: Program,
    calm: Program,
    finish: Program,
}

pub struct Isp {
    pub gl: Gl,
    p: Programs,
    /// Bytes of the frame, planes now and before.
    raw: Option<(Texture, Texture, Texture)>,
    ready: Option<Texture>,
    small: [Texture; 2],
    falloff: Option<(f32, Texture)>,
    tuning: Tuning,
    red: (u32, u32),
    fresh: bool,
    /// The chip made the picture, in so many pieces of its curve.
    made: Option<Made>,
    /// The planes hold the brightness of four pixels, not three colours.
    four: bool,
    curve: Option<(u32, Texture)>,
    /// Frames of the chip as the card reads them where they lie, by their number; and a place
    /// for copies where it cannot.
    there: Vec<Option<(Texture, Texture)>>,
    copy: Option<(Texture, Texture)>,
}

impl Isp {
    pub fn new(gl: Gl, tuning: Tuning) -> Result<Self, String> {
        let p = Programs {
            planes: gl.program(&shaders::planes())?,
            made: gl.program(&shaders::made())?,
            four: gl.program(&shaders::four())?,
            whole: gl.program(&shaders::whole())?,
            steady: gl.program(&shaders::steady())?,
            small: gl.program(&shaders::small(SMALL.0, SMALL.1))?,
            blur: gl.program(&shaders::blur(9))?,
            line: gl.program(&shaders::line())?,
            view: gl.program(&shaders::view())?,
            green: gl.program(&shaders::green())?,
            colours: gl.program(&shaders::colours())?,
            flat: gl.program(&shaders::flat())?,
            calm: gl.program(&shaders::calm())?,
            finish: gl.program(&shaders::finish())?,
        };
        let small = [gl.texture(SMALL.0, SMALL.1, Store::Half, None)?, gl.texture(SMALL.0, SMALL.1, Store::Half, None)?];
        Ok(Self { gl, p, raw: None, ready: None, small, falloff: None, tuning, red: (0, 0), fresh: true, made: None, four: false, curve: None, there: Vec::new(), copy: None })
    }

    /// Another camera: nothing of the one before is left.
    pub fn change(&mut self, tuning: Tuning) {
        self.tuning = tuning;
        if let Some((a, b, c)) = self.raw.take() {
            for t in [a, b, c] {
                    self.gl.free(t);
                }
        }
        self.leave();
        if let Some(t) = self.ready.take() {
            self.gl.free(t);
        }
        if let Some((_, t)) = self.falloff.take() {
            self.gl.free(t);
        }
        self.fresh = true;
    }

    /// Lets go of the memory of frames.
    pub fn leave(&mut self) {
        for (a, b) in self.there.drain(..).flatten().chain(self.copy.take()) {
            self.gl.free(a);
            self.gl.free(b);
        }
    }

    fn curve(&mut self, pieces: u32) -> Result<(), String> {
        if self.curve.as_ref().is_none_or(|c| c.0 != pieces) {
            let bytes: Vec<u8> = lights(pieces).iter().flat_map(|v| [*v; 3]).flat_map(|v| v.to_ne_bytes()).collect();
            if let Some((_, t)) = self.curve.replace((pieces, self.gl.texture(256, 1, Store::Rgb16f, Some(&bytes))?)) {
                self.gl.free(t);
            }
        }
        Ok(())
    }

    /// Room for planes of `w`×`h`, for frames that do not come as bytes of a sensor.
    fn room(&mut self, w: u32, h: u32) -> Result<(), String> {
        if self.raw.as_ref().is_none_or(|r| (r.0.w, r.1.w, r.1.h) != (1, w, h)) {
            if let Some((a, b, c)) = self.raw.take() {
                for t in [a, b, c] {
                    self.gl.free(t);
                }
            }
            self.raw = Some((self.gl.texture(1, 1, Store::Bytes, None)?, self.gl.deep(w, h, Store::Half)?, self.gl.deep(w, h, Store::Half)?));
            self.fresh = true;
        }
        Ok(())
    }

    /// Brightness and colour of a finished frame as textures.
    fn upload(&mut self, data: &[u8], l: Layout) -> Result<(), String> {
        let (w, h) = (l.width & !1, l.height & !1);
        if self.copy.as_ref().is_none_or(|t| (t.0.w, t.0.h) != (w, h)) {
            if let Some((a, b)) = self.copy.take() {
                self.gl.free(a);
                self.gl.free(b);
            }
            self.copy = Some((self.gl.texture(w, h, Store::One, None)?, self.gl.texture(w / 2, h / 2, Store::Two, None)?));
        }
        let (a, b) = self.copy.as_ref().unwrap();
        let (st, h) = (l.stride as usize, l.height as usize);
        self.gl.fill(a, data, st);
        self.gl.fill(b, data.get(st * h..).ok_or("a torn frame")?, st);
        Ok(())
    }

    /// Takes a frame the chip has finished. `from` is its number and its memory: the card reads it
    /// there if it can, and is done with it when this returns.
    pub fn take_made(&mut self, data: &[u8], from: Option<(usize, std::os::fd::RawFd)>, l: Layout, made: Made, noise: [f32; 2], keep: f32) -> Result<(), String> {
        let (w, h) = (l.width & !1, l.height & !1);
        self.curve(made.pieces)?;
        self.room(w / 2, h / 2)?;
        let mut at = None;
        if let Some((i, fd)) = from {
            if self.there.len() <= i {
                self.there.resize_with(i + 1, || None);
            }
            // Once it could not, it is not asked again.
            if self.there[i].is_none() && self.copy.is_none() {
                self.there[i] = self.gl.import(fd, 0, l.stride, (w, h), Store::One).and_then(|a| match self.gl.import(fd, l.stride * l.height, l.stride, (w / 2, h / 2), Store::Two) {
                    Some(b) => Some((a, b)),
                    None => {
                        self.gl.free(a);
                        None
                    }
                });
            }
            at = self.there[i].is_some().then_some(i);
        }
        if at.is_none() {
            self.upload(data, l)?;
        }
        let (_, now, before) = self.raw.as_mut().unwrap();
        std::mem::swap(now, before);
        let (a, b) = at.map_or_else(|| self.copy.as_ref().unwrap(), |i| self.there[i].as_ref().unwrap());
        let inputs = [("bright", a), ("colour", b), ("curve", &self.curve.as_ref().unwrap().1)];
        let values = [("white", V::F2(made.white))];
        if keep <= 0.0 || self.fresh {
            self.gl.draw(&self.p.made, now, &inputs, &values);
        } else {
            let t = self.gl.texture(now.w, now.h, Store::Half, None)?;
            self.gl.draw(&self.p.made, &t, &inputs, &values);
            self.gl.draw(&self.p.steady, now, &[("now", &t), ("before", before)], &[("noise", V::F2(noise)), ("keep", V::F(keep))]);
            self.gl.free(t);
        }
        (self.fresh, self.made, self.four) = (false, Some(made), false);
        self.gl.copies(&self.raw.as_ref().unwrap().1);
        if at.is_some() {
            // The chip writes there again as soon as it is given back.
            self.gl.finish();
        }
        Ok(())
    }

    /// Takes a finished frame for a photo: the planes hold the brightness of every pixel,
    /// `colour` its colour.
    pub fn take_four(&mut self, data: &[u8], l: Layout, made: Made) -> Result<(), String> {
        self.curve(made.pieces)?;
        self.room((l.width & !1) / 2, (l.height & !1) / 2)?;
        self.upload(data, l)?;
        let (y, _) = self.copy.as_ref().unwrap();
        self.gl.draw(&self.p.four, &self.raw.as_ref().unwrap().1, &[("bright", y), ("curve", &self.curve.as_ref().unwrap().1)], &[]);
        self.gl.copies(&self.raw.as_ref().unwrap().1);
        (self.fresh, self.made, self.four) = (true, Some(made), true);
        Ok(())
    }

    /// Takes a raw frame. `keep` is how much of the frames before stays where nothing moves.
    pub fn take(&mut self, data: &[u8], l: Layout, raw: Raw, bayer: Bayer, noise: [f32; 2], keep: f32) -> Result<(), String> {
        if self.raw.as_ref().is_none_or(|r| (r.0.w, r.0.h, r.1.w) != (l.stride.div_ceil(4), l.height, l.width / 2)) {
            if let Some((a, b, c)) = self.raw.take() {
                for t in [a, b, c] {
                    self.gl.free(t);
                }
            }
            let (w, h) = (l.width / 2, l.height / 2);
            self.raw = Some((self.gl.texture(l.stride.div_ceil(4), l.height, Store::Bytes, None)?, self.gl.deep(w, h, Store::Half)?, self.gl.deep(w, h, Store::Half)?));
            self.fresh = true;
        }
        let (bytes, now, before) = self.raw.as_mut().unwrap();
        std::mem::swap(now, before);
        self.gl.fill(bytes, data, l.stride as usize);
        self.red = bayer.red();
        let values = [
            ("bits", V::I(raw.bits as i32)),
            ("packed_", V::I(raw.packed as i32)),
            ("red", V::I2(self.red.0 as i32, self.red.1 as i32)),
            ("black", V::F(self.tuning.black)),
        ];
        if keep <= 0.0 || self.fresh {
            self.gl.draw(&self.p.planes, now, &[("raw", bytes)], &values);
        } else {
            let t = self.gl.texture(now.w, now.h, Store::Half, None)?;
            self.gl.draw(&self.p.planes, &t, &[("raw", bytes)], &values);
            self.gl.draw(&self.p.steady, now, &[("now", &t), ("before", before)], &[("noise", V::F2(noise)), ("keep", V::F(keep))]);
            self.gl.free(t);
        }
        (self.fresh, self.made, self.four) = (false, None, false);
        self.gl.copies(&self.raw.as_ref().unwrap().1);
        Ok(())
    }

    /// How long each step of the finder takes, in milliseconds: `w`×`h` of a sensor for a window of `to`.
    pub fn bench(&mut self, w: u32, h: u32, to: (u32, u32), turns: u32) -> Result<Vec<(&'static str, f32)>, String> {
        let l = Layout { width: w, height: h, stride: w / 4 * 5, format: 0 };
        let raw = Raw { bayer: Bayer::Bggr, bits: 10, packed: true };
        let mut dice = crate::sim::Dice(7);
        let data: Vec<u8> = (0..l.stride * h).map(|_| (60.0 + dice.next() * 9.0) as u8).collect();
        let light = Light { white: [1.8, 1.6], kelvin: 5000.0, gain: 1.0, noise: [1e-4, 1e-6] };
        let out = self.gl.texture(to.0, to.1, Store::Rgba8, None)?;
        let view = View { turn: 1, ..View::default() }.part(w, h, to.0 as f32 / to.1 as f32, 1.0, [0.5, 0.5]);
        self.take(&data, l, raw, raw.bayer, light.noise, 0.0)?;
        self.take(&data, l, raw, raw.bayer, light.noise, 0.72)?;
        self.view(&out, &view, &Look::default(), &light)?;
        self.gl.finish();
        let mut all: Vec<(&'static str, f32)> = Vec::new();
        let mut add = |n: &'static str, t: std::time::Instant| {
            let ms = t.elapsed().as_secs_f32() * 1000.0 / turns as f32;
            match all.iter_mut().find(|a| a.0 == n) {
                Some(a) => a.1 += ms,
                None => all.push((n, ms)),
            }
        };
        let now = std::time::Instant::now;
        for _ in 0..turns {
            let (bytes, a, b) = self.raw.as_ref().unwrap();
            let t = now();
            self.gl.fill(bytes, &data, l.stride as usize);
            self.gl.finish();
            add("fill", t);
            let t = now();
            let values = [("bits", V::I(10)), ("packed_", V::I(1)), ("red", V::I2(1, 1)), ("black", V::F(self.tuning.black))];
            self.gl.draw(&self.p.planes, a, &[("raw", bytes)], &values);
            self.gl.finish();
            add("planes", t);
            let t = now();
            self.gl.draw(&self.p.steady, b, &[("now", a), ("before", a)], &[("noise", V::F2(light.noise)), ("keep", V::F(0.72))]);
            self.gl.finish();
            add("steady", t);
            let t = now();
            self.gl.copies(b);
            self.gl.finish();
            add("copies", t);
            let t = now();
            self.measure(&light)?;
            self.gl.finish();
            add("measure", t);
            let t = now();
            self.view(&out, &view, &Look::default(), &light)?;
            self.gl.finish();
            add("measure+view", t);
            let t = now();
            drop(self.gl.read(&out, 0, 0, to.0, to.1));
            add("read", t);
            let t = now();
            self.take(&data, l, raw, raw.bayer, light.noise, 0.72)?;
            self.view(&out, &view, &Look::default(), &light)?;
            self.gl.finish();
            add("whole", t);
        }
        Ok(all)
    }

    /// Takes planes made elsewhere: several frames in one.
    pub fn take_planes(&mut self, t: Texture) {
        self.gl.copies(&t);
        if let Some(r) = self.raw.as_mut() {
            self.gl.free(std::mem::replace(&mut r.1, t));
        }
        // What comes next must not mix with this.
        self.fresh = true;
    }

    /// Colour of the frame `take_four` took last.
    pub fn colour(&self) -> Option<&Texture> {
        self.copy.as_ref().filter(|_| self.four).map(|c| &c.1)
    }

    /// Black of the sensor in parts of the full range.
    pub fn black(&self) -> f32 {
        self.tuning.black
    }

    pub fn planes(&self) -> Option<&Texture> {
        self.raw.as_ref().map(|r| &r.1)
    }

    /// Takes a finished picture (RGBA) of a camera that makes it itself.
    pub fn take_ready(&mut self, rgba: &[u8], w: u32, h: u32) -> Result<(), String> {
        if self.ready.as_ref().is_none_or(|t| (t.w, t.h) != (w, h)) {
            if let Some(t) = self.ready.take() {
                self.gl.free(t);
            }
            self.ready = Some(self.gl.deep(w, h, Store::Rgba8)?);
        }
        let t = self.ready.as_ref().unwrap();
        self.gl.put(t, rgba);
        self.gl.copies(t);
        Ok(())
    }

    fn source(&self) -> Result<(&Texture, bool), String> {
        self.ready.as_ref().map(|t| (t, true)).or(self.raw.as_ref().map(|r| (&r.1, false))).ok_or_else(|| "no frame yet".into())
    }

    fn falloff(&mut self, kelvin: f32) -> Result<(), String> {
        if self.ready.is_some() || self.falloff.as_ref().is_some_and(|f| (f.0 / kelvin - 1.0).abs() < 0.03) {
            return Ok(());
        }
        if let Some(v) = self.tuning.falloff(kelvin) {
            let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_ne_bytes()).collect();
            let t = self.gl.texture(GRID as u32, GRID as u32, Store::Rgb16f, Some(&bytes))?;
            if let Some((_, old)) = self.falloff.replace((kelvin, t)) {
                self.gl.free(old);
            }
        }
        Ok(())
    }

    fn white(light: &Light) -> [f32; 3] {
        [light.white[0], 1.0, light.white[1]]
    }

    /// Finds the light of each place of the picture.
    fn measure(&self, light: &Light) -> Result<(), String> {
        let (src, ready) = self.source()?;
        let [a, b] = &self.small;
        let none = &self.small[1];
        let f = self.falloff.as_ref().filter(|_| !ready).map(|f| &f.1);
        self.gl.draw(
            &self.p.small,
            a,
            &[("src", src), ("falloff", f.unwrap_or(none))],
            &[("ready", V::I(ready as i32)), ("white", V::F3(if self.four { [1.0; 3] } else { Self::white(light) })), ("gain", V::F(light.gain)), ("has_falloff", V::I(f.is_some() as i32))],
        );
        for (p, from, to, x, y) in [(true, a, b, 1, 0), (true, b, a, 0, 1), (false, a, b, 0, 0), (true, b, a, 1, 0), (true, a, b, 0, 1)] {
            if p {
                self.gl.draw(&self.p.blur, to, &[("src", from)], &[("dir", V::I2(x, y))]);
            } else {
                self.gl.draw(&self.p.line, to, &[("src", from)], &[]);
            }
        }
        Ok(())
    }

    fn look(&self, look: &Look, light: &Light, ready: bool) -> Vec<(&'static str, V)> {
        let m = if ready { [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] } else { self.tuning.matrix(light.kelvin) };
        let w = look.warmth;
        vec![
            ("matrix", V::M3(m)),
            ("gain", V::F(light.gain)),
            ("shadows", V::F(look.shadows)),
            ("highlights", V::F(look.highlights)),
            ("contrast", V::F(look.contrast)),
            ("colour", V::F(look.colour)),
            ("tint", V::F3([1.0 + 0.18 * w, 1.0, 1.0 - 0.22 * w])),
            ("mono", V::I(look.mono as i32)),
            ("white", V::F3(Self::white(light))),
            ("red", V::I2(self.red.0 as i32, self.red.1 as i32)),
        ]
    }

    fn place(&self, v: &View, size: (u32, u32)) -> Vec<(&'static str, V)> {
        vec![("crop", V::F4(v.crop)), ("turn", V::I2((v.turn % 4) as i32, v.mirror as i32)), ("size", V::F2([size.0 as f32, size.1 as f32]))]
    }

    /// Draws the finder.
    pub fn view(&mut self, to: &Texture, v: &View, look: &Look, light: &Light) -> Result<(), String> {
        self.falloff(light.kelvin)?;
        self.measure(light)?;
        let (src, ready) = self.source()?;
        let f = self.falloff.as_ref().filter(|_| !ready).map(|f| &f.1);
        let mut u = self.look(look, light, ready);
        u.extend(self.place(v, (to.w, to.h)));
        u.extend([
            ("ready", V::I(ready as i32)),
            ("has_falloff", V::I(f.is_some() as i32)),
            ("whole", V::I(self.made.is_some() as i32)),
            ("zebra", V::I(v.zebra as i32)),
            ("peak", V::I(v.peak as i32)),
            ("calm", V::F(look.calm.min(1.0))),
            ("noise", V::F2(light.noise)),
        ]);
        self.gl.draw(&self.p.view, to, &[("src", src), ("line", &self.small[1]), ("falloff", f.unwrap_or(&self.small[1]))], &u);
        Ok(())
    }

    /// Makes the photo: RGBA rows, width and height.
    pub fn photo(&mut self, v: &View, look: &Look, light: &Light) -> Result<(Vec<u8>, u32, u32), String> {
        self.photo_of(v, look, light, None)
    }

    /// The same for several frames in one; `count` tells how many each place got.
    pub fn photo_of(&mut self, v: &View, look: &Look, light: &Light, count: Option<&Texture>) -> Result<(Vec<u8>, u32, u32), String> {
        let t = self.photo_texture(v, look, light, count)?;
        let out = (self.gl.read(&t, 0, 0, t.w, t.h), t.w, t.h);
        self.gl.free(t);
        Ok(out)
    }

    /// The photo still on the video card, with room for smaller copies.
    pub fn photo_texture(&mut self, v: &View, look: &Look, light: &Light, count: Option<&Texture>) -> Result<Texture, String> {
        self.falloff(light.kelvin)?;
        self.measure(light)?;
        let (src, ready) = self.source()?;
        if ready {
            let (w, h) = v.size(src.w, src.h);
            let to = self.gl.deep(w, h, Store::Rgba8)?;
            self.view(&to, &View { zebra: false, peak: false, ..*v }, look, light)?;
            return Ok(to);
        }
        let (fw, fh) = (src.w * 2, src.h * 2);
        let white = Self::white(light);
        let red = || ("red", V::I2(self.red.0 as i32, self.red.1 as i32));
        let mut a = self.gl.texture(fw, fh, Store::Half, None)?;
        let mut b = self.gl.texture(fw, fh, Store::Half, None)?;
        match (self.made.filter(|_| self.four), count) {
            (Some(m), Some(c)) => self.gl.draw(&self.p.whole, &b, &[("src", src), ("count", c), ("curve", &self.curve.as_ref().ok_or("no curve")?.1)], &[("pieces", V::F(m.pieces as f32))]),
            _ => {
                self.gl.draw(&self.p.green, &a, &[("src", src)], &[red(), ("white", V::F3(white))]);
                self.gl.draw(&self.p.colours, &b, &[("src", &a)], &[red()]);
            }
        }
        let noise = || ("noise", V::F2(light.noise));
        // Stretched colours have stretched noise.
        let more = ((white[0] + white[1] + white[2]) / 3.0).max(1.0).sqrt();
        self.gl.draw(&self.p.flat, &a, &[("src", &b), ("count", count.unwrap_or(&self.small[1]))], &[noise(), ("has_count", V::I(count.is_some() as i32))]);
        // The noise is one everywhere now; colour is noisier than brightness, and its spots wider.
        for (i, (bright, colour)) in [(1.7, 5.0), (1.1, 4.0), (0.7, 3.0), (0.4, 2.2), (0.2, 1.6), (0.0, 1.2)].iter().enumerate() {
            let s = V::F2([bright * look.calm * more, colour * look.calm * more]);
            self.gl.draw(&self.p.calm, &b, &[("src", &a)], &[("far", V::I(1 << i)), ("strength", s)]);
            std::mem::swap(&mut a, &mut b);
        }
        let (w, h) = v.size(fw, fh);
        let to = self.gl.deep(w, h, Store::Rgba8)?;
        let f = self.falloff.as_ref().map(|f| &f.1);
        let mut u = self.look(look, light, false);
        u.extend(self.place(v, (w, h)));
        u.extend([noise(), ("has_falloff", V::I(f.is_some() as i32)), ("sharp", V::F(look.sharp)), ("calm", V::F(look.calm.min(1.0)))]);
        self.gl.draw(&self.p.finish, &to, &[("src", &a), ("line", &self.small[1]), ("falloff", f.unwrap_or(&self.small[1]))], &u);
        for t in [a, b] {
            self.gl.free(t);
        }
        Ok(to)
    }
}
