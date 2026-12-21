//! Forecast the presence of a mark conditional on a recorded response.
//! Keep the client opportunity distinct from a recorded flag. A prediction
//! is neither a mark nor a replacement for a response. This pure module
//! has no access to storage and never publishes a routing weight.

use crate::fit::{MAX_ROWS, MAX_VOTES, fit};
use polis_pca_kmeans::{Tid, Vote, VoteChoice};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Control absent, label missing, or observation inadmissible.
    Unavailable,
    /// A verified opportunity with no mark.
    Unmarked,
    /// A verified opportunity with a mark.
    Marked,
    /// A recorded binary field with no evidence about the client control.
    ExportOnly(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Use only verified opportunities.
    Offered,
    /// Predict the recorded flag, including observed fields whose UI is unknown.
    RecordedFlag,
}

impl Mark {
    fn label(self, target: Target) -> Option<f64> {
        match self {
            Self::Marked => Some(1.),
            Self::Unmarked => Some(0.),
            Self::ExportOnly(value) if target == Target::RecordedFlag => Some(f64::from(value)),
            Self::Unavailable | Self::ExportOnly(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Observation {
    pub vote: Vote,
    pub mark: Mark,
}

pub struct Forecast {
    pub overall: f64,
    pub personal: f64,
    pub statement: f64,
    /// Comment rate plus this person's past marking residual.
    pub combined: f64,
    /// Add importance loadings on agreement factors, using full training projections.
    pub shared: f64,
    /// Remove each training answer from its own projection before fitting its loading.
    pub omitted: f64,
}

type Vector = [f64; 8];

struct Statement {
    tid: Tid,
    rate: f64,
    agree: f64,
    direction: Vector,
    weights: [Vector; 2],
}

/// One frozen set of comment rows. No participant identifiers or histories.
pub struct Model {
    cutoff_ms: i64,
    target: Target,
    overall: f64,
    items: Vec<Statement>,
}

fn dot(a: &Vector, b: &Vector) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

// Recursively solve (X'X + 3I)u = X'r. Both the agreement projection
// and the subsequent importance fit have the same penalty.
struct Ridge {
    inv: [Vector; 8],
    u: Vector,
}

impl Ridge {
    fn new() -> Self {
        let mut inv = [[0.; 8]; 8];
        for (k, row) in inv.iter_mut().enumerate() {
            row[k] = 1. / 3.;
        }
        Self { inv, u: [0.; 8] }
    }
    fn change(&mut self, x: &Vector, y: f64, sign: f64) -> Result<(), &'static str> {
        let w = self.inv.map(|row| dot(&row, x));
        let d = 1. + sign * dot(&w, x);
        if !d.is_finite() || d <= 0. {
            return Err("singular importance projection");
        }
        let residual = y - dot(x, &self.u);
        for (k, row) in self.inv.iter_mut().enumerate() {
            let g = sign * w[k] / d;
            self.u[k] += g * residual;
            for (cell, b) in row.iter_mut().zip(w) {
                *cell -= g * b;
            }
        }
        Ok(())
    }
    fn without(&self, x: &Vector, y: f64) -> Result<Vector, &'static str> {
        let mut omitted = Self {
            u: self.u,
            inv: self.inv,
        };
        omitted.change(x, y, -1.)?;
        Ok(omitted.u)
    }
}

struct History {
    projection: Ridge,
    total: f64,
    residual: f64,
    n: f64,
}

fn decision(choice: VoteChoice, item: &Statement) -> Option<f64> {
    (choice != VoteChoice::Pass).then(|| f64::from(choice == VoteChoice::Agree) - item.agree)
}

impl History {
    fn new() -> Self {
        Self {
            projection: Ridge::new(),
            total: 0.,
            residual: 0.,
            n: 0.,
        }
    }
    fn habit(&self) -> f64 {
        self.residual / (5. + self.n)
    }
    fn add(
        &mut self,
        obs: &Observation,
        item: Option<&Statement>,
        target: Target,
        overall: f64,
    ) -> Result<(), &'static str> {
        if let Some(y) = obs.mark.label(target) {
            self.total += y;
            self.n += 1.;
            self.residual += y - item.map_or(overall, |x| x.rate);
        }
        // A recorded vote remains evidence about agreement even when
        // the control was unavailable. Passes have no agreement outcome.
        if let Some(x) = item
            && let Some(y) = decision(obs.vote.choice, x)
        {
            self.projection.change(&x.direction, y, 1.)?;
        }
        Ok(())
    }
}

fn counts(observations: &[Observation], target: Target) -> (f64, f64) {
    observations
        .iter()
        .filter_map(|o| o.mark.label(target))
        .fold((0., 0.), |(hits, n), y| (hits + y, n + 1.))
}

/// Supply a single conversation's scoped non-author responses in unique
/// (tid, pid) order. The exclusive cutoff is in the same clock as votes.
/// Require twenty of each outcome before estimating any mark rates.
/// The trained agreement basis uses every supplied vote. Only admissible
/// labels enter the mark totals, denominators, and importance regression.
/// When replaying histories, the caller must exclude repeated responses
/// across the boundary. The model intentionally retains no participant IDs.
pub fn train(rows: &[Observation], target: Target, cutoff_ms: i64) -> Result<Model, &'static str> {
    if rows.is_empty()
        || rows.len() > MAX_VOTES
        || rows
            .iter()
            .any(|o| o.vote.created < 0 || o.vote.created >= cutoff_ms)
    {
        return Err("invalid importance training window");
    }
    let (hits, n) = counts(rows, target);
    if hits < 20. || n - hits < 20. {
        return Err("insufficient importance outcomes");
    }
    let overall = (hits + 1.) / (n + 20.);
    let fitted = fit(&rows.iter().map(|o| o.vote).collect::<Vec<_>>())?;
    let mut items = Vec::with_capacity(fitted.rows.len());
    let mut groups = Vec::with_capacity(rows.len());
    for (k, (group, row)) in rows
        .chunk_by(|a, b| a.vote.tid == b.vote.tid)
        .zip(fitted.rows)
        .enumerate()
    {
        let (yes, seen) = counts(group, target);
        items.push(Statement {
            tid: Tid(row.tid),
            rate: (yes + 20. * overall) / (seen + 20.),
            agree: row.rates[1],
            direction: row.vectors[1],
            weights: [[0.; 8]; 2],
        });
        groups.extend(group.iter().map(|obs| (k, obs)));
    }
    groups.sort_unstable_by_key(|&(k, obs)| (obs.vote.pid, k));
    let mut weights: Vec<_> = (0..items.len())
        .map(|_| [Ridge::new(), Ridge::new()])
        .collect();
    for person in groups.chunk_by(|a, b| a.1.vote.pid == b.1.vote.pid) {
        let mut h = History::new();
        for &(k, obs) in person {
            h.add(obs, Some(&items[k]), target, overall)?;
        }
        for &(k, obs) in person {
            let Some(y) = obs.mark.label(target) else {
                continue;
            };
            let x = &items[k];
            let residual = y - x.rate - h.habit();
            // This deletion removes the direct decision only. The shared
            // comment directions and base rates remain training estimates.
            let full = h.projection.u;
            let omitted = match decision(obs.vote.choice, x) {
                Some(r) => h.projection.without(&x.direction, r)?,
                None => full,
            };
            weights[k][0].change(&full, residual, 1.)?;
            weights[k][1].change(&omitted, residual, 1.)?;
        }
    }
    for (x, b) in items.iter_mut().zip(weights) {
        x.weights = b.map(|v| v.u);
        if !x.weights.iter().flatten().all(|v| v.is_finite()) {
            return Err("invalid importance weights");
        }
    }
    Ok(Model {
        cutoff_ms,
        target,
        overall,
        items,
    })
}

