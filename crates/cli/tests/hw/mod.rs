//! Helpers for the hardware suite (`tests/hardware.rs`). Everything but
//! [`rig`], which runs camctl against the camera, works without one and
//! is tested by ordinary tests.

pub mod json;
pub mod pick;
pub mod restore;
pub mod rig;
pub mod settle;
pub mod snapshot;

/// camctl's own reading of the poses camctl.app saves, so the suite reads
/// them exactly as `camctl wake` does.
#[path = "../../src/saved.rs"]
pub mod saved;

/// camctl's own explanations of a refused write, so the suite knows each
/// form the stall hint may take.
#[path = "../../src/explain.rs"]
pub mod explain;
