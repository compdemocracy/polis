//! The votes up to T: every `votes` row of one conversation whose `created`
//! is not NULL and is at or before T, read in pages of `PAGE_ROWS` from one
//! portal on a read-only transaction (one snapshot for every page) with a
//! statement timeout, and decoded through the one storage convention into the
//! fold's `Vote`. This file holds no vote sign: every stored value is decoded
//! by `StorageConvention::CURRENT` (polis-contracts' vote module), and the
//! matrix's number comes from `VoteChoice::semantic_value` in the same module.
//!
//! The rows are read in the order `(zid, tid, pid, created, vote)`: the order
//! the Python poller reads them (`ORDER BY zid, tid, pid, created`), which
//! fixes the fold's row and column order, with the stored value last so two
//! votes of one participant on one comment at the same millisecond always
//! come in the same order. The read's identity is T, the storage convention
//! the rows were decoded under, the row count, the count of exact duplicates,
//! and a SHA-256 over the convention and every row in that order (each
//! duplicate hashed again), so two reads of the same stored rows under
//! different conventions never share an identity.
//!
//! A NULL or out-of-range stored value refuses the whole read, with the
//! count of each: NULL as the Python poller refuses it (its `int(None)`
//! fails the poll), out-of-range as the fold requires (`polis_pca_kmeans::Vote`:
//! skipping one could drop a participant's only vote and move every row).
use std::fmt;
use std::time::{Duration, Instant};

use polis_pca_kmeans::votes::StorageConvention;
use polis_pca_kmeans::{Pid, Tid, Vote};
use postgres::{Client, GenericClient, IsolationLevel};
use sha2::{Digest, Sha256};

/// Rows fetched from the portal at a time.
pub const PAGE_ROWS: i32 = 5_000;

/// The version of the read's identity (the hash's row form).
pub const VOTES_SCHEMA: &str = "polis-math-votes/1";

/// The one statement, read through a portal. `$1` the conversation, `$2` T.
/// `votes_zid_created_idx` serves the range.
pub const VOTES_SQL: &str = "\
SELECT zid, tid, pid, created, vote FROM public.votes \
WHERE zid = $1::integer AND created IS NOT NULL AND created <= $2::bigint \
ORDER BY zid, tid, pid, created, vote";

/// The limits of one votes read.
#[derive(Clone, Copy, Debug)]
pub struct ReadLimits {
    /// The statement timeout, which bounds each page's fetch (the first
    /// includes the sort).
    pub statement_timeout: Duration,
    /// The whole read, checked after each page; past it the read is refused
    /// and its transaction ended.
    pub deadline: Duration,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            statement_timeout: Duration::from_secs(2),
            // The sort runs in the first fetch; later pages take milliseconds,
            // so a real read is seconds long. This bounds how long the read's
            // snapshot holds ACCESS SHARE on `votes`.
            deadline: Duration::from_secs(30),
        }
    }
}

/// What was read, by identity: never the rows themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VotesIdentity {
    /// T: the latest `created` included.
    pub t: i64,
    /// The value agree takes in storage under the convention the rows were
    /// decoded with (`StorageConvention::agree`). It is also in the hash.
    pub storage_agree: i32,
    /// Rows read, every exact duplicate counted.
    pub rows: u64,
    /// Rows equal in every column read to the row before them.
    pub exact_duplicates: u64,
    /// SHA-256 (lowercase hex) of `VOTES_SCHEMA`, a newline,
    /// `storage-agree=<storage_agree>` (decimal), a newline, then each row as
    /// zid, tid, pid (4 bytes each), created (8 bytes), the stored value
    /// (2 bytes), all big-endian, in the read's order.
    pub sha256: String,
}

/// The votes up to T, in the read's order, and the read's identity.
#[derive(Clone, Debug, PartialEq)]
pub struct VotesRead {
    pub identity: VotesIdentity,
    pub votes: Vec<Vote>,
}

/// Why a votes read is refused.
#[derive(Debug)]
pub enum VotesError {
    /// Stored values the convention cannot decode: NULL, and anything else
    /// that is not agree, disagree or pass.
    Undecodable {
        null: u64,
        invalid: u64,
    },
    /// The number of source rows exceeded the caller's limit.
    TooManyRows,
    /// The whole read took longer than its deadline.
    Deadline {
        rows: u64,
    },
    Database(postgres::Error),
}

impl fmt::Display for VotesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undecodable { null, invalid } => {
                write!(
                    f,
                    "math_votes_undecodable: {null} null, {invalid} out of range"
                )
            }
            Self::TooManyRows => write!(f, "math_votes_limit"),
            Self::Deadline { rows } => write!(f, "math_votes_deadline: after {rows} rows"),
            Self::Database(e) => write!(f, "math_votes_database: {e}"),
        }
    }
}

