//! Smooth vector sparkline area graphs rendered via `iced::widget::canvas`.

use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke};
use iced::{Color, Element, Length, Point, Rectangle, Renderer, Theme};

pub struct Sparkline {
    values: Vec<f32>,
    accent: Color,
    grid_color: Color,
}

impl Sparkline {
    pub fn new(values: Vec<f32>, accent: Color, dark: bool) -> Self {
        let grid_color = if dark {
            Color::from_rgba8(255, 255, 255, 0.07)
        } else {
            Color::from_rgba8(15, 23, 42, 0.08)
        };
        Self {
            values,
            accent,
            grid_color,
        }
    }

    pub fn view<'a, Message: 'a>(self, height: f32) -> Element<'a, Message> {
        canvas::Canvas::new(self)
            .width(Length::Fill)
            .height(Length::Fixed(height))
            .into()
    }
}

impl<Message> canvas::Program<Message> for Sparkline {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width;
        let h = bounds.height;
        if w <= 4.0 || h <= 4.0 || self.values.len() < 2 {
            return vec![frame.into_geometry()];
        }

        // Subtle horizontal reference gridlines (25%, 50%, 75%)
        for frac in [0.25_f32, 0.50, 0.75] {
            let y = h * frac;
            let line = Path::line(Point::new(0.0, y), Point::new(w, y));
            frame.stroke(
                &line,
                Stroke::default()
                    .with_width(1.0)
                    .with_color(self.grid_color),
            );
        }

        let n = self.values.len();
        let pad_y = 6.0_f32;
        let usable_h = (h - pad_y * 2.0).max(1.0);
        let step_x = w / (n - 1) as f32;

        let pts: Vec<Point> = self
            .values
            .iter()
            .enumerate()
            .map(|(i, &val)| {
                let x = i as f32 * step_x;
                let norm = (val / 100.0).clamp(0.0, 1.0);
                let y = pad_y + (1.0 - norm) * usable_h;
                Point::new(x, y)
            })
            .collect();

        // Smooth cubic Bezier curve + translucent filled area under the curve
        let fill_path = Path::new(|b| {
            b.move_to(Point::new(pts[0].x, h));
            b.line_to(pts[0]);
            for i in 0..pts.len() - 1 {
                let p0 = pts[i];
                let p1 = pts[i + 1];
                let mid_x = (p0.x + p1.x) * 0.5;
                b.bezier_curve_to(Point::new(mid_x, p0.y), Point::new(mid_x, p1.y), p1);
            }
            b.line_to(Point::new(pts[pts.len() - 1].x, h));
            b.close();
        });

        let fill_color = Color::from_rgba(self.accent.r, self.accent.g, self.accent.b, 0.18);
        frame.fill(&fill_path, fill_color);

        // Soft outer glow stroke
        let stroke_path = Path::new(|b| {
            b.move_to(pts[0]);
            for i in 0..pts.len() - 1 {
                let p0 = pts[i];
                let p1 = pts[i + 1];
                let mid_x = (p0.x + p1.x) * 0.5;
                b.bezier_curve_to(Point::new(mid_x, p0.y), Point::new(mid_x, p1.y), p1);
            }
        });

        frame.stroke(
            &stroke_path,
            Stroke::default()
                .with_width(5.0)
                .with_color(Color::from_rgba(
                    self.accent.r,
                    self.accent.g,
                    self.accent.b,
                    0.22,
                )),
        );
        frame.stroke(
            &stroke_path,
            Stroke::default().with_width(2.2).with_color(self.accent),
        );

        // Luminous live endpoint dot
        if let Some(&last) = pts.last() {
            let halo = Path::circle(last, 6.0);
            frame.fill(
                &halo,
                Color::from_rgba(self.accent.r, self.accent.g, self.accent.b, 0.30),
            );
            let dot = Path::circle(last, 3.0);
            frame.fill(&dot, Color::WHITE);
        }

        vec![frame.into_geometry()]
    }
}
