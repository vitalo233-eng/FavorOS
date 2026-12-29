//! The whole shell answers a pen that is not connected yet: a wave runs from its point over the
//! screen and bends icons, bar and dock on its way; once the pen is found, sparks fly from the point
//! to the card that offers to connect it.

use std::time::{Duration, Instant};

use smithay::{
    backend::renderer::{element::Id, gles::Uniform},
    utils::{Logical, Point, Rectangle, Size},
};

pub const SHADER: &str = include_str!("pen_wave.frag");
pub const BEND_SHADER: &str = include_str!("pen_bend.frag");

const RUNS: f32 = 1.05;
/// The sparks are at the card when its parts come together.
pub const GATHERS: Duration = Duration::from_millis(620);

#[derive(Debug, Clone)]
pub struct PenWave {
    pub id: Id,
    output: String,
    /// The point of the pen on `output`.
    at: Point<f64, Logical>,
    run: Option<Instant>,
    gather: Option<Instant>,
}

/// What the shaders are told. Lengths in heights of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub origin: [f32; 2],
    pub card: [f32; 2],
    pub radius: f32,
    /// 0..1, how far the wave is.
    pub way: f32,
    /// 0..1, how far the sparks are.
    pub gather: f32,
}

impl Default for PenWave {
    fn default() -> Self {
        Self { id: Id::new(), output: String::new(), at: Default::default(), run: None, gather: None }
    }
}

fn part(since: Option<Instant>, now: Instant, lasts: f32) -> Option<f32> {
    let t = now.saturating_duration_since(since?).as_secs_f32() / lasts;
    (t < 1.0).then_some(t)
}

impl PenWave {
    pub fn place(&mut self, output: String, at: Point<f64, Logical>) {
        (self.output, self.at) = (output, at);
    }

    pub fn run(&mut self, now: Instant) {
        self.run = Some(now);
    }

    pub fn gather(&mut self, now: Instant) {
        self.gather = Some(now);
    }

    pub fn moves(&self, now: Instant) -> bool {
        part(self.run, now, RUNS).is_some() || part(self.gather, now, GATHERS.as_secs_f32()).is_some()
    }

    /// `card`: the middle of the card on the screen.
    pub fn sample(&self, output: &str, size: Size<i32, Logical>, card: Point<f64, Logical>, now: Instant) -> Option<Sample> {
        if output != self.output || !self.moves(now) {
            return None;
        }
        let (w, h) = (f64::from(size.w.max(1)), f64::from(size.h.max(1)));
        let [x, y] = [(self.at.x / h) as f32, (self.at.y / h) as f32];
        let far = x.max((w / h) as f32 - x).hypot(y.max(1.0 - y));
        let way = part(self.run, now, RUNS).unwrap_or(0.0);
        Some(Sample {
            origin: [x, y],
            card: [(card.x / h) as f32, (card.y / h) as f32],
            // Off with a jerk, calmer the farther it is.
            radius: (1.0 - (1.0 - way).powf(1.6)) * (far + 0.15),
            way,
            gather: part(self.gather, now, GATHERS.as_secs_f32()).unwrap_or(0.0),
        })
    }
}

impl Sample {
    /// How strongly the layers bend; nothing at the start and at the end, so that none of them jumps.
    pub fn strength(&self) -> f32 {
        (self.way / 0.08).min(1.0) * ((1.0 - self.way) / 0.35).min(1.0)
    }

