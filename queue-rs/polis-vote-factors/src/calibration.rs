//! Calibrate pass and conditional agreement using later entrants in the
//! current math capture. Only inputs strictly earlier than the split train
//! the provisional map. No held-out participant contributes to that map.
//! A final fit can subsequently use all the captured observations.
//!
//! The split operates on the already reduced, unique votes. It does not
//! reconstruct earlier revisions of a vote. No participant data is stored.

use crate::fit::{MAX_PEOPLE, MAX_ROWS, MAX_VOTES, Row, fit};
use polis_pca_kmeans::{Vote, VoteChoice};
use std::f64::consts::LN_2;

const PEOPLE_LIMIT: usize = 8192;
const LABEL_LIMIT: usize = 21;
const MIN_PEOPLE: usize = 8;

type Coef = [f64; 5];
type Vector = [f64; 8];

/// Returns corrections in pass, conditional agreement order. Each correction
/// comprises intercept, prior log odds, log(1+depth), four times habit, and
/// four times latent effect. Unsupported tasks use the raw model independently.
pub fn calibrate(votes: &[Vote]) -> [Option<[f64; 5]>; 2] {
    let Some(tasks) = examples(votes) else {
        return [None; 2];
    };
    tasks.map(|task| regression(&task))
}

struct Example {
    x: Coef,
    positive: bool,
}

#[derive(Default)]
struct Task {
    people: usize,
    data: Vec<Example>,
}

fn examples(votes: &[Vote]) -> Option<[Task; 2]> {
    if votes.is_empty()
        || votes.len() > MAX_VOTES
        || votes
            .iter()
            .any(|v| v.pid.0 < 0 || v.tid.0 < 0 || v.created < 0)
        || votes
            .windows(2)
            .any(|w| (w[0].tid, w[0].pid) >= (w[1].tid, w[1].pid))
        || votes.chunk_by(|a, b| a.tid == b.tid).count() > MAX_ROWS
    {
        return None;
    }
    let mut ordered: Vec<_> = votes.iter().collect();
    ordered.sort_unstable_by_key(|v| (v.pid, v.created, v.tid));
    let mut entrants: Vec<_> = ordered
        .chunk_by(|a, b| a.pid == b.pid)
        .take(MAX_PEOPLE + 1)
        .collect();
    if entrants.len() > MAX_PEOPLE {
        return None;
    }
    entrants.sort_unstable_by_key(|g| (g[0].created, g[0].pid));
    // Keep the whole timestamp on the held-out side, even when the
    // nominal first two-thirds boundary falls in its middle.
    let cutoff = entrants[entrants.len() * 2 / 3][0].created;
    let first = entrants.partition_point(|g| g[0].created < cutoff);
    if first < MIN_PEOPLE || entrants.len() - first < MIN_PEOPLE {
        return None;
    }
    let training: Vec<_> = votes
        .iter()
        .filter(|v| v.created < cutoff)
        .copied()
        .collect();
    let model = fit(&training).ok()?;
    let passes = training
        .iter()
        .filter(|v| v.choice == VoteChoice::Pass)
        .count();
    let agrees = training
        .iter()
        .filter(|v| v.choice == VoteChoice::Agree)
        .count();
    let cold = Row {
        tid: 0,
        rates: [
            (passes as f64 + 1.) / (training.len() as f64 + 2.),
            (agrees as f64 + 1.) / ((training.len() - passes) as f64 + 2.),
        ],
        vectors: [[0.; 8]; 2],
    };
    drop(training);

    // At most 172,032 examples per task. Each label sees up to twenty
    // strictly earlier votes by that person. Order ties by pid and tid for
    // the limits only. All labels at one instant see the same history.
    let mut tasks = [Task::default(), Task::default()];
    for &person in entrants[first..].iter().take(PEOPLE_LIMIT) {
        let person = &person[..person.len().min(LABEL_LIMIT)];
        let before = tasks.each_ref().map(|t| t.data.len());
        let mut history = [History::new(), History::new()];
        let mut depth = 0;
        for tick in person.chunk_by(|a, b| a.created == b.created) {
            let lookup = |vote: &Vote| {
                model
                    .rows
                    .binary_search_by_key(&vote.tid.0, |row| row.tid)
                    .map(|i| &model.rows[i])
                    .unwrap_or(&cold)
            };
            let log_depth = log(1. + depth as f64);
            for vote in tick {
                let row = lookup(vote);
                for (k, positive) in outcomes(vote.choice) {
                    let p = row.rates[k].clamp(1e-4, 1. - 1e-4);
                    let h = &history[k];
                    let x = [
                        1.,
                        log(p / (1. - p)),
                        log_depth,
                        4. * h.total / (5. + h.count),
                        4. * dot(&h.position, &row.vectors[k]),
                    ];
                    tasks[k].data.push(Example { x, positive });
                }
            }
            for vote in tick {
                let row = lookup(vote);
                for (k, positive) in outcomes(vote.choice) {
                    history[k].add(&row.vectors[k], f64::from(positive) - row.rates[k])?;
                }
            }
            depth += tick.len();
        }
        for (task, n) in tasks.iter_mut().zip(before) {
            task.people += usize::from(task.data.len() > n);
        }
    }
    Some(tasks)
}

