//! Three-way vote learning with independent weights on candidate comments
//! and on the forecast targets. This module only consumes earlier counts.
//! Its input represents recorded responses, with no inference about which
//! people could see the control or how they value unmarked comments.
use super::{Arm, Candidate, Expected, PROBES, Plan, Refusal, ShadowInput, Snapshot, Variant};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub tid: i32,
    pub responses: u32,
    pub marked: u32,
}
impl Counts {
    /// Bounded lift, half strength at five marks per hundred responses
    /// after adding twenty to the denominator. No positives means no lift.
    pub fn signal(self) -> Result<f64, Refusal> {
        if self.tid < 0 || self.marked > self.responses {
            return Err(Refusal::Weight);
        }
        let m = f64::from(self.marked);
        Ok(m / (m + 0.05 * (f64::from(self.responses) + 20.)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weighting {
    Neither,
    Candidate,
    Target,
    Both,
}
impl Weighting {
    pub const ALL: [Self; 4] = [Self::Neither, Self::Candidate, Self::Target, Self::Both];
    pub(super) fn target(self) -> bool {
        matches!(self, Self::Target | Self::Both)
    }
    pub(super) fn candidate(self) -> bool {
        matches!(self, Self::Candidate | Self::Both)
    }
}

/// Preload outside the request path. The caller must verify source and
/// eligibility independently. An absent record is different from a
/// verified comment with zero positive marks.
pub struct Profile {
    pub(super) expected: Expected,
    values: Vec<(i32, f64)>,
    pub(super) probe_weights: [f64; PROBES],
    digest: [u8; 32],
    observed: bool,
    supported: bool,
}
impl Profile {
    /// Exactly one response count per fitted comment, in snapshot order.
    pub fn new(snapshot: &Snapshot, id: &Expected, counts: &[Counts]) -> Result<Self, Refusal> {
        if id.variant != Variant::Votes {
            return Err(Refusal::Variant);
        }
        let probes = snapshot.checked_probes(id, counts)?;
        let mut signature = Sha256::new();
        signature.update(b"polis-importance-counts/1");
        signature.update(id.output_sha256);
        let mut values = Vec::with_capacity(counts.len());
        let (mut marked, mut unmarked) = (0_u64, 0_u64);
        for c in counts {
            let signal = c.signal()?;
            marked += u64::from(c.marked);
            unmarked += u64::from(c.responses - c.marked);
            values.push((c.tid, signal));
            signature.update(c.tid.to_be_bytes());
            signature.update(c.responses.to_be_bytes());
            signature.update(c.marked.to_be_bytes());
        }
        let probe_weights = probes.map(|i| 1. + 4. * values[i].1);
        Ok(Self {
            expected: *id,
            values,
            probe_weights,
            digest: signature.finalize().into(),
            observed: marked > 0,
            supported: marked >= 20 && unmarked >= 20,
        })
    }
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
    pub fn has_marks(&self) -> bool {
        self.observed
    }
    /// The minimum comparison window. The source must still establish
    /// non-author status, scope and time ordering before construction.
    pub fn supported(&self) -> bool {
        self.supported
    }
    pub fn signal(&self, tid: i32) -> Option<f64> {
        self.values
            .binary_search_by_key(&tid, |pair| pair.0)
            .ok()
            .map(|i| self.values[i].1)
    }
    /// Preserve protected and zero masses exactly. Only the conditional
    /// distribution on supported, unprotected candidates changes.
    pub(super) fn lift(&self, p: &mut [f64], items: &[Candidate]) -> Result<(), Refusal> {
        let mut before = 0.;
        let mut after = 0.;
        let mut changed = false;
        for (mass, c) in p.iter_mut().zip(items) {
            if c.protected || *mass == 0. {
                continue;
            }
            let priority = self.signal(c.tid).ok_or(Refusal::UnscopedStatement)?;
            before += *mass;
            changed |= priority > 0.;
            *mass *= 1. + priority;
            after += *mass;
        }
        if !changed {
            return Ok(());
        }
        let scale = before / after;
        for (mass, c) in p.iter_mut().zip(items) {
            if c.protected || *mass == 0. {
                continue;
            }
            *mass *= scale;
            if !mass.is_finite() || *mass <= 0. {
                return Err(Refusal::Numerics);
            }
        }
        Ok(())
    }
}

impl ShadowInput<'_> {
    /// Decline on a stale binding. Keep the existing protection when the prior
    /// has insufficient support. Never replace the participant's real offer.
    pub fn important(&self, profile: &Profile, mode: Weighting) -> Result<Plan, Refusal> {
        self.reserve_inner(Arm::Guarded, Some((profile, mode)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Active, MAX_AGE_MS, Mode, test_data::*};
    fn counts() -> Vec<Counts> {
        (0..72)
            .map(|tid| Counts {
                tid,
                responses: 80,
                marked: 0,
            })
            .collect()
    }
    fn run(
        check: impl FnOnce(ShadowInput<'_>, &Snapshot, &Expected) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let (id, bytes) = fixture(Variant::Votes);
        let snap = Snapshot::load(&bytes, id, 901).ok_or(Refusal::Generation)?;
        let mut c = candidates::<16>();
        c[0].base_weight = c[1].base_weight;
        c[2].protected = true;
        c[3].tid = 900;
        c[4].base_weight = 0.;
        check(
            ShadowInput {
                mode: Mode::Shadow,
                active: Some(Active {
                    snapshot: &snap,
                    expected: &id,
                    now_ms: 901,
                }),
                history: &history(),
                candidates: &c,
            },
            &snap,
            &id,
        )
    }

    #[test]
    fn prior_requires_exact_binding_and_real_counts() -> Result<(), Refusal> {
        run(|_, s, id| {
            let mut rows = counts();
            let original = Profile::new(s, id, &rows)?;
            assert!(!original.has_marks());
            assert_eq!(original.signal(5), Some(0.));
            assert_eq!(original.signal(900), None);
            rows[5].marked = 5;
            let half = Profile::new(s, id, &rows)?;
            assert_eq!(half.signal(5), Some(0.5));
            assert_ne!(half.digest(), original.digest());
            assert!(matches!(
                Profile::new(s, &Expected { tick: 4, ..*id }, &rows),
                Err(Refusal::Generation)
            ));
            rows[5].marked = 81;
            assert!(matches!(Profile::new(s, id, &rows), Err(Refusal::Weight)));
            rows[5].marked = 0;
            rows.swap(6, 7);
            assert!(matches!(
                Profile::new(s, id, &rows),
                Err(Refusal::UnscopedStatement)
            ));
            assert!(matches!(
                Profile::new(s, id, &rows[..70]),
                Err(Refusal::UnscopedStatement)
            ));
            Ok(())
        })
    }

    #[test]
    fn empty_mark_history_keeps_every_guarded_probability() -> Result<(), Refusal> {
        run(|q, s, id| {
            let profile = Profile::new(s, id, &counts())?;
            let original = q.reserve(Arm::Guarded)?;
            for mode in Weighting::ALL {
                let next = q.important(&profile, mode)?;
                assert_eq!(original.probabilities(), next.probabilities());
            }
            Ok(())
        })
    }

    #[test]
    fn require_both_outcomes_even_with_real_marks() -> Result<(), Refusal> {
        run(|q, s, id| {
            let baseline = q.reserve(Arm::Guarded)?;
            for (marked, responses, ok) in [(19, 40, false), (20, 39, false), (20, 40, true)] {
                let mut rows = counts();
                for c in &mut rows {
                    c.responses = 0;
                }
                rows[5].responses = responses;
                rows[5].marked = marked;
                let profile = Profile::new(s, id, &rows)?;
                assert_eq!(profile.supported(), ok);
                assert!(profile.has_marks());
                let alternative = q.important(&profile, Weighting::Candidate)?;
                assert_eq!(baseline.probabilities() != alternative.probabilities(), ok);
            }
            Ok(())
        })
    }

    #[test]
    fn candidate_lift_only_changes_free_mass_and_target_keeps_ties() -> Result<(), Refusal> {
        run(|q, s, id| {
            let mut rows = counts();
            for i in [5, 7, 9, 64] {
                rows[i].marked = 5
            }
            let profile = Profile::new(s, id, &rows)?;
            let prior = q.plan(Arm::Base)?;
            for mode in Weighting::ALL {
                let plan = q.important(&profile, mode)?;
                let v = plan.probabilities();
                let expected_ratio = if mode.candidate() { 1.5 } else { 1. };
                assert!((v[0] / v[1] - expected_ratio).abs() < 1e-12);
                for i in [2, 3, 4] {
                    assert_eq!(v[i], prior.probabilities()[i])
                }
                assert!((v.iter().sum::<f64>() - 1.).abs() < 1e-12);
                if mode == Weighting::Neither {
                    assert_eq!(v, q.reserve(Arm::Guarded)?.probabilities())
                }
            }
            assert_eq!(profile.probe_weights[0], 3.);
            assert_eq!(profile.probe_weights[1], 1.);
            let mut changes = 0;
            for tid in 5..37 {
                let mut r = counts();
                r[tid].marked = 80;
                let p = Profile::new(s, id, &r)?;
                let t = q.important(&p, Weighting::Target)?;
                changes +=
                    usize::from(t.probabilities() != q.reserve(Arm::Guarded)?.probabilities());
            }
            assert!(changes > 0);
            Ok(())
        })
    }

    #[test]
    fn no_comparison_off_stale_or_mixed() -> Result<(), Refusal> {
        run(|mut q, s, id| {
            let mut profile = Profile::new(s, id, &counts())?;
            profile.expected.zid = 2;
            assert!(matches!(
                q.important(&profile, Weighting::Both),
                Err(Refusal::Generation)
            ));
            profile.expected = *id;
            q.active.as_mut().ok_or(Refusal::MissingSnapshot)?.now_ms += MAX_AGE_MS;
            assert!(matches!(
                q.important(&profile, Weighting::Both),
                Err(Refusal::Generation)
            ));
            q.mode = Mode::Off;
            assert!(matches!(
                q.important(&profile, Weighting::Both),
                Err(Refusal::Off)
            ));
            Ok(())
        })
    }
}
