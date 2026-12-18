//! camctl's app logic, independent of UI and I/O: coalesced control
//! writes and reads, control-link health, smooth motion, remembered poses,
//! camera identity and selection, probing a camera's controls, and
//! per-camera quirks.

pub mod health;
pub mod identity;
pub mod motion;
pub mod pose;
pub mod probe;
mod queue;
pub mod quirks;
pub mod selection;

pub use queue::{ControlQueue, Pending, QueueEvent, ReadOutcome, WriteOutcome};