fn outcomes(choice: VoteChoice) -> impl Iterator<Item = (usize, bool)> {
    let pass = choice == VoteChoice::Pass;
    [(0, pass), (1, choice == VoteChoice::Agree)]
        .into_iter()
        .take(if pass { 1 } else { 2 })
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

struct History {
    inv: [Vector; 8],
    position: Vector,
    total: f64,
    count: f64,
}
impl History {
    fn new() -> Self {
        let mut inv = [[0.; 8]; 8];
        for (k, row) in inv.iter_mut().enumerate() {
            row[k] = 1. / 3.;
        }
        Self {
            inv,
            position: [0.; 8],
            total: 0.,
            count: 0.,
        }
    }
    // Update the ridge projection with a rank-one inverse update.
    fn add(&mut self, v: &Vector, residual: f64) -> Option<()> {
        let w = self.inv.map(|r| dot(&r, v));
        let denom = 1. + dot(v, &w);
        if !denom.is_finite() || denom <= 0. {
            return None;
        }
        let error = residual - dot(v, &self.position);
        for (k, row) in self.inv.iter_mut().enumerate() {
            let gain = w[k] / denom;
            self.position[k] += gain * error;
            for (cell, weight) in row.iter_mut().zip(w) {
                *cell -= gain * weight;
            }
        }
        self.total += residual;
        self.count += 1.;
        Some(())
    }
}

// The coefficient bytes enter a versioned graph result. Use fixed-order
// range reductions to avoid dependency on platform transcendental functions.
// Inputs to log are finite normal positive numbers in [4e-5, 25_000].
fn log(x: f64) -> f64 {
    let e = (x.to_bits() >> 52) as i32 - 1023;
    let m = f64::from_bits((x.to_bits() & ((1u64 << 52) - 1)) | (1023u64 << 52));
    let z = (m - 1.) / (m + 1.);
    // log(m) = 2 atanh(z), |z| <= 1/3.
    let mut p = 0.;
    for k in (0..20).rev() {
        p = 1. / f64::from(2 * k + 1) + z * z * p;
    }
    f64::from(e) * LN_2 + 2. * z * p
}

fn logistic(x: f64) -> f64 {
    // exp(-abs(x)) = 2^-k * exp(r), -log(2) <= r <= 0.
    let a = x.abs().min(40.);
    let k = (a / LN_2) as u64;
    let r = k as f64 * LN_2 - a;
    let mut p = 1.;
    for i in (1..=18).rev() {
        p = 1. + r * p / f64::from(i);
    }
    let tail = f64::from_bits((1023 - k) << 52) * p;
    if x < 0. {
        tail / (1. + tail)
    } else {
        1. / (1. + tail)
    }
}

/// Logistic negative log likelihood (sum) plus one half the squared
/// slopes. The intercept is unpenalized. Require at least eight distinct
/// contributors, 64 outcomes, and eight examples of each class per task.
fn regression(task: &Task) -> Option<Coef> {
    let n = task.data.len();
    let positives = task.data.iter().filter(|e| e.positive).count();
    if task.people < MIN_PEOPLE || n < 64 || positives < 8 || n - positives < 8 {
        return None;
    }
    let mut beta = [0.; 5];
    beta[0] = log(positives as f64 / (n - positives) as f64);
    for _ in 0..48 {
        let mut h = [[0.; 5]; 5];
        let mut g = beta;
        g[0] = 0.;
        for (k, row) in h.iter_mut().enumerate().skip(1) {
            row[k] = 1.;
        }
        for e in &task.data {
            let p = logistic(dot(&e.x, &beta));
            let w = p * (1. - p);
            let error = p - f64::from(e.positive);
            for (i, &xi) in e.x.iter().enumerate() {
                g[i] += error * xi;
                for (cell, xj) in h[i][..=i].iter_mut().zip(e.x) {
                    *cell += w * xi * xj;
                }
            }
        }
        if g.iter().all(|x| x.abs() <= 1e-9 * n as f64) {
            return beta
                .iter()
                .all(|b| b.is_finite() && b.abs() <= 128.)
                .then_some(beta);
        }
        let step = solve(h, g)?;
        // Damp each Newton step to at most one unit of change in any
        // fitted log odds, limiting curvature changes on imbalanced data.
        let scale = task
            .data
            .iter()
            .map(|e| dot(&e.x, &step).abs())
            .fold(1., f64::max);
        for (b, d) in beta.iter_mut().zip(step) {
            *b -= d / scale;
        }
    }
    None
}

// Cholesky solve using the lower triangle of the 5x5 Hessian.
fn solve(mut h: [Coef; 5], mut g: Coef) -> Option<Coef> {
    for i in 0..5 {
        for j in 0..=i {
            let r = h[i][j] - dot(&h[i][..j], &h[j][..j]);
            h[i][j] = if i == j {
                if !r.is_finite() || r <= 0. {
                    return None;
                }
                r.sqrt()
            } else {
                r / h[j][j]
            };
        }
        g[i] = (g[i] - dot(&h[i][..i], &g[..i])) / h[i][i];
    }
    for i in (0..5).rev() {
        g[i] /= h[i][i];
        let value = g[i];
        for (x, l) in g[..i].iter_mut().zip(&h[i]) {
            *x -= value * l;
        }
    }
    g.iter().all(|x| x.is_finite()).then_some(g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::{
        Pid, Tid,
        VoteChoice::{Agree, Disagree, Pass},
    };

    // With 30 distinct first timestamps the cut is the start of pid 20.
    fn panel(items: i32) -> Vec<Vote> {
        (0..items)
            .flat_map(|t| {
                (0..30).map(move |p| Vote {
                    tid: Tid(t),
                    pid: Pid(p),
                    created: i64::from(1 + 1000 * p + t),
                    choice: match (t + p * 3 + (p * t) % 7) % 11 {
                        0..=2 => Pass,
                        3..=6 => Agree,
                        _ => Disagree,
                    },
                })
            })
            .collect()
    }

    #[test]
    fn equations_use_earlier_map_and_skip_late_revisions_and_unseen_vectors()
    -> Result<(), &'static str> {
        let mut v = panel(12);
        // A revised response by an earlier entrant exactly on the boundary
        // must be absent from both the map and the calibration labels.
        let i = 11 * 30 + 19;
        v[i].created = 20_001;
        let mut without = v.clone();
        without.remove(i);
        let beta = calibrate(&v);
        assert!(beta.iter().all(Option::is_some));
        assert_eq!(beta, calibrate(&without));

        // A held-out person sees a new comment. The prior for it must
        // come from training alone. No latent direction is available.
        v.push(Vote {
            tid: Tid(1000),
            pid: Pid(20),
            choice: Pass,
            created: 20_800,
        });
        let [pass, _] = examples(&v).ok_or("missing examples")?;
        let train: Vec<_> = v.iter().filter(|r| r.created < 20_001).collect();
        let n = train.len();
        let k = train.iter().filter(|x| x.choice == Pass).count();
        let x = pass.data[12].x;
        let prior_odds = (k + 1) as f64 / (n - k + 1) as f64;
        assert!((x[1] - prior_odds.ln()).abs() < 1e-12);
        assert_eq!(x[4], 0.);
        Ok(())
    }

    #[test]
    fn same_time_labels_share_strict_history_and_later_passes_count_only_toward_depth()
    -> Result<(), &'static str> {
        let mut v = panel(12);
        v[20].choice = Pass;
        v[30 + 20].choice = Pass;
        v[30 + 20].created = v[20].created;
        v[60 + 20].choice = Agree;
        let [pass, side] = examples(&v).ok_or("missing examples")?;
        assert_eq!(pass.data[0].x[2..], [0.; 3]);
        assert_eq!(pass.data[1].x[2..], [0.; 3]);
        assert!((side.data[0].x[2] - 3f64.ln()).abs() < 1e-12);
        assert_eq!(side.data[0].x[3..], [0.; 2]);
        v[20].choice = Disagree;
        let [alt, _] = examples(&v).ok_or("missing examples")?;
        assert_eq!(pass.data[1].x, alt.data[1].x);
        assert_ne!(pass.data[2].x[3], alt.data[2].x[3]);
        Ok(())
    }

    #[test]
    fn timestamp_ties_stay_together_at_split_and_person_history_is_bounded()
    -> Result<(), &'static str> {
        let mut v = panel(40);
        v[20].created = v[19].created;
        let [pass, _] = examples(&v).ok_or("missing examples")?;
        assert_eq!(pass.people, 11);
        assert_eq!(pass.data.len(), 11 * 21);
        assert!(pass.data.iter().all(|e| e.x[2] <= 21f64.ln() + 1e-12));
        let b = calibrate(&v);
        assert!(b.iter().all(Option::is_some));
        for vote in &mut v {
            if vote.pid.0 >= 19 && vote.tid.0 >= 21 {
                vote.choice = Agree;
            }
        }
        assert_eq!(calibrate(&v), b);
        Ok(())
    }

    #[test]
    fn support_is_per_task_and_invalid_panels_fail_closed() {
        let mut v = panel(18);
        assert_eq!(calibrate(&[]), [None; 2]);
        assert_eq!(calibrate(&panel(5)), [None; 2]);
        v.swap(0, 1);
        assert_eq!(calibrate(&v), [None; 2]);
        v.swap(0, 1);
        for vote in &mut v {
            if vote.choice == Pass {
                vote.choice = Agree;
            }
        }
        let [pass, side] = calibrate(&v);
        assert!(pass.is_none() && side.is_some());
        for vote in &mut v {
            vote.created = 1;
        }
        assert_eq!(calibrate(&v), [None; 2]);
    }

    #[test]
    fn fixed_arithmetic_agrees_with_platform_reference() {
        for i in -1000..=1000 {
            let z = f64::from(i) / 22.;
            assert!((logistic(z) - 1. / (1. + (-z).exp())).abs() < 1e-14);
            let p = (z / 4.).exp();
            assert!((log(p) - p.ln()).abs() < 1e-13);
        }
    }

    #[test]
    fn independent_gradient_vanishes_without_intercept_penalty() -> Result<(), &'static str> {
        let v = panel(17);
        let fitted = calibrate(&v);
        let repeat = calibrate(&v);
        for (k, task) in examples(&v).ok_or("missing examples")?.iter().enumerate() {
            let beta = fitted[k].ok_or("unsupported task")?;
            assert_eq!(
                beta.map(f64::to_bits),
                repeat[k].ok_or("missing repeat")?.map(f64::to_bits)
            );
            let mut g = beta;
            g[0] = 0.;
            for e in &task.data {
                let p = 1. / (1. + (-dot(&beta, &e.x)).exp());
                for (a, x) in g.iter_mut().zip(e.x) {
                    *a += (p - f64::from(e.positive)) * x;
                }
            }
            assert!(g.iter().all(|v| v.abs() < 1e-8 * task.data.len() as f64));
        }
        Ok(())
    }

    /// Release-only sizing exercise for the two numerical stages together.
    /// The timer excludes generation, filtering and packing.
    #[test]
    #[ignore = "million-response scale check"]
    fn sparse_calibration_and_fit_at_admission_limits() -> Result<(), &'static str> {
        let mut ballots: Vec<_> = (0..MAX_VOTES)
            .map(|i| {
                let t = i * MAX_ROWS / MAX_VOTES;
                let p = i % MAX_PEOPLE;
                let choice = match ((t + 7) * (p + 11) + i) % 13 {
                    0..=1 => Pass,
                    2..=6 => Disagree,
                    _ => Agree,
                };
                Vote {
                    tid: Tid(t as i32),
                    pid: Pid(p as i32),
                    choice,
                    created: 1 + (p * MAX_ROWS + t) as i64,
                }
            })
            .collect();
        ballots.sort_unstable_by_key(|v| (v.tid, v.pid));
        let started = std::time::Instant::now();
        let corrections = calibrate(&ballots);
        let elapsed = started.elapsed();
        assert!(corrections.iter().all(Option::is_some));
        let result = fit(&ballots)?;
        eprintln!(
            "Calibration took {elapsed:?}, calibration and fitting together took {:?}",
            started.elapsed()
        );
        assert_eq!(result.rows.len(), MAX_ROWS);
        Ok(())
    }
}
