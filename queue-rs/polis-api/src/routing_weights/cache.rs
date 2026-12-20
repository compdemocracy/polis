//! The held plans, behind one lock, for a request to look up without ever
//! waiting.
//!
//! - **A request takes nothing but a memory lookup.** `lookup` takes the
//!   lock with `try_read` only: a lock held by the loader is a miss
//!   (`LockBusy`), never a wait, and a poisoned lock is a miss
//!   (`LockPoisoned`). It reads, sends nothing, starts no read and notes
//!   nothing: no request moves anything forward here.
//! - **The loader's side** (`reserve`, `install`, `reclaim`) takes the lock
//!   with a blocking `lock`, on the loader's own thread only, and holds it
//!   for in-memory work only: no statement, no read and no destruction of a
//!   plan happens while it is held.
//! - **Every byte is charged** (`POLIS_API_ROUTING_PLAN_CACHE_BYTES`): a
//!   reservation is taken before a read and released when dropped.

use polis_routing_draw::cache::{
    CachedPlan, HeldPlan, Installed, Lookup, MissReason, PlanCache, PlanHandle, Refused,
    Reservation, WeightsKey,
};
use polis_routing_draw::chain::{ChainKey, ChainState};
use std::ops::DerefMut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, TryLockError};
use std::time::Instant;

static VERIFY_EPOCH: OnceLock<Instant> = OnceLock::new();

fn verify_ns(at: Instant) -> u64 {
    let origin = *VERIFY_EPOCH.get_or_init(Instant::now);
    let ns = at.saturating_duration_since(origin).as_nanos();
    u64::try_from(ns).unwrap_or(u64::MAX).max(1)
}

/// A held plan and its update, shared with whoever is drawing with it.
/// Keep the vote time with the same handle as the tick, including when
/// another result replaces this one during a request.
#[derive(Clone, Debug)]
pub(crate) struct PlanRef(Arc<HeldPlan>, Option<i64>);

impl PlanRef {
    pub(crate) fn new(held: HeldPlan) -> Self {
        Self(Arc::new(held), None)
    }

    pub(crate) fn with_last_vote_timestamp(self, time: Option<i64>) -> Self {
        Self(self.0, time)
    }

    pub(crate) fn math_update(&self) -> Option<(i64, i64)> {
        self.update().math_tick.zip(self.1)
    }
}

impl std::ops::Deref for PlanRef {
    type Target = HeldPlan;
    fn deref(&self) -> &HeldPlan {
        &self.0
    }
}

impl PlanHandle for PlanRef {
    fn held(&self) -> &HeldPlan {
        &self.0
    }
    fn sole_owner(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }
}

/// The cache's lock was poisoned by a panic; the loader stops using it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Poisoned;

/// A changed capture must invalidate a pair even if the job and output
/// digest stayed the same. Original plans have no separate capture field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeldMeta {
    pub(crate) job_id: [u8; 16],
    pub(crate) output_sha256: [u8; 32],
    pub(crate) chain_state: ChainState,
    pub(crate) source: Option<[u8; 32]>,
}

impl HeldMeta {
    pub(crate) fn of(held: &HeldPlan) -> Self {
        let update = held.update();
        Self {
            job_id: update.job_id,
            output_sha256: update.output_sha256,
            chain_state: update.chain_state,
            source: match held.plan() {
                CachedPlan::Single(_) => None,
                CachedPlan::Pair(plan) => {
                    ChainKey::parse_hex(plan.source().as_str()).map(|key| *key.as_bytes())
                }
            },
        }
    }
}

/// Counts of what lookups and draws found, for one line of evidence; never a decision.
#[derive(Debug, Default)]
pub(crate) struct LookupCounts {
    pub(crate) hits: AtomicU64,
    pub(crate) not_configured: AtomicU64,
    pub(crate) no_plan: AtomicU64,
    pub(crate) lock_busy: AtomicU64,
    pub(crate) lock_poisoned: AtomicU64,
    /// Of the hits, those whose plan refused the draw.
    pub(crate) refused: AtomicU64,
}

