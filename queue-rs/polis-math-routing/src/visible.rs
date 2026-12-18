//! Current visibility for the scores job. The live draw still applies its own
//! eligibility checks, including prior votes and request exclusions.
use anyhow::{Result, ensure};
use postgres::Transaction;
use std::time::Instant;

pub const MODERATION_SQL: &str =
    "SELECT strict_moderation FROM public.conversations WHERE zid = $1";
pub const COMMENTS_SQL: &str = "SELECT tid, active, mod, velocity, is_meta
    FROM public.comments WHERE zid = $1 LIMIT $2";

const APPROVED: i32 = 1;
const REJECTED: i32 = -1;

struct Comment {
    tid: i32,
    active: bool,
    moderation: i32,
    velocity: f32,
    metadata: bool,
}

impl Comment {
    fn visible(&self, strict: bool) -> bool {
        // PostgreSQL real sorts NaN above every ordinary number.
        self.active
            && (self.velocity > 0.0 || self.velocity.is_nan())
            && if strict {
                self.moderation == APPROVED
            } else {
                self.moderation != REJECTED
            }
    }
}

/// Both lists are in ascending comment order, including comments with no votes.
#[derive(Default)]
pub struct Visible {
    pub tids: Vec<u32>,
    pub metadata: Vec<u32>,
}

impl Visible {
    fn add(&mut self, strict: bool, comment: Comment) -> Result<()> {
        if comment.visible(strict) {
            let tid = u32::try_from(comment.tid)?;
            self.tids.push(tid);
            if comment.metadata {
                self.metadata.push(tid);
            }
        }
        Ok(())
    }

    pub fn ordered(mut self) -> Result<Self> {
        self.tids.sort_unstable();
        self.metadata.sort_unstable();
        ensure!(
            self.tids.windows(2).all(|pair| pair[0] != pair[1]),
            "duplicate visible comment"
        );
        Ok(self)
    }
}

/// Read on the caller's bounded, repeatable-read capture session. Cap the
/// entire conversation, including hidden rows, before filtering in Rust.
pub fn read(
    tx: &mut Transaction<'_>,
    zid: i32,
    max_comments: u32,
    deadline: Instant,
) -> Result<Visible> {
    ensure!(Instant::now() < deadline, "moderation read deadline");
    let strict = tx
        .query_one(MODERATION_SQL, &[&zid])?
        .try_get::<_, Option<bool>>(0)?
        .unwrap_or(false);
    ensure!(Instant::now() < deadline, "comment read deadline");
    let limit = i64::from(max_comments) + 1;
    let rows = tx.query(COMMENTS_SQL, &[&zid, &limit])?;
    ensure!(rows.len() <= max_comments as usize, "comment limit");
    let mut visible = Visible::default();
    for row in rows {
        visible.add(
            strict,
            Comment {
                tid: row.try_get(0)?,
                active: row.try_get(1)?,
                moderation: row.try_get(2)?,
                velocity: row.try_get(3)?,
                metadata: row.try_get(4)?,
            },
        )?;
    }
    ensure!(Instant::now() < deadline, "comment read deadline");
    Ok(visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_matches_live_moderation_and_includes_new_metadata() -> Result<()> {
        for strict in [false, true] {
            let mut out = Visible::default();
            for (tid, active, moderation, velocity, metadata) in [
                (9, true, APPROVED, 0.1, true),
                (8, false, APPROVED, 1.0, true),
                (7, true, APPROVED, 0.0, true),
                (6, true, REJECTED, 1.0, true),
                (5, true, 0, 1.0, true),
                (4, true, 2, 1.0, false),
                (3, true, APPROVED, -0.1, false),
                (2, true, APPROVED, 1.0, false),
            ] {
                out.add(
                    strict,
                    Comment {
                        tid,
                        active,
                        moderation,
                        velocity,
                        metadata,
                    },
                )?;
            }
            let out = out.ordered()?;
            if strict {
                assert_eq!(out.tids, [2, 9]);
                assert_eq!(out.metadata, [9]);
            } else {
                assert_eq!(out.tids, [2, 4, 5, 9]);
                assert_eq!(out.metadata, [5, 9]);
            }
        }
        Ok(())
    }
}
