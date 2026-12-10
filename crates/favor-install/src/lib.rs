//! FavorOS installer logic (UI-free): disk probing, RAID planning, manual partitioning,
//! passwords and the installation itself. Shared by the graphical installer and tests.

pub mod auth;
pub mod install;
pub mod manual;
pub mod raid;
pub mod storage;
pub mod update;