impl Model {
    fn lookup(&self, tid: Tid) -> Option<&Statement> {
        self.items
            .binary_search_by_key(&tid, |x| x.tid)
            .ok()
            .map(|i| &self.items[i])
    }

    /// Only this participant's known, unique earlier responses on other
    /// comments may appear in history. All responses at as_of_ms are hidden.
    /// A new comment uses the room rate with no latent adjustment.
    pub fn predict(
        &self,
        history: &[Observation],
        tid: Tid,
        as_of_ms: i64,
    ) -> Result<Forecast, &'static str> {
        if tid.0 < 0 || as_of_ms < self.cutoff_ms || history.len() > MAX_ROWS {
            return Err("invalid importance query");
        }
        let mut h = History::new();
        let mut seen = BTreeSet::new();
        for obs in history {
            let v = obs.vote;
            if v.pid.0 < 0
                || v.pid != history[0].vote.pid
                || v.tid.0 < 0
                || v.tid == tid
                || v.created < 0
                || v.created >= as_of_ms
                || !seen.insert(v.tid)
            {
                return Err("invalid importance history");
            }
            h.add(obs, self.lookup(v.tid), self.target, self.overall)?;
        }
        let item = self.lookup(tid);
        let statement = item.map_or(self.overall, |x| x.rate);
        let baseline = statement + h.habit();
        let [shared, omitted] = item.map_or([baseline; 2], |x| {
            x.weights.map(|b| baseline + dot(&b, &h.projection.u))
        });
        if !shared.is_finite() || !omitted.is_finite() {
            return Err("invalid importance forecast");
        }
        Ok(Forecast {
            overall: self.overall,
            personal: (h.total + 5. * self.overall) / (h.n + 5.),
            statement,
            combined: baseline.clamp(0., 1.),
            shared: shared.clamp(0., 1.),
            omitted: omitted.clamp(0., 1.),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::Pid;

    fn panel() -> Vec<Observation> {
        (0..8)
            .flat_map(|t| {
                (0..20).map(move |p| Observation {
                    vote: Vote {
                        pid: Pid(p),
                        tid: Tid(t),
                        created: i64::from(t + 1),
                        choice: match (p + t) % 4 {
                            0 => VoteChoice::Pass,
                            1 => VoteChoice::Disagree,
                            _ => VoteChoice::Agree,
                        },
                    },
                    mark: match (t + p) % 4 {
                        0 => Mark::Marked,
                        1 => Mark::Unavailable,
                        2 => Mark::Unmarked,
                        _ => Mark::ExportOnly(false),
                    },
                })
            })
            .collect()
    }

    #[test]
    fn unknown_opportunity_only_counts_for_the_explicit_recorded_flag_task()
    -> Result<(), &'static str> {
        let v = panel();
        // All marks happen to be on passes. 40 unavailable observations
        // must stay out of both denominators. Only verified opportunities
        // are counted for the offered-control model.
        let offered = train(&v, Target::Offered, 9)?;
        let recorded = train(&v, Target::RecordedFlag, 9)?;
        assert_eq!(offered.overall, 41. / 100.);
        assert_eq!(recorded.overall, 41. / 140.);
        let x = offered.predict(&[v[1], v[41]], Tid(7), 9)?;
        assert_eq!(x.statement, (5. + 20. * offered.overall) / 30.);
        assert_eq!(x.combined, x.statement);
        let y = recorded.predict(&[v[1], v[41]], Tid(7), 9)?;
        assert!(y.combined < y.statement);
        Ok(())
    }

    #[test]
    fn training_requires_twenty_of_each_outcome() -> Result<(), &'static str> {
        let mut rows = panel();
        for target in [Target::Offered, Target::RecordedFlag] {
            // Keep the total fixed. Unavailable labels cannot fill either shortfall.
            for marked in [19, 21, 20] {
                for (i, row) in rows.iter_mut().enumerate() {
                    row.mark = match target {
                        _ if i >= 40 => Mark::Unavailable,
                        Target::RecordedFlag => Mark::ExportOnly(i < marked),
                        Target::Offered if i < marked => Mark::Marked,
                        Target::Offered => Mark::Unmarked,
                    };
                }
                let result = train(&rows, target, 9);
                if marked == 20 {
                    assert_eq!(result?.overall, 21. / 60.);
                } else {
                    assert!(matches!(result, Err("insufficient importance outcomes")));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn unsupported_labels_cannot_be_interpreted_as_training_zeros() {
        let mut v = panel();
        for x in &mut v {
            x.mark = Mark::Unavailable;
        }
        assert!(train(&v, Target::RecordedFlag, 9).is_err());
        for x in &mut v {
            x.mark = Mark::ExportOnly(x.vote.pid.0 % 2 == 0);
        }
        assert!(train(&v, Target::Offered, 9).is_err());
        assert!(train(&v, Target::RecordedFlag, 9).is_ok());
        for x in &mut v {
            x.mark = Mark::Unmarked;
        }
        assert!(train(&v, Target::Offered, 9).is_err());
    }

    #[test]
    fn reject_cross_person_history_future_rows_duplicates_and_target_answers()
    -> Result<(), &'static str> {
        let mut v = panel();
        assert!(train(&v, Target::Offered, 8).is_err());
        let m = train(&v, Target::Offered, 9)?;
        assert!(m.predict(&[], Tid(0), 8).is_err());
        assert!(m.predict(&[v[0]], Tid(0), 9).is_err());
        assert!(m.predict(&[v[0], v[0]], Tid(2), 9).is_err());
        assert!(m.predict(&[v[0], v[21]], Tid(2), 9).is_err());
        v[0].vote.created = 9;
        assert!(m.predict(&[v[0]], Tid(1), 9).is_err());
        assert!(m.predict(&[v[0]], Tid(1), 10).is_ok());
        Ok(())
    }

    #[test]
    fn no_history_and_unseen_statement_have_no_latent_term() -> Result<(), &'static str> {
        let v = panel();
        let m = train(&v, Target::Offered, 9)?;
        let empty = m.predict(&[], Tid(0), 9)?;
        assert_eq!(empty.omitted, empty.statement);
        let cold = m.predict(&[v[0]], Tid(42), 9)?;
        assert_eq!(cold.statement, cold.overall);
        assert!(cold.combined > cold.overall);
        assert_eq!(cold.shared, cold.combined);
        assert_eq!(cold.omitted, cold.combined);
        Ok(())
    }

    #[test]
    fn removing_a_training_answer_matches_full_refit_of_its_projection() -> Result<(), &'static str>
    {
        let data: Vec<(Vector, f64)> = (0..28)
            .map(|k| {
                (
                    std::array::from_fn(|j| ((j * 19 + k * 13 + j * k) % 31) as f64 / 31.),
                    k as f64 / 28. - 0.5,
                )
            })
            .collect();
        let mut all = Ridge::new();
        for (x, y) in &data {
            all.change(x, *y, 1.)?;
        }
        for (k, (x, y)) in data.iter().enumerate() {
            let mut direct = Ridge::new();
            for (j, (v, r)) in data.iter().enumerate() {
                if j != k {
                    direct.change(v, *r, 1.)?;
                }
            }
            let removed = all.without(x, *y)?;
            for (a, b) in removed.iter().zip(direct.u) {
                assert!((a - b).abs() < 1e-12);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_coordinates_distinguish_identical_mark_histories() -> Result<(), &'static str> {
        // Two equal-sized sides mark opposite sets of comments. Give
        // two new people opposite decisions but no observed mark history.
        let training: Vec<_> = (0..16)
            .flat_map(|t| {
                (0..40).map(move |p| {
                    let agrees = (p + t) % 2 == 0;
                    Observation {
                        vote: Vote {
                            tid: Tid(t),
                            pid: Pid(p),
                            created: 1,
                            choice: if agrees {
                                VoteChoice::Agree
                            } else {
                                VoteChoice::Disagree
                            },
                        },
                        mark: if agrees { Mark::Marked } else { Mark::Unmarked },
                    }
                })
            })
            .collect();
        let m = train(&training, Target::Offered, 2)?;
        let forecast = |parity: usize| {
            let history: Vec<_> = (0..5)
                .map(|t| Observation {
                    vote: Vote {
                        pid: Pid(80 + parity as i32),
                        created: 2,
                        ..training[t * 40 + parity].vote
                    },
                    mark: Mark::Unavailable,
                })
                .collect();
            m.predict(&history, Tid(6), 3)
        };
        let a = forecast(0)?;
        let b = forecast(1)?;
        assert_eq!(a.combined, b.combined);
        assert!(a.omitted > b.omitted + 0.1);
        assert!(a.shared > b.shared + 0.1);
        Ok(())
    }

    #[test]
    fn observed_export_fields_do_not_change_verified_mark_forecasts() -> Result<(), &'static str> {
        let mut v = panel();
        let first = train(&v, Target::Offered, 9)?;
        for row in &mut v {
            if matches!(row.mark, Mark::ExportOnly(_)) {
                row.mark = Mark::ExportOnly(true);
            }
        }
        let second = train(&v, Target::Offered, 9)?;
        let h = [v[0], v[20], v[40], v[60]];
        let a = first.predict(&h, Tid(4), 9)?;
        let b = second.predict(&h, Tid(4), 9)?;
        assert_eq!(a.overall, b.overall);
        assert_eq!(a.omitted, b.omitted);
        assert_eq!(a.shared, b.shared);
        Ok(())
    }
}
