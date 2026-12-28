//! Fingerprint readers whose data goes through the Qualcomm secure world (QTEE): Linux switches
//! the supply and the reset and sees the interrupt, an application inside QTEE reads the sensor
//! and compares the fingers.
//!
//! [`tee`] talks to QTEE through the kernel (`/dev/tee*`, driver `qcomtee`), [`app`] starts an
//! application there, [`lines`] owns the supply and the GPIO lines, [`board`] knows the devices.
//! A [`sensor::Sensor`] is one kind of reader ([`side`]: Goodix in a power button,
//! [`screen`]: Goodix under the screen, whose light and touch are in [`panel`]), [`service`] offers
//! it as `net.reactivated.Fprint`, as `fprintd` does.
//!
//! What an application stores in files is kept in a folder of our own ([`files`]), with a copy of
//! the factory calibration where one is needed ([`calibration`]). The permission to add a finger
//! comes from the password check of the secure world ([`pass`], [`keymaster`]). Only that may
//! write to RPMB, only into its own table and only while it is asked ([`rpmb`]).

pub mod app;
pub mod board;
pub mod calibration;
pub mod files;
pub mod image;
pub mod keymaster;
pub mod listen;
pub mod lines;
pub mod models;
pub mod panel;
pub mod pass;
pub mod prints;
pub mod qsee;
pub mod rpmb;
pub mod screen;
pub mod sensor;
pub mod service;
pub mod side;
pub mod tee;
