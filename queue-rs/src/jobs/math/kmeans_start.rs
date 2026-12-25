//! How a k-means chain begins, and the one rule that says whether its first
//! job computes Python's update from empty state (cold) or starts from
//! Python's document of a running state (warm). The k-means step decides from
//! it what it computes (`steps`: a cold first job computes from
//! `polis_pca_kmeans::state::cold_kmeans`, never from the seed), and the
//! finish decides from it the stored fact `observe::RESEEDED_WARM`
//! (`observe::carried::reseeded_warm`): the same function, [`begins_cold`],
//! for both. This file is in the steps' code identity (`steps::code_digest`),
//! so a build that decides otherwise stores another code digest, and reads
//! the results of a build before it as other code.
//!
//! **Cold only where it is declared.** Python's update 0 under a label is not
//! proof that Python computed it from empty state. Python can publish twice
//! under a staged label, restore the first publication's base clusters for
//! the second computation, and promote that one to an empty target label,
//! where the target's own counter numbers it 0; the capture cannot tell that
//! row from a first computation. So a chain is cold only when the math job
//! daemon was told that the source of Python's updates it follows computes
//! each conversation's first update directly from empty state, and how that
//! source numbers it ([`FirstUpdate::FromEmptyAt`]). Only the controlled
//! replays declare it. With nothing declared ([`FirstUpdate::Undeclared`],
//! the default, and production) every chain is warm: its first job copies
//! Python's state, and its k, groups and group centres are never judged.
//! The declaration is not stored and is read from no table: the decision
//! needs no read at admission and none by the step.
use super::admission::{Manifest, Reseed};

/// The `math_tick` Python's own counter gives a conversation's first update
/// (`math_ticks.math_tick` defaults to 0, and a conversation's first
/// `increment_math_tick` inserts the row with it; a restart of Python does not
/// reset it). A replay that numbers its updates as Python's counter does
/// declares its first update with it ([`FirstUpdate::FromEmptyAt`]); it
/// proves nothing by itself.
pub const PYTHON_FIRST_TICK: i64 = 0;

/// What the math job daemon was told of the source of Python's updates it
/// follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FirstUpdate {
    /// Nothing is declared: the default, and production. An update numbered
    /// 0 may have been computed from restored state, so no chain is cold.
    #[default]
    Undeclared,
    /// The source computes each conversation's first update directly from
    /// empty state, and numbers that update with this `math_tick`. Declared
    /// only by the controlled replays.
    FromEmptyAt(i64),
}

/// How a k-means chain began, read from its first job's manifest and what
/// the daemon was told ([`FirstUpdate`]). Every way a chain can start lands
/// in exactly one of these, and only [`KmeansStart::Cold`] began with
/// Python, from nothing, at the conversation's first update: every other
/// chain's first job starts from Python's document of a state that was (or
/// may have been) already running, which holds neither the groupings of the
/// k not chosen nor the smoother's count, so its k, groups and group centres
/// are never judged (`observe::RESEEDED_WARM`).
///
/// The starts, by where they are decided: the due rule's new roots
/// (`due::decide`: no chain for the key, a chain that ended, a newest job
/// that died or is gone, a tick that went down, a newest result without a
/// whole history) bind no class, so they are `Cold`, `Undeclared`,
/// `AfterPythonsFirstUpdate` or `AfterItsPcaChain` by what was declared,
/// the update and the PCA job they are bound to; the admission's new seeds
/// bind a class (`Parted`, `Rebuilt`) or complete a seed after a gap
/// (`AfterAGap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KmeansStart {
    /// From a source declared to compute its first update from empty state
    /// ([`FirstUpdate::FromEmptyAt`]), at that update, bound to its PCA
    /// chain's first job, with no class and nothing passed over. Its first
    /// job's k-means computes that update from nothing, as the library's
    /// first update of a conversation does, never from the seed (`steps`).
    Cold,
    /// No class, bound to its PCA chain's first job, nothing passed over,
    /// and nothing declared of the source ([`FirstUpdate::Undeclared`]):
    /// whatever the update's number, Python may have computed it from
    /// restored state (a promotion to an empty label numbers a staged
    /// label's later computation 0).
    Undeclared,
    /// No class, bound to its PCA chain's first job, from a declared source,
    /// at an update after its first: a first chain begun after Python's
    /// first update, or one seeded again because a history was not whole, a
    /// job died, the tick went down or the chain ended.
    AfterPythonsFirstUpdate,
    /// No class, bound to a PCA job that is not its PCA chain's first: the
    /// k-means chain began after its PCA chain's first update.
    AfterItsPcaChain,
    /// Seeded again as parted with no update passed over.
    Parted,
    /// Seeded again as rebuilt.
    Rebuilt,
    /// Seeded again after updates passed over: it completes Python's
    /// document of its update (`Manifest::completes_a_seed`). A first job
    /// that counts updates passed over with no class, which no admission
    /// writes, is read so too.
    AfterAGap,
}

impl KmeansStart {
    /// Of a chain's first k-means job's manifest, with `first` what the
    /// daemon was told of the source. Every field of the manifest is named
    /// and the class and the declaration are matched with no wildcard, so a
    /// field, a class or a declaration added does not compile until it is
    /// classified here.
    pub fn of(m: &Manifest, first: FirstUpdate) -> Self {
        let Manifest {
            schema: _,
            kind: _,
            zid: _,
            math_env: _,
            chain_key: _,
            capture,
            upstream,
            previous: _,
            seed: _,
            skipped_updates,
            storage_agree: _,
            reseed,
            pca_start: _,
        } = m;
        if m.completes_a_seed() || *skipped_updates != 0 {
            return Self::AfterAGap;
        }
        match reseed {
            Some(Reseed::Parted) => return Self::Parted,
            Some(Reseed::Rebuilt) => return Self::Rebuilt,
            None => {}
        }
        if !upstream.as_ref().is_some_and(|u| u.job_id == u.root_job_id) {
            return Self::AfterItsPcaChain;
        }
        match first {
            FirstUpdate::Undeclared => Self::Undeclared,
            FirstUpdate::FromEmptyAt(tick) if capture.math_tick != tick => {
                Self::AfterPythonsFirstUpdate
            }
            FirstUpdate::FromEmptyAt(_) => Self::Cold,
        }
    }

    /// Whether the chain started from Python's document of a running state:
    /// every start but [`Self::Cold`].
    pub fn is_warm(self) -> bool {
        match self {
            Self::Cold => false,
            Self::Undeclared
            | Self::AfterPythonsFirstUpdate
            | Self::AfterItsPcaChain
            | Self::Parted
            | Self::Rebuilt
            | Self::AfterAGap => true,
        }
    }
}

/// Whether the k-means chain whose first job's manifest is `m` begins cold
/// ([`KmeansStart::Cold`]), with `first` what the daemon was told: its first
/// job computes from nothing, and no result of the chain carries
/// `observe::RESEEDED_WARM`. The one decision the step and the stored fact
/// both take.
pub fn begins_cold(m: &Manifest, first: FirstUpdate) -> bool {
    !KmeansStart::of(m, first).is_warm()
}
