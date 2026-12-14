//! The byte-accounted cache of stored routing plans: the pure state machine.
//!
//! A cache, nothing more. Losing it, wholly or in part, never makes an
//! answer incorrect and never stops anything: a miss means the caller draws
//! today's way. It holds, for each configured chain (one conversation and one
//! rule, named by its `ChainKey`), the newest stored plan its loader has
//! read, with the facts read with it: the job and its chain's root, the order
//! key (the math update the weights were computed from), the output's digest
//! and the chain's state as of the read.
//!
//! Nothing here computes a weight, builds a plan or reads a math result; a
//! plan enters only as a `StoredPlan` read from stored bytes. Nothing here
//! keeps time: no plan is held back or dropped because time passed, and a
//! lookup misses only when no plan is held for its chain.
//!
//! This module is pure, like the rest of the crate. It has no lock, no thread
//! and no clock: every method takes `&mut self` or `&self`. The caller owns
//! the lock around it (a lookup takes it with `try_lock` only, and contention
//! is a miss), and the shared handle a plan lives in (an `Arc` in the
//! caller), through [`PlanHandle`].
//!
//! Every byte the cache holds is charged against one [`Budget`] while
//! anything holds it: held plans, retired plans, each configured chain's
//! slot, and the reservations a loader takes before it reads. A lookup frees
//! nothing: a replaced or evicted plan moves onto the retired list with its
//! charge, and only [`PlanCache::reclaim_one`], which the loader calls, hands
//! one back for destruction, and only once the cache's reference is the last.

use crate::chain::{ChainKey, ChainState};
use crate::stored::StoredPlan;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The cache's byte budget when its setting is absent: 256 MiB.
pub const DEFAULT_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// One chain's plan may take at most the budget over this.
pub const MAX_SHARE_DIVISOR: u64 = 4;
/// The most retired plans held at once, waiting to be reclaimed.
pub const RETIRED_ENTRIES: usize = 64;
/// The most chains one cache may hold configured at once.
pub const MAX_CONFIGURED_CHAINS: usize = 1000;
/// Charged with every held plan: its facts, its key and its bookkeeping.
pub const ENTRY_OVERHEAD: u64 = 1024;
/// Charged for each configured chain, held or not.
pub const SLOT_OVERHEAD: u64 = 512;
/// Charged once for the cache itself.
pub const CACHE_FIXED: u64 = 4096;
/// The backoff after a failed read: its first delay, 30 s.
pub const RETRY_BASE_NS: u64 = 30 * 1_000_000_000;
/// The backoff's longest delay, 30 minutes.
pub const RETRY_CAP_NS: u64 = 30 * 60 * 1_000_000_000;

/// The backoff after a failed read, in nanoseconds: `RETRY_BASE_NS` doubled
/// for each failure after the first, capped at `RETRY_CAP_NS`, less up to a
/// quarter by `jitter_permille` (0 to 1000, the caller's number). It decides
/// when a broken connection is tried again, never which weights serve.
pub fn retry_delay_ns(failures: u32, jitter_permille: u16) -> u64 {
    let shift = failures.saturating_sub(1).min(16);
    let delay = RETRY_BASE_NS
        .checked_shl(shift)
        .unwrap_or(RETRY_CAP_NS)
        .min(RETRY_CAP_NS);
    let jitter = u64::from(jitter_permille.min(1000));
    delay - delay / 4 * jitter / 1000
}

/// One configured chain: the conversation's internal id and the chain key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeightsKey {
    pub zid: i32,
    pub chain_key: ChainKey,
}

/// The facts read with a plan: which stored result it is and the update
/// its weights state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatedUpdate {
    /// The job whose result this is.
    pub job_id: [u8; 16],
    /// The root job of its chain.
    pub root_job_id: [u8; 16],
    /// The order key: the math update (Python's math tick) the weights were
    /// computed from.
    pub order_key: i64,
    /// The SHA-256 of the stored output.
    pub output_sha256: [u8; 32],
    /// How many math updates the job skipped: those between the chain's
    /// previous result and this one that no job was run for. `None` when the
    /// stored result does not state it; it decides nothing.
    pub skipped_updates: Option<i64>,
    /// The chain's state as of the read.
    pub chain_state: ChainState,
}

