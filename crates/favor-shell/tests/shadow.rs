//! The compact shadows of our copy of `i-slint-core` (`graphics/boxshadow.rs`): the vendored crate
//! cannot run tests of its own.

use i_slint_core::graphics::boxshadow::{drop_slices, BoxShadowOptions};
use i_slint_core::graphics::euclid;
use i_slint_core::lengths::PhysicalBorderRadius;
use i_slint_core::{Brush, Color};

fn shadow(width: f32, height: f32, radius: f32) -> BoxShadowOptions {
    let size = euclid::size2(width, height);
    let r = PhysicalBorderRadius::new_uniform(radius);
    BoxShadowOptions {
        source: Some((
            Brush::SolidColor(Color::from_rgb_u8(1, 2, 3)),
            i_slint_core::item_rendering::BorderRectLayout {
                brush_size: size,
                outer_radius: r,
                background_rect: euclid::Rect::from_size(size),
                background_radius: r,
                border_rect: euclid::Rect::from_size(size),
                border_radius: r,
                border_width: euclid::Length::new(0.),
                border_color: Default::default(),
            },
        )),
        width: euclid::Length::new(width),
        height: euclid::Length::new(height),
        color: Color::from_rgb_u8(0, 0, 0),
        blur: euclid::Length::new(20.),
        radius: r,
        ..Default::default()
    }
}

#[test]
fn a_growing_box_keeps_its_shadow() {
    let a = shadow(500.25, 90., 22.).compact();
    assert_eq!(a, shadow(731.8, 90., 22.).compact());
    // 50 of the blur, the corner and one more on each side, two in the middle.
    assert_eq!(a.drop_texture_size().width, 148.);
    assert_eq!(a.drop_texture_size().height, 130.);
    // Nothing to win.
    assert_eq!(shadow(100., 90., 22.).compact(), shadow(100., 90., 22.));
    let mut sharp = shadow(500., 90., 22.);
    sharp.blur = euclid::Length::new(0.);
    assert_eq!(sharp.clone().compact(), sharp);
}

#[test]
fn slices_cover_the_whole_side() {
    let (s, n) = drop_slices(148., 540.25);
    assert_eq!(n, 3);
    assert_eq!(s[0], [0., 73., 0., 73.]);
    assert_eq!(s[1], [73.5, 1., 73., 394.25]);
    assert_eq!(s[2], [75., 73., 467.25, 73.]);
    assert_eq!(drop_slices(148., 147.6).1, 1);
}
