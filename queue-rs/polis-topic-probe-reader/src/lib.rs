//! The reader of the topic comparison probe.
//!
//! Given a Postgres that holds finished Python topic runs (in the design it
//! runs against, a detached restore of a backup, inside the network that
//! holds the data), it selects the completed full pipeline runs of the
//! listed conversations and rebuilds, for each, the request directory the
//! comparison program `polis-topic-compare` reads, every input held to a
//! digest the job system recorded; or it says, for that run, the one fixed
//! reason it is not compared. It writes nothing to the database, keeps no
//! record between runs and starts no other program; its scratch directory
//! is owner-only and cleared on every exit that hands no request over to
//! the runner (`shared::scratch`). See README.md.

pub mod access;
pub mod run;
pub mod shared;
pub mod steps;
pub mod strict;
