//! Comment factors learned from votes in a separate, opt-in math worker.
//! No HTTP routes, stored participant vectors or writes to routing weights.
#![forbid(unsafe_code)]
pub mod calibration;
pub mod fit;
mod snapshot;
pub use snapshot::{encode, encode_calibrated};

mod job;
pub use job::{KIND, admit, expected, steps};
pub mod importance;
pub mod marks;
pub mod measurement;
