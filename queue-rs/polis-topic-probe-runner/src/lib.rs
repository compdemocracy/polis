//! The runner of the topic comparison probe: one request directory in, one
//! line out. It starts the comparison program (`polis-topic-compare`) in a
//! container of its own through the container runtime's command line, with
//! no network, a read-only root, the request directory as its only mount
//! (read-only), a user that is not root, no capability, no privilege gain,
//! no environment, and limits on CPU, memory, processes, scratch, output and
//! time; it checks the one line the program prints and writes that line, or
//! a fixed `not_compared` reason, to its own standard output.
//!
//! It has no database client and reads no connection string, keeps no
//! checkpoint and writes no file; it takes a request directory only inside
//! the reader's scratch, and removes it after its run whatever happened
//! (`scratch`). See the README.

pub mod interrupt;
pub mod isolation;
pub mod line;
pub mod output;
pub mod request;
pub mod run;
pub mod scratch;
pub mod strict;
