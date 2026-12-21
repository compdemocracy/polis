//! Offline accounting for one preselected occasion per person. The caller
//! supplies deduplicated, non-author opportunities and a terminal outcome
//! for each. A suggestion is not a presentation. No persistence or IDs in
//! the aggregates. No logging, allocation, or randomization in this module.

use crate::importance::{Forecast, Mark, Target};
use polis_learning_draw::{
    Answer, Arm, Candidate, Mode, Refusal, ShadowInput,
    importance::{Profile, Weighting},
};

/// Bounded audit of the probability of the actual ordinary offer under
/// each policy. Requires a complete, frozen, eligible set of at most LIMIT.
/// Not applicable to a shortlist or to two sampled contenders.
pub struct Comparison {
    pub ordinary: f64,
    pub guarded: f64,
    /// Candidate, target, both. A missing or stale profile cannot veto MF.
    pub alternatives: Result<Option<[f64; 3]>, Refusal>,
}
pub fn compare(
    input: &ShadowInput<'_>,
    actual_tid: i32,
    profile: Option<&Profile>,
) -> Result<Comparison, Refusal> {
    let ordinary = input.plan(Arm::Base)?;
    let i = input
        .candidates
        .iter()
        .position(|c| c.tid == actual_tid)
        .ok_or(Refusal::Candidate)?;
    let p = ordinary.probabilities()[i];
    if p <= 0. {
        return Err(Refusal::Weight);
    }
    let guarded = input.reserve(Arm::Guarded)?.probabilities()[i];
    let alternatives = profile
        .filter(|prior| prior.supported())
        .map(|prior| {
            let prob = |mode| {
                input
                    .important(prior, mode)
                    .map(|plan| plan.probabilities()[i])
            };
            Ok([
                prob(Weighting::Candidate)?,
                prob(Weighting::Target)?,
                prob(Weighting::Both)?,
            ])
        })
        .transpose();
    Ok(Comparison {
        ordinary: p,
        guarded,
        alternatives,
    })
}

/// Final disposition at a fixed follow-up horizon. Loss of telemetry
/// is distinct from an observed exit. Count passes as responses.
pub enum Outcome {
    Unknown,
    NotPresented,
    ExitAfterPresentation,
    PresentedWithoutResponse,
    Response(Answer, Mark),
}
#[derive(Default)]
pub struct Summary {
    pub occasions: u64,
    pub protected: u64,
    pub unknown: u64,
    pub not_presented: u64,
    pub presented: u64,
    pub exits: u64,
    pub waiting_or_skipped: u64,
    pub answers: u64,
    pub passes: u64,
    pub verified_controls: u64,
    pub verified_marks: u64,
    pub flag_only: u64,
    pub flag_only_marks: u64,
    pub no_label: u64,
    pub forecast_offered: Scores,
    pub forecast_recorded: Scores,
}

#[derive(Default)]
pub struct Scores {
    pub paired: u64,
    pub personal_squared_error: f64,
    pub combined_squared_error: f64,
    pub factor_squared_error: f64,
}
struct Prediction {
    target: Target,
    values: [f64; 3],
}

/// Freeze the forecasts before the response. The same offered comment
/// must be used at resolution. Invalid scores never erase an observation.
#[must_use]
pub struct Pending {
    tid: i32,
    protected: bool,
    prediction: Option<Prediction>,
}
impl Pending {
    pub fn start(mode: Mode, actual: Candidate) -> Result<Self, Refusal> {
        if mode != Mode::Shadow {
            return Err(Refusal::Off);
        }
        if actual.tid < 0 || !(actual.base_weight > 0. && actual.base_weight.is_finite()) {
            return Err(Refusal::Candidate);
        }
        Ok(Self {
            tid: actual.tid,
            protected: actual.protected,
            prediction: None,
        })
    }

    pub fn forecast(&mut self, target: Target, f: &Forecast) -> Result<(), Refusal> {
        let values = [f.personal, f.combined, f.omitted];
        if !values.iter().all(|x| (0.0..=1.0).contains(x)) {
            return Err(Refusal::Numerics);
        }
        self.prediction = Some(Prediction { target, values });
        Ok(())
    }

