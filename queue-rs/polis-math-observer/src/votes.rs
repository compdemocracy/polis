//! The votes up to T inside the sample's own transaction: the daemon's
//! statement (`polis_queue_adapter::math::votes::VOTES_SQL`, read through a
//! portal in pages of `PAGE_ROWS`) and the daemon's identity of the read
//! (`VotesIdentity`), computed here byte for byte as the daemon's reader
//! computes it, because that reader opens a transaction of its own and the
//! sample is one transaction. A test holds the two identities equal on the
//! same rows (`tests/database.rs`), and every sample holds its identity to
//! the one the representativeness run recorded, so a reading that differed
//! from the daemon's would be refused (`votes_moved`), never judged.
//!
//! No vote sign is spelled here: each stored value is decoded by
//! `StorageConvention::CURRENT`, the convention module's own decoder, into the
//! fold's typed `Vote`. Nothing is converted, nothing is written.
use polis_pca_kmeans::votes::StorageConvention;
use polis_pca_kmeans::{Pid, Tid, Vote};
use polis_queue_adapter::math::votes::{
    PAGE_ROWS, VOTES_SCHEMA, VOTES_SQL, VotesIdentity, VotesRead,
};
use postgres::Transaction;
use sha2::{Digest, Sha256};
use std::time::Instant;

/// Why the votes were not read.
#[derive(Debug)]
pub enum VotesFailure {
    /// More rows than the bound.
    TooMany,
    /// A stored value the convention cannot decode (NULL, or out of range).
    Undecodable,
    /// The read's own deadline.
    Deadline,
    Database(postgres::Error),
}

impl From<postgres::Error> for VotesFailure {
    fn from(e: postgres::Error) -> Self {
        Self::Database(e)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stored {
    zid: i32,
    tid: i32,
    pid: i32,
    created: i64,
    raw: Option<i16>,
}

/// Every vote of `zid` created at or before `t`, on `tx`, refused past
/// `max` rows or once `deadline` has passed: the deadline is asked before
/// every fetch and when each operation ends (the prepare, the bind, each
/// page, the last one included), so no row is fetched once it has passed;
/// a fetch asks for at most one row past `max`.
pub fn read_in(
    tx: &mut Transaction<'_>,
    zid: i32,
    t: i64,
    max: usize,
    deadline: Instant,
) -> Result<VotesRead, VotesFailure> {
    read_in_until(tx, zid, t, max, |_| Instant::now() > deadline)
}

/// [`read_in`] with the read's limit given as `past`: asked, with the
/// number of rows fetched so far, whether the limit has passed.
pub fn read_in_until(
    tx: &mut Transaction<'_>,
    zid: i32,
    t: i64,
    max: usize,
    mut past: impl FnMut(u64) -> bool,
) -> Result<VotesRead, VotesFailure> {
    let convention = StorageConvention::CURRENT;
    let mut hash = Sha256::new();
    hash.update(VOTES_SCHEMA.as_bytes());
    hash.update(b"\n");
    hash.update(format!("storage-agree={}\n", convention.agree).as_bytes());
    // Every operation is held to the deadline when it ends: the prepare,
    // the bind and each page, the last short one among them.
    let statement = tx.prepare(VOTES_SQL)?;
    if past(0) {
        return Err(VotesFailure::Deadline);
    }
    let portal = tx.bind(&statement, &[&zid, &t])?;
    if past(0) {
        return Err(VotesFailure::Deadline);
    }
    let (mut rows, mut exact_duplicates, mut undecodable) = (0u64, 0u64, 0u64);
    let mut last: Option<Stored> = None;
    let mut votes = Vec::new();
    loop {
        // The limit is asked before each fetch, so nothing is fetched past
        // it; and a fetch asks for at most one row past the bound, the one
        // that shows the bound is passed.
        if past(rows) {
            return Err(VotesFailure::Deadline);
        }
        let room = max.saturating_sub(usize::try_from(rows).unwrap_or(usize::MAX));
        let ask = i32::try_from(room.saturating_add(1))
            .unwrap_or(PAGE_ROWS)
            .min(PAGE_ROWS);
        let page = tx.query_portal(&portal, ask)?;
        let n = page.len();
        if past(rows + n as u64) {
            return Err(VotesFailure::Deadline);
        }
        if n > room {
            return Err(VotesFailure::TooMany);
        }
        for row in page {
            let stored = Stored {
                zid: row.try_get(0)?,
                tid: row.try_get(1)?,
                pid: row.try_get(2)?,
                created: row.try_get(3)?,
                raw: row.try_get(4)?,
            };
            rows += 1;
            if last == Some(stored) {
                exact_duplicates += 1;
            }
            last = Some(stored);
            let Some(raw) = stored.raw else {
                undecodable += 1;
                continue;
            };
            hash.update(stored.zid.to_be_bytes());
            hash.update(stored.tid.to_be_bytes());
            hash.update(stored.pid.to_be_bytes());
            hash.update(stored.created.to_be_bytes());
            hash.update(raw.to_be_bytes());
            match convention.decode(Some(i32::from(raw))) {
                Some(choice) => votes.push(Vote {
                    pid: Pid(stored.pid),
                    tid: Tid(stored.tid),
                    choice,
                    created: stored.created,
                }),
                None => undecodable += 1,
            }
        }
        if n < usize::try_from(ask).unwrap_or(0) {
            break;
        }
    }
    if undecodable > 0 {
        return Err(VotesFailure::Undecodable);
    }
    Ok(VotesRead {
        identity: VotesIdentity {
            t,
            storage_agree: convention.agree,
            rows,
            exact_duplicates,
            sha256: hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
        },
        votes,
    })
}