impl std::error::Error for VotesError {}

impl From<postgres::Error> for VotesError {
    fn from(e: postgres::Error) -> Self {
        Self::Database(e)
    }
}

/// One stored row, as read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stored {
    zid: i32,
    tid: i32,
    pid: i32,
    created: i64,
    raw: Option<i16>,
}

/// The identity and decoding of a sequence of stored rows.
struct Reader {
    convention: StorageConvention,
    hash: Sha256,
    rows: u64,
    exact_duplicates: u64,
    null: u64,
    invalid: u64,
    last: Option<Stored>,
    votes: Vec<Vote>,
}

impl Reader {
    fn new(convention: StorageConvention) -> Self {
        let mut hash = Sha256::new();
        hash.update(VOTES_SCHEMA.as_bytes());
        hash.update(b"\n");
        hash.update(format!("storage-agree={}\n", convention.agree).as_bytes());
        Self {
            convention,
            hash,
            rows: 0,
            exact_duplicates: 0,
            null: 0,
            invalid: 0,
            last: None,
            votes: Vec::new(),
        }
    }

    fn push(&mut self, row: Stored) {
        self.rows += 1;
        if self.last == Some(row) {
            self.exact_duplicates += 1;
        }
        self.last = Some(row);
        let Some(raw) = row.raw else {
            self.null += 1;
            return;
        };
        self.hash.update(row.zid.to_be_bytes());
        self.hash.update(row.tid.to_be_bytes());
        self.hash.update(row.pid.to_be_bytes());
        self.hash.update(row.created.to_be_bytes());
        self.hash.update(raw.to_be_bytes());
        match self.convention.decode(Some(i32::from(raw))) {
            Some(choice) => self.votes.push(Vote {
                pid: Pid(row.pid),
                tid: Tid(row.tid),
                choice,
                created: row.created,
            }),
            None => self.invalid += 1,
        }
    }

    fn finish(self, t: i64) -> Result<VotesRead, VotesError> {
        if self.null > 0 || self.invalid > 0 {
            return Err(VotesError::Undecodable {
                null: self.null,
                invalid: self.invalid,
            });
        }
        Ok(VotesRead {
            identity: VotesIdentity {
                t,
                storage_agree: self.convention.agree,
                rows: self.rows,
                exact_duplicates: self.exact_duplicates,
                sha256: self
                    .hash
                    .finalize()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
            },
            votes: self.votes,
        })
    }
}

/// The participants with a vote counted in the read up to T, in the order
/// they first appear in the read's order `(tid, pid, created, vote)`: by
/// their smallest comment id, then by id. `$1` the conversation, `$2` T.
/// No vote value is read, so no sign.
pub const FIRST_APPEARANCE_SQL: &str = "\
SELECT pid FROM public.votes \
WHERE zid = $1::integer AND created IS NOT NULL AND created <= $2::bigint \
GROUP BY pid ORDER BY min(tid), pid";

/// The read's participants in the order they first appear in it (see
/// [`FIRST_APPEARANCE_SQL`]): the Python engine's row order after it
/// rebuilds its matrix from the whole history, as it does when it restarts.
/// The math worker's PCA admission reads it, on its own transaction, only
/// when it is to seed a chain again, to tell a rebuild from a parting. One
/// plain `SELECT` (`ACCESS SHARE` on `votes`, as the read itself takes),
/// under the caller's statement timeout.
pub fn first_appearance_order(
    c: &mut impl GenericClient,
    zid: i32,
    t: i64,
) -> Result<Vec<Pid>, postgres::Error> {
    c.query(FIRST_APPEARANCE_SQL, &[&zid, &t])?
        .iter()
        .map(|r| r.try_get(0).map(Pid))
        .collect()
}

/// Reads every vote of `zid` created at or before `t`, on a read-only
/// transaction of its own on `client`, in pages of `PAGE_ROWS`.
pub fn read_votes_up_to(
    client: &mut Client,
    zid: i32,
    t: i64,
    limits: &ReadLimits,
) -> Result<VotesRead, VotesError> {
    read_votes_bounded(client, zid, t, limits, usize::MAX)
}