    pub fn finish(self, tid: i32, outcome: Outcome, t: &mut Summary) -> Result<(), Refusal> {
        if self.tid != tid {
            return Err(Refusal::Candidate);
        }
        t.occasions += 1;
        t.protected += u64::from(self.protected);
        let (answer, mark) = match outcome {
            Outcome::Unknown => {
                t.unknown += 1;
                return Ok(());
            }
            Outcome::NotPresented => {
                t.not_presented += 1;
                return Ok(());
            }
            Outcome::ExitAfterPresentation => {
                t.presented += 1;
                t.exits += 1;
                return Ok(());
            }
            Outcome::PresentedWithoutResponse => {
                t.presented += 1;
                t.waiting_or_skipped += 1;
                return Ok(());
            }
            Outcome::Response(a, m) => (a, m),
        };
        t.presented += 1;
        t.answers += 1;
        t.passes += u64::from(matches!(answer, Answer::Pass));
        let positive = match mark {
            Mark::Unavailable => {
                t.no_label += 1;
                return Ok(());
            }
            Mark::Marked | Mark::Unmarked => {
                let y = mark == Mark::Marked;
                t.verified_controls += 1;
                t.verified_marks += u64::from(y);
                y
            }
            Mark::ExportOnly(y) => {
                t.flag_only += 1;
                t.flag_only_marks += u64::from(y);
                y
            }
        };
        if let Some(p) = self.prediction {
            let scores = match p.target {
                Target::Offered if matches!(mark, Mark::ExportOnly(_)) => return Ok(()),
                Target::Offered => &mut t.forecast_offered,
                Target::RecordedFlag => &mut t.forecast_recorded,
            };
            let errors = p.values.map(|x| (x - f64::from(positive)).powi(2));
            scores.paired += 1;
            scores.personal_squared_error += errors[0];
            scores.combined_squared_error += errors[1];
            scores.factor_squared_error += errors[2];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_learning_draw::{Active, Snapshot, Variant};
    #[allow(unused_imports)]
    mod fixture {
        use polis_learning_draw::*;
        include!("../../polis-learning-draw/src/test_data.rs");
    }
    fn forecast() -> Forecast {
        Forecast {
            overall: 0.2,
            personal: 0.5,
            statement: 0.1,
            combined: 0.25,
            shared: 0.6,
            omitted: 0.75,
        }
    }
    #[test]
    fn only_grade_real_responses_and_correct_denominators() -> Result<(), Refusal> {
        use Outcome::*;
        let c = fixture::candidates::<1>()[0];
        let mut t = Summary::default();
        for outcome in [
            Unknown,
            NotPresented,
            ExitAfterPresentation,
            PresentedWithoutResponse,
            Response(Answer::Pass, Mark::Unavailable),
            Response(Answer::Agree, Mark::ExportOnly(true)),
            Response(Answer::Disagree, Mark::Marked),
            Response(Answer::Pass, Mark::Unmarked),
        ] {
            let mut event = Pending::start(Mode::Shadow, c)?;
            event.forecast(Target::Offered, &forecast())?;
            event.finish(c.tid, outcome, &mut t)?;
        }
        assert_eq!(
            (t.occasions, t.unknown, t.not_presented, t.presented),
            (8, 1, 1, 6)
        );
        assert_eq!(
            (t.exits, t.waiting_or_skipped, t.answers, t.passes),
            (1, 1, 4, 2)
        );
        assert_eq!(
            (
                t.verified_controls,
                t.verified_marks,
                t.no_label,
                t.flag_only,
                t.flag_only_marks
            ),
            (2, 1, 1, 1, 1)
        );
        assert_eq!(t.forecast_offered.paired, 2);
        assert_eq!(t.forecast_offered.factor_squared_error, 0.625);
        assert_eq!(t.forecast_offered.personal_squared_error, 0.5);
        assert_eq!(t.forecast_recorded.paired, 0);
        let mut event = Pending::start(Mode::Shadow, c)?;
        event.forecast(Target::RecordedFlag, &forecast())?;
        event.finish(
            c.tid,
            Response(Answer::Agree, Mark::ExportOnly(false)),
            &mut t,
        )?;
        assert_eq!(t.forecast_recorded.paired, 1);
        assert_eq!(t.forecast_recorded.combined_squared_error, 0.0625);
        Ok(())
    }
    #[test]
    fn unknown_predictions_and_other_offers_do_not_corrupt_counts() -> Result<(), Refusal> {
        let c = fixture::candidates::<1>()[0];
        let mut t = Summary::default();
        assert!(matches!(Pending::start(Mode::Off, c), Err(Refusal::Off)));
        assert_eq!(
            Pending::start(Mode::Shadow, c)?.finish(c.tid + 1, Outcome::Unknown, &mut t),
            Err(Refusal::Candidate)
        );
        let mut e = Pending::start(Mode::Shadow, c)?;
        let invalid = Forecast {
            omitted: f64::NAN,
            ..forecast()
        };
        assert_eq!(
            e.forecast(Target::Offered, &invalid),
            Err(Refusal::Numerics)
        );
        e.finish(
            c.tid,
            Outcome::Response(Answer::Agree, Mark::Marked),
            &mut t,
        )?;
        assert_eq!(
            (t.occasions, t.verified_marks, t.forecast_offered.paired),
            (1, 1, 0)
        );
        Ok(())
    }
    #[test]
    fn actual_offer_shadow_has_independent_importance_availability() -> Result<(), Refusal> {
        use polis_learning_draw::importance::Counts;
        let (id, bytes) = fixture::fixture(Variant::Votes);
        let model = Snapshot::load(&bytes, id, 901).ok_or(Refusal::Generation)?;
        let active = Some(Active {
            snapshot: &model,
            expected: &id,
            now_ms: 901,
        });
        let mut c = fixture::candidates::<12>();
        c[0].protected = true;
        c[1].base_weight = 0.;
        let h = fixture::history();
        let input = ShadowInput {
            mode: Mode::Shadow,
            active,
            candidates: &c,
            history: &h,
        };
        let rows: Vec<_> = (0..72)
            .map(|tid| Counts {
                tid,
                marked: (tid % 4) as u32,
                responses: 41,
            })
            .collect();
        let profile = Profile::new(&model, &id, &rows)?;
        let x = compare(&input, c[0].tid, Some(&profile))?;
        assert_eq!(x.ordinary, x.guarded);
        assert_eq!(x.alternatives?, Some([x.ordinary; 3]));
        assert!(matches!(
            compare(&input, c[1].tid, None),
            Err(Refusal::Weight)
        ));
        assert!(matches!(
            compare(&input, 100, None),
            Err(Refusal::Candidate)
        ));
        let y = compare(&input, c[3].tid, None)?;
        assert_eq!(y.alternatives?, None);
        let z = compare(&input, c[3].tid, Some(&profile))?;
        assert_eq!(y.guarded, z.guarded);
        assert!(z.alternatives?.is_some());
        Ok(())
    }
}