/// A plan as the cache holds it: its chain, its stated update and the plan.
#[derive(Debug, PartialEq)]
pub struct HeldPlan {
    key: WeightsKey,
    update: StatedUpdate,
    plan: StoredPlan,
}

impl HeldPlan {
    pub fn new(key: WeightsKey, update: StatedUpdate, plan: StoredPlan) -> Self {
        Self { key, update, plan }
    }
    pub fn key(&self) -> &WeightsKey {
        &self.key
    }
    pub fn update(&self) -> &StatedUpdate {
        &self.update
    }
    pub fn plan(&self) -> &StoredPlan {
        &self.plan
    }
    /// What holding it costs: the plan's own charge and `ENTRY_OVERHEAD`.
    pub fn charge(&self) -> u64 {
        self.plan.charged_bytes().saturating_add(ENTRY_OVERHEAD)
    }
}

/// The caller's shared handle around a held plan (an `Arc` in the caller).
pub trait PlanHandle: Clone {
    fn held(&self) -> &HeldPlan;
    /// Whether the cache's reference is the only one left.
    fn sole_owner(&self) -> bool;
}

/// Bytes taken from the budget before any work that allocates them. Never
/// dropped silently: it goes back through `release`, into `install`, or is
/// split. The caller wraps it in a value of its own that releases it when
/// dropped.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Reservation {
    bytes: u64,
}

impl Reservation {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// The byte budget: its limit and what is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    limit: u64,
    used: u64,
}

impl Budget {
    fn try_take(&mut self, n: u64) -> bool {
        match self.used.checked_add(n) {
            Some(u) if u <= self.limit => {
                self.used = u;
                true
            }
            _ => false,
        }
    }
    fn give_back(&mut self, n: u64) {
        self.used = self.used.saturating_sub(n);
    }
    pub fn limit(&self) -> u64 {
        self.limit
    }
    pub fn used(&self) -> u64 {
        self.used
    }
    pub fn available(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }
}

/// Why a lookup missed. Closed; the caller draws today's way on every one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissReason {
    /// The chain is not one this cache was configured with.
    NotConfigured,
    /// No plan is held for the chain (none loaded yet, or evicted).
    NoPlan,
    /// The caller's `try_lock` found the lock held.
    LockBusy,
    /// The caller's lock was poisoned.
    LockPoisoned,
}

impl MissReason {
    pub fn name(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::NoPlan => "no_plan",
            Self::LockBusy => "lock_busy",
            Self::LockPoisoned => "lock_poisoned",
        }
    }
}

/// A lookup's answer.
#[derive(Debug, PartialEq)]
pub enum Lookup<H> {
    Hit(H),
    Miss(MissReason),
}

/// Why an install was refused. Closed.
/// Why replacing the configured chain set was refused (leaving the cache untouched).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconfigureError {
    /// More than `MAX_CONFIGURED_CHAINS` chains were requested.
    TooManyChains,
    /// The budget cannot cover the additional `SLOT_OVERHEAD` bytes.
    OverBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The plan's chain is not configured.
    NotConfigured,
    /// The same result (the same job) is already held, with the same chain
    /// state.
    Unchanged,
    /// A result of the same chain root with an order key at least as new is
    /// held: an older update never replaces a newer one.
    Older,
    /// The plan costs more than one chain's share of the budget.
    OverShare,
    /// The reservation handed in is smaller than the plan's charge.
    ReservationShort,
    /// The retired list is full: reclaim, then install once more.
    RetiredFull,
}

impl Refused {
    pub fn name(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Unchanged => "unchanged",
            Self::Older => "older",
            Self::OverShare => "over_share",
            Self::ReservationShort => "reservation_short",
            Self::RetiredFull => "retired_full",
        }
    }
}