/// The held plans, plus a lock-free verification deadline driven solely by
/// the background loader. Starts unavailable (`deadline_ns == 0`): nothing is
/// exposed until one complete, in-budget pass records a live deadline.
pub(crate) struct RoutingWeightsCache {
    inner: RwLock<PlanCache<PlanRef>>,
    counts: LookupCounts,
    stale: AtomicBool,
    deadline_ns: AtomicU64,
}

/// A reservation that goes back to the budget when dropped.
pub(crate) struct Reserved<'a> {
    cache: &'a RoutingWeightsCache,
    reservation: Option<Reservation>,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        if let Some(r) = self.reservation.take()
            && let Ok(mut c) = self.cache.locked()
        {
            c.release(r);
        }
    }
}

impl RoutingWeightsCache {
    /// A cache of `budget_bytes` for `chains`; `None` when the budget cannot
    /// hold its fixed charges.
    pub(crate) fn new(
        budget_bytes: u64,
        chains: impl IntoIterator<Item = WeightsKey>,
    ) -> Option<Self> {
        Some(Self {
            inner: RwLock::new(PlanCache::new(budget_bytes, chains)?),
            counts: LookupCounts::default(),
            stale: AtomicBool::new(false),
            deadline_ns: AtomicU64::new(0),
        })
    }

    /// Marks the cache stale so new lookups miss immediately.
    pub(crate) fn set_stale(&self, stale: bool) {
        self.stale.store(stale, Ordering::Relaxed);
    }

    /// Arms the verification deadline measured from the START of a complete,
    /// in-budget read or reconciliation pass. If the deadline has already
    /// elapsed (over-budget pass), keeps the cache unavailable.
    pub(crate) fn set_verified_deadline(&self, deadline: Instant) {
        let now = Instant::now();
        if now >= deadline {
            self.stale.store(true, Ordering::Relaxed);
            return;
        }
        self.deadline_ns
            .store(verify_ns(deadline), Ordering::Relaxed);
        self.stale.store(false, Ordering::Relaxed);
    }

    /// True before the first complete in-budget pass (`deadline_ns == 0`),
    /// after explicit stale marking, or once the monotonic verification
    /// deadline elapses (even while connected).
    pub(crate) fn is_stale(&self) -> bool {
        if self.stale.load(Ordering::Relaxed) {
            return true;
        }
        let dl = self.deadline_ns.load(Ordering::Relaxed);
        dl == 0 || verify_ns(Instant::now()) >= dl
    }

    /// The request path: a memory lookup with `try_read` only. Never waits,
    /// never reads, never sends anything. While unverified or past the
    /// verification deadline, every new lookup misses immediately (while any
    /// request already holding a `PlanRef` may finish cleanly).
    pub(crate) fn lookup(&self, key: &WeightsKey) -> Lookup<PlanRef> {
        if self.is_stale() {
            let reason = match self.inner.try_read() {
                Ok(cache) if cache.held_update(key).is_none() => match cache.lookup(key) {
                    Lookup::Miss(MissReason::NotConfigured) => MissReason::NotConfigured,
                    _ => MissReason::NoPlan,
                },
                Ok(_) => MissReason::NoPlan,
                Err(TryLockError::WouldBlock) => MissReason::LockBusy,
                Err(TryLockError::Poisoned(_)) => MissReason::LockPoisoned,
            };
            let counter = match reason {
                MissReason::NotConfigured => &self.counts.not_configured,
                MissReason::NoPlan => &self.counts.no_plan,
                MissReason::LockBusy => &self.counts.lock_busy,
                MissReason::LockPoisoned => &self.counts.lock_poisoned,
            };
            counter.fetch_add(1, Ordering::Relaxed);
            return Lookup::Miss(reason);
        }
        let found = match self.inner.try_read() {
            Ok(cache) => cache.lookup(key),
            Err(TryLockError::WouldBlock) => Lookup::Miss(MissReason::LockBusy),
            Err(TryLockError::Poisoned(_)) => Lookup::Miss(MissReason::LockPoisoned),
        };
        let counter = match &found {
            Lookup::Hit(_) => &self.counts.hits,
            Lookup::Miss(MissReason::NotConfigured) => &self.counts.not_configured,
            Lookup::Miss(MissReason::NoPlan) => &self.counts.no_plan,
            Lookup::Miss(MissReason::LockBusy) => &self.counts.lock_busy,
            Lookup::Miss(MissReason::LockPoisoned) => &self.counts.lock_poisoned,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        found
    }

    pub(crate) fn counts(&self) -> &LookupCounts {
        &self.counts
    }

    /// The loader's side: a blocking write lock, on the loader's thread only.
    pub(crate) fn locked(
        &self,
    ) -> Result<impl DerefMut<Target = PlanCache<PlanRef>> + '_, Poisoned> {
        self.inner.write().map_err(|_| Poisoned)
    }

