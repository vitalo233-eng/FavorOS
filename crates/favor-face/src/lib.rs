//! Unlocking the screen by a face: finds the face before the camera, tells whether it is a live
//! one with open eyes, and whose it is. No picture leaves the memory of this process; what is
//! kept of a face is a few rows of numbers.

pub mod camera;
pub mod detect;
pub mod engine;
pub mod fast;
pub mod haste;
pub mod learn;
pub mod live;
pub mod look;
pub mod pic;
pub mod who;
