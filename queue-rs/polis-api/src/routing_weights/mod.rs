//! Stored routing weights, loaded and held in this process's memory only.
//!
//! Dormant: nothing in this crate calls anything here (no route, no
//! handler, no startup step). The first caller is the vote shadow's
//! comparison, which serves no one.
//!
//! The web side only loads weights a routing-weights job on the Delphi box
//! stored, and draws; it never works a weight out, and it has no dependency
//! that could (it depends on `polis-routing-draw` alone). Postgres is the
//! record; what is held here is a cache, and losing it makes no answer
//! incorrect.
//!
//! - `cache`: the held plans behind one lock; a request looks up with
//!   `try_lock` only, so contention is a miss and a miss is today's draw.
//! - `draw`: one draw over a held plan, for a conversation, a rule, the
//!   request's candidate comments and its unit: the comment, with the facts
//!   read with the plan, or a named miss.
//! - `load`: the loader, on its own OS thread and its own single
//!   connection (its own setting, `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`;
//!   absent, it does not start), which `LISTEN`s for new results and reads
//!   them through migration 000051's view.

pub(crate) mod cache;
pub(crate) mod draw;
pub(crate) mod load;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod draw_tests;
#[cfg(all(test, feature = "db-tests"))]
mod load_database_tests;
