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
    HeldPlan, Installed, Lookup, MissReason, PlanCache, PlanHandle, Refused, Reservation,
    WeightsKey,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockWriteGuard, TryLockError};

/// A held plan, shared with whatever request is drawing with it.
#[derive(Clone, Debug)]
pub(crate) struct PlanRef(Arc<HeldPlan>);

impl PlanRef {
    pub(crate) fn new(held: HeldPlan) -> Self {
        Self(Arc::new(held))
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

/// Identity metadata of a held plan for metadata-only reconciliation.
pub(crate) type HeldMeta = ([u8; 16], [u8; 32], polis_routing_draw::chain::ChainState);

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

/// The held plans.
pub(crate) struct RoutingWeightsCache {
    inner: RwLock<PlanCache<PlanRef>>,
    counts: LookupCounts,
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
        })
    }

    /// The request path: a memory lookup with `try_read` only. Never waits,
    /// never reads, never sends anything.
    pub(crate) fn lookup(&self, key: &WeightsKey) -> Lookup<PlanRef> {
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

    /// The loader's side: a blocking lock, on the loader's thread only.
    pub(crate) fn locked(&self) -> Result<RwLockWriteGuard<'_, PlanCache<PlanRef>>, Poisoned> {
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
            let _ = self.locked()?.sweep_unconfigured();
            let Some(one) = self.locked()?.reclaim_one() else {
                return Ok(n);
            };
            let freed = one.destroy();
            self.locked()?.credit(freed);
            n += 1;
        }
    }

    /// Replaces the configured chain set atomically after reclaiming free
    /// retired slots. Returns `Err(ReconfigureError)` without mutating the
    /// cache if the list exceeds `MAX_CONFIGURED_CHAINS` or the budget cannot
    /// reserve the extra slot overhead.
    pub(crate) fn reconfigure(
        &self,
        chains: impl IntoIterator<Item = WeightsKey>,
    ) -> Result<Result<usize, polis_routing_draw::cache::ReconfigureError>, Poisoned> {
        let _ = self.reclaim()?;
        let res = self.locked()?.set_configured(chains);
        let _ = self.reclaim()?;
        Ok(res)
    }

    /// Evicts the oldest held plan other than `exclude` and reclaims free
    /// retired entries. Returns the evicted key if one was retired.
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

    /// Whether `bytes` can ever fit inside this cache's budget after standing
    /// overhead (used to avoid spinning retries on permanently oversized plans).
    pub(crate) fn can_fit_with_fixed(&self, bytes: u64) -> Result<bool, Poisoned> {
        Ok(self.locked()?.can_fit_with_fixed(bytes))
    }
    /// Returns the held `(job_id, chain_state)` for `key`, if loaded.
    pub(crate) fn held_meta(&self, key: &WeightsKey) -> Result<Option<HeldMeta>, Poisoned> {
        let g = self.locked()?;
        Ok(g.held_update(key)
            .map(|u| (u.job_id, u.output_sha256, u.chain_state)))
    }

    /// Evicts `key` from the cache when an authoritative read returns no row.
    pub(crate) fn evict(&self, key: &WeightsKey) -> Result<bool, Poisoned> {
        let mut g = self.locked()?;
        Ok(g.evict(key))
    }
}
