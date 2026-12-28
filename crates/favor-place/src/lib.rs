//! Where programs, games and the person's folders live.
//!
//! - [`disk`]: the disks, and what each can take
//! - [`moving`], [`copy`]: a folder moves to another disk and leaves a link; nothing is lost
//! - [`steam`]: games go from one Steam library to another
//! - [`things`]: what moves as a whole, and why something does not
//! - [`act`]: a move as the person orders it, with its status; disks for new things
//! - [`reconcile`]: disks that went and came back
//! - [`usage`], [`tips`]: what takes the space, and what can go
//! - [`busy`]: programs that use a folder now
pub mod act;
pub mod busy;
pub mod copy;
#[cfg(test)]
mod cuts;
pub mod disk;
pub mod moving;
pub mod person;
pub mod reconcile;
pub mod steam;
pub mod things;
pub mod tips;
pub mod usage;
