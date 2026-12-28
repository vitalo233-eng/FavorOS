//! Switches from before `favor-sync` and `favor-timecapsule` were separate programs. Neither reads
//! them: what is carried to another device is chosen each time, and the copies over time have
//! settings of their own in the person's home. They stay while Settings shows them.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub enabled: bool,
    pub sync_vault: bool,
}