/// The same decode and identity, with a hard limit before accumulating a page.
/// A refused read never supplies a truncated matrix.
pub fn read_votes_bounded(
    client: &mut Client,
    zid: i32,
    t: i64,
    limits: &ReadLimits,
    max: usize,
) -> Result<VotesRead, VotesError> {
    let started = Instant::now();
    let mut tx = super::read_only(
        client,
        IsolationLevel::RepeatableRead,
        limits.statement_timeout,
    )?;
    let statement = tx.prepare(VOTES_SQL)?;
    let portal = tx.bind(&statement, &[&zid, &t])?;
    let mut reader = Reader::new(StorageConvention::CURRENT);
    loop {
        let page = tx.query_portal(&portal, PAGE_ROWS)?;
        let n = page.len();
        if n > max.saturating_sub(reader.rows as usize) {
            return Err(VotesError::TooManyRows);
        }
        for row in page {
            reader.push(Stored {
                zid: row.try_get(0)?,
                tid: row.try_get(1)?,
                pid: row.try_get(2)?,
                created: row.try_get(3)?,
                raw: row.try_get(4)?,
            });
        }
        if n < PAGE_ROWS as usize {
            break;
        }
        if started.elapsed() > limits.deadline {
            return Err(VotesError::Deadline { rows: reader.rows });
        }
    }
    tx.commit()?;
    reader.finish(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::VoteChoice;

    fn stored(tid: i32, pid: i32, created: i64, choice: Option<VoteChoice>) -> Stored {
        let raw = choice.map(|c| StorageConvention::CURRENT.encode(c) as i16);
        Stored {
            zid: 3,
            tid,
            pid,
            created,
            raw,
        }
    }

    fn read(rows: &[Stored]) -> Result<VotesRead, VotesError> {
        read_under(StorageConvention::CURRENT, rows)
    }

    fn read_under(convention: StorageConvention, rows: &[Stored]) -> Result<VotesRead, VotesError> {
        let mut reader = Reader::new(convention);
        for row in rows {
            reader.push(*row);
        }
        reader.finish(100)
    }

    #[test]
    fn identity_records_the_storage_convention_it_decoded_under() {
        // The opposite convention, named through the module: its agree is
        // the value the current convention stores for disagree.
        let opposite = StorageConvention {
            agree: StorageConvention::CURRENT.encode(VoteChoice::Disagree),
        };
        let rows = [
            stored(1, 1, 10, Some(VoteChoice::Agree)),
            stored(1, 2, 10, Some(VoteChoice::Disagree)),
            stored(1, 3, 10, Some(VoteChoice::Pass)),
        ];
        let (Ok(current), Ok(flipped)) = (read(&rows), read_under(opposite, &rows)) else {
            panic!("decodable rows refused");
        };
        assert_eq!(
            current.identity.storage_agree,
            StorageConvention::CURRENT.agree
        );
        assert_eq!(flipped.identity.storage_agree, opposite.agree);
        assert_ne!(current.identity.sha256, flipped.identity.sha256);
        assert_eq!((current.identity.rows, flipped.identity.rows), (3, 3));
        let choices = |read: &VotesRead| read.votes.iter().map(|v| v.choice).collect::<Vec<_>>();
        assert_eq!(
            choices(&current),
            [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass]
        );
        assert_eq!(
            choices(&flipped),
            [VoteChoice::Disagree, VoteChoice::Agree, VoteChoice::Pass]
        );
    }

    #[test]
    fn identity_counts_exact_duplicates_and_hashes_each() {
        let a = stored(1, 1, 10, Some(VoteChoice::Agree));
        let b = stored(1, 2, 10, Some(VoteChoice::Pass));
        let once = read(&[a, b]);
        let twice = read(&[a, a, b]);
        let (Ok(once), Ok(twice)) = (once, twice) else {
            panic!("decodable rows refused");
        };
        assert_eq!((once.identity.rows, once.identity.exact_duplicates), (2, 0));
        assert_eq!(
            (twice.identity.rows, twice.identity.exact_duplicates),
            (3, 1)
        );
        assert_ne!(once.identity.sha256, twice.identity.sha256);
        assert_eq!(twice.votes.len(), 3);
        assert_eq!(twice.votes[0].choice, VoteChoice::Agree);
    }

    #[test]
    fn null_and_out_of_range_refuse_the_read_with_counts() {
        let mut bad = stored(1, 3, 10, None);
        let rows = [stored(1, 1, 10, Some(VoteChoice::Disagree)), bad];
        assert!(matches!(
            read(&rows),
            Err(VotesError::Undecodable {
                null: 1,
                invalid: 0
            })
        ));
        // A stored value no convention gives (corrupt data; never written by a test here).
        bad.raw = Some(i16::MAX);
        assert!(matches!(
            read(&[bad]),
            Err(VotesError::Undecodable {
                null: 0,
                invalid: 1
            })
        ));
    }
}
