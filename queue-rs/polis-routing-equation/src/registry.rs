//! The rules by name and version, their documentation, and the canonical plain
//! form of a parameter set.
//!
//! A published rule's numbers never change: a new formula or a new default is
//! a new version. Running another allowed parameter set is not a new rule; it
//! is the rule plus its complete canonical parameter form.
//!
//! The registry is plain data and lives in the draw crate; it is re-exported
//! here unchanged.

pub use polis_routing_draw::registry::*;