    /// Reserves `n` bytes, reclaiming retired plans first if the budget is
    /// short; `None` when it still cannot.
    pub(crate) fn reserve(&self, n: u64) -> Result<Option<Reserved<'_>>, Poisoned> {
        let first = self.locked()?.try_reserve(n);
        let reservation = match first {
            Some(r) => Some(r),
            None => {
                self.reclaim()?;
                self.locked()?.try_reserve(n)
            }
        };
        Ok(reservation.map(|r| Reserved {
            cache: self,
            reservation: Some(r),
        }))
    }

    /// Holds `plan`, charged from `reserved`. A full retired list is
    /// reclaimed and the install tried once more; never a loop. A refused
    /// plan is dropped here, outside the lock.
    pub(crate) fn install(
        &self,
        plan: PlanRef,
        mut reserved: Reserved<'_>,
    ) -> Result<Result<bool, Refused>, Poisoned> {
        let Some(r) = reserved.reservation.take() else {
            return Ok(Err(Refused::ReservationShort));
        };
        let first = self.locked()?.install(plan, r);
        let (plan, r) = match first {
            Installed::Held { replaced } => return Ok(Ok(replaced)),
            Installed::Refused {
                handle,
                reservation,
                reason: Refused::RetiredFull,
            } => (handle, reservation),
            Installed::Refused {
                handle,
                reservation,
                reason,
            } => {
                reserved.reservation = Some(reservation);
                drop(handle);
                return Ok(Err(reason));
            }
        };
        self.reclaim()?;
        let second = self.locked()?.install(plan, r);
        match second {
            Installed::Held { replaced } => Ok(Ok(replaced)),
            Installed::Refused {
                handle,
                reservation,
                reason,
            } => {
                reserved.reservation = Some(reservation);
                drop(handle);
                Ok(Err(reason))
            }
        }
    }

    /// Destroys every retired plan no request holds any more, each outside
    /// the lock, and credits its charge back. Returns how many.
    pub(crate) fn reclaim(&self) -> Result<usize, Poisoned> {
        let mut n = 0;
        loop {
            let Some(one) = self.locked()?.reclaim_one() else {
                return Ok(n);
            };
            let freed = one.destroy();
            self.locked()?.credit(freed);
            n += 1;
        }
    }

    pub(crate) fn evict_oldest_except(
        &self,
        exclude: &WeightsKey,
    ) -> Result<Option<WeightsKey>, Poisoned> {
        let _ = self.reclaim()?;
        let evicted = self.locked()?.evict_oldest_except(exclude);
        if evicted.is_some() {
            let _ = self.reclaim()?;
        }
        Ok(evicted)
    }

    pub(crate) fn can_fit_with_fixed(&self, bytes: u64) -> Result<bool, Poisoned> {
        Ok(self.locked()?.can_fit_with_fixed(bytes))
    }

    pub(crate) fn held_meta(&self, key: &WeightsKey) -> Result<Option<HeldMeta>, Poisoned> {
        let found = self.locked()?.lookup(key);
        Ok(match found {
            Lookup::Hit(held) => Some(HeldMeta::of(&held)),
            Lookup::Miss(_) => None,
        })
    }

    pub(crate) fn evict(&self, key: &WeightsKey) -> Result<bool, Poisoned> {
        let evicted = self.locked()?.evict(key);
        if evicted {
            let _ = self.reclaim()?;
        }
        Ok(evicted)
    }

    pub(crate) fn evict_all(&self) -> Result<usize, Poisoned> {
        let n = self.locked()?.evict_all();
        if n > 0 {
            let _ = self.reclaim()?;
        }
        Ok(n)
    }
}