/// An install's answer.
#[derive(Debug)]
pub enum Installed<H> {
    /// Held now; `replaced` when it took another plan's place.
    Held { replaced: bool },
    /// Not held: the handle and the reservation come back to the caller.
    Refused {
        handle: H,
        reservation: Reservation,
        reason: Refused,
    },
}

/// A retired plan handed back for destruction, with its charge.
#[derive(Debug)]
pub struct Reclaim<H> {
    handle: H,
    bytes: u64,
}

impl<H> Reclaim<H> {
    /// Drops the handle (the last reference: the plan is freed here) and
    /// returns the charge to credit back.
    pub fn destroy(self) -> Freed {
        let bytes = self.bytes;
        drop(self.handle);
        Freed { bytes }
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Bytes freed by a destroyed plan, to credit back to the budget.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub struct Freed {
    bytes: u64,
}

struct Slot<H> {
    handle: H,
    charge: u64,
    installed: u64,
}

struct Retired<H> {
    handle: H,
    charge: u64,
}

/// The cache.
pub struct PlanCache<H> {
    budget: Budget,
    max_share: u64,
    configured: BTreeSet<WeightsKey>,
    config_digest: [u8; 32],
    held: BTreeMap<WeightsKey, Slot<H>>,
    retired: VecDeque<Retired<H>>,
    stamp: u64,
}

impl<H: PlanHandle> PlanCache<H> {
    /// A cache of `budget_bytes` for the configured chains. `None` when the
    /// budget cannot hold the cache's own fixed charge and every chain's
    /// slot.
    pub fn new(budget_bytes: u64, chains: impl IntoIterator<Item = WeightsKey>) -> Option<Self> {
        let configured: BTreeSet<WeightsKey> = chains.into_iter().collect();
        let slots = u64::try_from(configured.len())
            .ok()?
            .checked_mul(SLOT_OVERHEAD)?;
        let fixed = CACHE_FIXED.checked_add(slots)?;
        let mut budget = Budget {
            limit: budget_bytes,
            used: 0,
        };
        if !budget.try_take(fixed) {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"polis-routing-weights-cache/1");
        digest.update(budget_bytes.to_be_bytes());
        for key in &configured {
            digest.update(key.zid.to_be_bytes());
            digest.update(key.chain_key.as_bytes());
        }
        Some(Self {
            budget,
            max_share: budget_bytes / MAX_SHARE_DIVISOR,
            configured,
            config_digest: digest.finalize().into(),
            held: BTreeMap::new(),
            retired: VecDeque::new(),
            stamp: 0,
        })
    }

    /// The configuration's identity: the SHA-256 of the budget and every
    /// configured chain, in order.
    pub fn config_digest(&self) -> &[u8; 32] {
        &self.config_digest
    }
    pub fn configured(&self) -> impl Iterator<Item = &WeightsKey> {
        self.configured.iter()
    }
    pub fn is_configured(&self, key: &WeightsKey) -> bool {
        self.configured.contains(key)
    }
    pub fn budget(&self) -> &Budget {
        &self.budget
    }
    pub fn max_share(&self) -> u64 {
        self.max_share
    }
    pub fn resident_len(&self) -> usize {
        self.held.len()
    }
    pub fn retired_len(&self) -> usize {
        self.retired.len()
    }

    /// The plan held for `key`, if any. Reads only; changes nothing.
    pub fn lookup(&self, key: &WeightsKey) -> Lookup<H> {
        if !self.configured.contains(key) {
            return Lookup::Miss(MissReason::NotConfigured);
        }
        match self.held.get(key) {
            Some(slot) => Lookup::Hit(slot.handle.clone()),
            None => Lookup::Miss(MissReason::NoPlan),
        }
    }

    /// The stated update of the plan held for `key`, if any.
    pub fn held_update(&self, key: &WeightsKey) -> Option<&StatedUpdate> {
        self.held.get(key).map(|s| s.handle.held().update())
    }

    /// Takes `n` bytes from the budget, or nothing.
    pub fn try_reserve(&mut self, n: u64) -> Option<Reservation> {
        self.budget.try_take(n).then_some(Reservation { bytes: n })
    }

    /// Gives a reservation back.
    pub fn release(&mut self, reservation: Reservation) {
        self.budget.give_back(reservation.bytes);
    }

    /// Moves `n` bytes of `from` into a reservation of their own; `None`
    /// (and `from` unchanged) when it holds fewer.
    pub fn split(&mut self, from: &mut Reservation, n: u64) -> Option<Reservation> {
        from.bytes = from.bytes.checked_sub(n)?;
        Some(Reservation { bytes: n })
    }

    /// Holds `handle`'s plan for its chain, charged the plan's charge from
    /// `reservation` (the rest goes back to the budget). A held plan of the
    /// same chain is replaced unless it is the same result read with the
    /// same chain state, or the same chain root at an order key at least as
    /// new. The same result read with another chain state (its chain was
    /// stopped or superseded since the first read) replaces the held one, so
    /// the state held is always as of the newest read; a different root
    /// replaces it whatever its order key, because the read that found it
    /// chose it (the active chain first, so a chain that started again after
    /// its math update went backwards is served). The replaced plan is
    /// retired with its charge.
    pub fn install(&mut self, handle: H, reservation: Reservation) -> Installed<H> {
        let refuse = |handle, reservation, reason| Installed::Refused {
            handle,
            reservation,
            reason,
        };
        let held = handle.held();
        let key = *held.key();
        if !self.configured.contains(&key) {
            return refuse(handle, reservation, Refused::NotConfigured);
        }
        let charge = held.charge();
        if charge > self.max_share {
            return refuse(handle, reservation, Refused::OverShare);
        }
        if reservation.bytes < charge {
            return refuse(handle, reservation, Refused::ReservationShort);
        }
        let replaces = match self.held.get(&key) {
            None => false,
            Some(old) => {
                let old = old.handle.held().update();
                let new = held.update();
                if old.job_id == new.job_id {
                    if old.chain_state == new.chain_state {
                        return refuse(handle, reservation, Refused::Unchanged);
                    }
                } else if old.root_job_id == new.root_job_id && new.order_key <= old.order_key {
                    return refuse(handle, reservation, Refused::Older);
                }
                true
            }
        };
        if replaces && self.retired.len() >= RETIRED_ENTRIES {
            return refuse(handle, reservation, Refused::RetiredFull);
        }
        self.budget.give_back(reservation.bytes - charge);
        self.stamp = self.stamp.saturating_add(1);
        let slot = Slot {
            handle,
            charge,
            installed: self.stamp,
        };
        if let Some(old) = self.held.insert(key, slot) {
            self.retired.push_back(Retired {
                handle: old.handle,
                charge: old.charge,
            });
        }
        Installed::Held { replaced: replaces }
    }

    /// Retires the plan installed longest ago; `false` when none is held
    /// or the retired list is full.
    pub fn evict_oldest(&mut self) -> bool {
        if self.retired.len() >= RETIRED_ENTRIES {
            return false;
        }
        let Some(key) = self
            .held
            .iter()
            .min_by_key(|(_, s)| s.installed)
            .map(|(k, _)| *k)
        else {
            return false;
        };
        match self.held.remove(&key) {
            Some(old) => {
                self.retired.push_back(Retired {
                    handle: old.handle,
                    charge: old.charge,
                });
                true
            }
            None => false,
        }
    }

    /// Hands back the oldest retired plan whose only reference is the
    /// cache's, for the caller to destroy off any request; `None` when every
    /// retired plan is still in use (or none is retired).
    pub fn reclaim_one(&mut self) -> Option<Reclaim<H>> {
        let at = self.retired.iter().position(|r| r.handle.sole_owner())?;
        let r = self.retired.remove(at)?;
        Some(Reclaim {
            handle: r.handle,
            bytes: r.charge,
        })
    }

    /// Whether `bytes` fits inside the cache's total budget after subtracting
    /// fixed overhead and configured chain slots (ignoring transient held plans).
    pub fn can_fit_with_fixed(&self, bytes: u64) -> bool {
        let slots = u64::try_from(self.configured.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(SLOT_OVERHEAD);
        let standing = CACHE_FIXED.saturating_add(slots);
        bytes <= self.budget.limit.saturating_sub(standing)
    }

    /// Replaces the configured chain set atomically: reserves any extra
    /// `SLOT_OVERHEAD` bytes BEFORE swapping so a failed reservation leaves the
    /// cache and budget untouched. Enforces `MAX_CONFIGURED_CHAINS` and
    /// `RETIRED_ENTRIES`; any unconfigured held plans that do not fit in
    /// `retired` immediately stay invisible to `lookup` and are moved into
    /// `retired` by `sweep_unconfigured` as retired slots free up.
    pub fn set_configured(
        &mut self,
        chains: impl IntoIterator<Item = WeightsKey>,
    ) -> Result<usize, ReconfigureError> {
        let next: BTreeSet<WeightsKey> = chains.into_iter().collect();
        if next.len() > MAX_CONFIGURED_CHAINS {
            return Err(ReconfigureError::TooManyChains);
        }
        let old_slots = u64::try_from(self.configured.len())
            .unwrap_or(0)
            .saturating_mul(SLOT_OVERHEAD);
        let new_slots = u64::try_from(next.len())
            .ok()
            .and_then(|n| n.checked_mul(SLOT_OVERHEAD))
            .ok_or(ReconfigureError::OverBudget)?;
        if new_slots > old_slots {
            let extra = new_slots - old_slots;
            if !self.budget.try_take(extra) {
                return Err(ReconfigureError::OverBudget);
            }
        } else if old_slots > new_slots {
            self.budget.give_back(old_slots - new_slots);
        }
        let mut digest = Sha256::new();
        digest.update(b"polis-routing-weights-cache/1");
        digest.update(self.budget.limit.to_be_bytes());
        for key in &next {
            digest.update(key.zid.to_be_bytes());
            digest.update(key.chain_key.as_bytes());
        }
        self.config_digest = digest.finalize().into();
        self.configured = next;
        Ok(self.sweep_unconfigured())
    }

    /// Moves unconfigured entries from `held` into `retired` without exceeding
    /// `RETIRED_ENTRIES`. Returns how many were retired.
    pub fn sweep_unconfigured(&mut self) -> usize {
        if self.retired.len() >= RETIRED_ENTRIES {
            return 0;
        }
        let room = RETIRED_ENTRIES - self.retired.len();
        let dropped: Vec<WeightsKey> = self
            .held
            .keys()
            .filter(|k| !self.configured.contains(k))
            .take(room)
            .copied()
            .collect();
        let mut evicted = 0usize;
        for key in dropped {
            if let Some(old) = self.held.remove(&key) {
                self.retired.push_back(Retired {
                    handle: old.handle,
                    charge: old.charge,
                });
                evicted += 1;
            }
        }
        evicted
    }

    /// Retires the oldest held plan whose key is not `exclude`, respecting
    /// `RETIRED_ENTRIES`. Returns the evicted key so callers can schedule reload.
    pub fn evict_oldest_except(&mut self, exclude: &WeightsKey) -> Option<WeightsKey> {
        if self.retired.len() >= RETIRED_ENTRIES {
            return None;
        }
        let key = self
            .held
            .iter()
            .filter(|(k, _)| *k != exclude)
            .min_by_key(|(_, s)| s.installed)
            .map(|(k, _)| *k)?;
        let old = self.held.remove(&key)?;
        self.retired.push_back(Retired {
            handle: old.handle,
            charge: old.charge,
        });
        Some(key)
    }

    /// Retires the held plan for `key`, respecting `RETIRED_ENTRIES`.
    pub fn evict(&mut self, key: &WeightsKey) -> bool {
        if self.retired.len() >= RETIRED_ENTRIES {
            return false;
        }
        if let Some(old) = self.held.remove(key) {
            self.retired.push_back(Retired {
                handle: old.handle,
                charge: old.charge,
            });
            true
        } else {
            false
        }
    }

    /// Credits a destroyed plan's charge back to the budget.
    pub fn credit(&mut self, freed: Freed) {
        self.budget.give_back(freed.bytes);
    }
}