    /// For the layer at `area` of a screen `height` high.
    pub fn bend(&self, area: Rectangle<f64, Logical>, height: f64) -> Vec<Uniform<'static>> {
        let h = height.max(1.0);
        let rect = [area.loc.x, area.loc.y, area.size.w.max(1.0), area.size.h.max(1.0)].map(|v| (v / h) as f32);
        vec![Uniform::new("u_origin", self.origin), Uniform::new("u_rect", rect), Uniform::new("u_radius", self.radius), Uniform::new("u_strength", self.strength())]
    }

    pub fn light(&self, color: [f32; 3]) -> Vec<Uniform<'static>> {
        let second: [f32; 3] = std::array::from_fn(|i| color[i] * 0.3 + [0.58, 0.36, 1.0][i] * 0.7);
        vec![
            Uniform::new("u_origin", self.origin),
            Uniform::new("u_card", self.card),
            Uniform::new("u_color", color),
            Uniform::new("u_second", second),
            Uniform::new("u_radius", self.radius),
            Uniform::new("u_way", self.way),
            Uniform::new("u_gather", self.gather),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_crosses_the_screen_once() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let size = Size::from((1280, 800));
        let mut w = PenWave::default();
        assert!(!w.moves(t0));
        w.place("DSI-1".into(), (320.0, 400.0).into());
        w.run(t0);
        let see = |w: &PenWave, ms| w.sample("DSI-1", size, (640.0, 600.0).into(), at(ms));
        assert!(w.sample("HDMI-1", size, (0.0, 0.0).into(), at(10)).is_none(), "only the screen of the pen");
        let first = see(&w, 0).unwrap();
        assert_eq!((first.origin, first.radius, first.strength()), ([0.4, 0.5], 0.0, 0.0));
        let mut last = 0.0;
        for ms in (0..1050).step_by(10) {
            let s = see(&w, ms).unwrap();
            assert!(s.radius >= last);
            last = s.radius;
        }
        assert!(last > 1.3 && see(&w, 1040).unwrap().strength() < 0.1);
        assert!(see(&w, 1100).is_none() && !w.moves(at(1100)));
        w.gather(at(2000));
        let s = see(&w, 2310).unwrap();
        assert!(s.way == 0.0 && (s.gather - 0.5).abs() < 0.01 && !w.moves(at(2700)));
    }

    /// Needs a GPU, like `finger_light::tests::finger_frames`: FAVOR_PICTURE is the desktop.
    #[test]
    #[ignore]
    fn pen_frames() {
        use smithay::{
            backend::{
                allocator::Fourcc,
                renderer::{gles::GlesTexture, Bind, ExportMem, Frame, ImportMem, Offscreen, Renderer},
            },
            utils::{Physical, Transform},
        };
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n}"));
        let node = std::env::var("FAVOR_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let dir = std::path::PathBuf::from(var("FAVOR_PREVIEW_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut gles = crate::headless::open_renderer(&node).expect("open GPU");
        let mut cache = crate::render::ShaderCache::default();
        let shaders = cache.get_or_compile(&mut gles).expect("shaders");
        let (w, h) = (1280, 854);
        let picture = image::open(var("FAVOR_PICTURE")).unwrap().resize_exact(w as u32, h as u32, image::imageops::FilterType::Triangle).to_rgba8();
        let picture = gles.import_memory(&image::imageops::flip_vertical(&picture), Fourcc::Abgr8888, (w, h).into(), false).unwrap();
        let t0 = Instant::now();
        let mut wave = PenWave::default();
        wave.place("x".into(), (330.0, 330.0).into());
        wave.run(t0);
        wave.gather(t0 + Duration::from_millis(1100));
        let size = Size::<i32, Physical>::from((w, h));
        let (all, src) = ([Rectangle::from_size(size)], Rectangle::from_size((f64::from(w), f64::from(h)).into()));
        for ms in [40, 150, 300, 450, 650, 850, 1250, 1400, 1550, 1680] {
            let s = wave.sample("x", (w, h).into(), (640.0, 630.0).into(), t0 + Duration::from_millis(ms)).unwrap();
            let mut tex: GlesTexture = gles.create_buffer(Fourcc::Abgr8888, (w, h).into()).unwrap();
            let mut fb = gles.bind(&mut tex).unwrap();
            let mut frame = gles.render(&mut fb, size, Transform::Normal).unwrap();
            let bend = s.bend(Rectangle::from_size((f64::from(w), f64::from(h)).into()), f64::from(h));
            frame.render_texture_from_to(&picture, src, all[0], &all, &[], Transform::Flipped180, 1.0, Some(&shaders.pen_bend), &bend).unwrap();
            frame.render_pixel_shader_to(&shaders.pen_wave, src, all[0], (w, h).into(), Some(&all), 1.0, &s.light([0.22, 0.74, 0.97])).unwrap();
            let _ = frame.finish().unwrap();
            let map = gles.copy_framebuffer(&fb, Rectangle::from_size((w, h).into()), Fourcc::Abgr8888).unwrap();
            let px = gles.map_texture(&map).unwrap();
            image::save_buffer(dir.join(format!("wave-{ms:04}.png")), px, w as u32, h as u32, image::ColorType::Rgba8).unwrap();
        }
    }
}
