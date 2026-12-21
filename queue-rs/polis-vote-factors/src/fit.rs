//! Two separate fits on observed cells. A pass is an observation about
//! passing, with no observation about agreement. An absent cell contributes
//! to neither fit. Only the spectral initialization treats missing residuals
//! as zero. All reductions have fixed order and only use +, -, *, /, sqrt.
//!
//! Inputs are already filtered to the captured scope and reduced to one
//! typed vote per pair. Work space is linear in the number of observations,
//! people, and comments. No participant vector leaves this module.

use polis_pca_kmeans::{Vote, VoteChoice};

pub const MAX_ROWS: usize = 4096;
pub const MAX_PEOPLE: usize = 100_000;
pub const MAX_VOTES: usize = 1_000_000;

const RANK: usize = 8;
const RIDGE: f64 = 3.0;
type Vector = [f64; RANK];

pub struct Fit {
    /// Sorted by ascending comment ID, one row per observed comment.
    pub rows: Vec<Row>,
    /// Comment IDs at the midpoints of 32 equal-frequency intervals.
    /// A frequent comment can occur more than once.
    pub probes: [i32; 32],
}

pub struct Row {
    pub tid: i32,
    /// P(pass), P(agree | non-pass).
    pub rates: [f64; 2],
    /// Comment loadings for pass and conditional agreement, respectively.
    pub vectors: [[f64; RANK]; 2],
}

/// Local admission bounds are checked before allocating the numerical
/// buffers. The caller separately bounds the source read before reduction.
pub fn fit(votes: &[Vote]) -> Result<Fit, &'static str> {
    if votes.is_empty() || votes.len() > MAX_VOTES {
        return Err("vote count outside fitting limits");
    }
    if votes.iter().any(|v| v.pid.0 < 0 || v.tid.0 < 0)
        || votes
            .windows(2)
            .any(|p| (p[0].tid, p[0].pid) >= (p[1].tid, p[1].pid))
    {
        return Err("expected distinct nonnegative pairs in statement, participant order");
    }
    let groups = || votes.chunk_by(|a, b| a.tid == b.tid);
    if groups().count() > MAX_ROWS {
        return Err("too many statements");
    }
    let mut ids: Vec<_> = votes.iter().map(|v| v.pid).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > MAX_PEOPLE {
        return Err("too many participants");
    }

    // The first tid whose cumulative mass reaches (2k+1)/64. Use the
    // sorted input directly so an exact boundary always goes to the left.
    let probes = std::array::from_fn(|k| votes[((2 * k + 1) * votes.len() - 1) / 64].tid.0);
    let mut rows: Vec<_> = groups()
        .map(|g| Row {
            tid: g[0].tid.0,
            rates: [0.; 2],
            vectors: [[0.; RANK]; 2],
        })
        .collect();
    for (task, positive) in [VoteChoice::Pass, VoteChoice::Agree]
        .into_iter()
        .enumerate()
    {
        let included = |v: &Vote| task == 0 || v.choice != VoteChoice::Pass;
        let totals = |g: &[Vote]| {
            let hits = g.iter().filter(|v| v.choice == positive).count();
            let seen = g.iter().filter(|v| included(v)).count();
            (hits as f64, seen as f64)
        };
        let (hits, seen) = totals(votes);
        let mean = (hits + 1.) / (seen + 2.);
        let mut samples = Vec::with_capacity(seen as usize);
        for (item, group) in groups().enumerate() {
            let (hits, seen) = totals(group);
            let rate = (hits + 4. * mean) / (seen + 4.);
            rows[item].rates[task] = rate;
            for vote in group.iter().filter(|v| included(v)) {
                let person = ids
                    .binary_search(&vote.pid)
                    .map_err(|_| "missing participant")?;
                samples.push(Sample {
                    person,
                    item,
                    residual: f64::from(vote.choice == positive) - rate,
                });
            }
        }
        if !samples.is_empty() {
            let loadings = als(&samples, ids.len(), rows.len(), 108 + task as u64)?;
            for (row, loading) in rows.iter_mut().zip(loadings) {
                if loading.iter().any(|x| !x.is_finite() || x.abs() > 64.) {
                    return Err("statement loading outside model limits");
                }
                row.vectors[task] = loading;
            }
        }
    }
    Ok(Fit { rows, probes })
}

struct Sample {
    person: usize,
    item: usize,
    residual: f64,
}

/// Fit each side conditional on the other, six alternating ridge sweeps.
/// The two paired orders keep every solve linear in its own observations.
/// Even at the participant limit only one normal matrix is needed at a time.
fn als(
    samples: &[Sample],
    people: usize,
    items: usize,
    seed: u64,
) -> Result<Vec<Vector>, &'static str> {
    let mut v = initialize(samples, people, items, seed);
    let mut u = vec![[0.; RANK]; people];
    let mut by_person: Vec<_> = samples.iter().collect();
    by_person.sort_unstable_by_key(|x| (x.person, x.item));
    for _ in 0..6 {
        for g in by_person.chunk_by(|a, b| a.person == b.person) {
            u[g[0].person] = ridge(g.iter().map(|x| (&v[x.item], x.residual)))?;
        }
        for g in samples.chunk_by(|a, b| a.item == b.item) {
            v[g[0].item] = ridge(g.iter().map(|x| (&u[x.person], x.residual)))?;
        }
    }
    Ok(v)
}

/// Deterministic block power iteration on the sparse residual matrix X.
/// SplitMix64 supplies the initial directions in comment order. Five
/// products X' (X V), with reorthogonalization, approximate the leading
/// right singular subspace. Equivalent rotations of its axes yield the
/// same fitted inner products up to roundoff.
fn initialize(samples: &[Sample], people: usize, items: usize, mut seed: u64) -> Vec<Vector> {
    let mut v = vec![[0.; RANK]; items];
    for entry in v.iter_mut().flatten() {
        seed = seed.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        *entry = (((z ^ (z >> 31)) >> 11) as f64) / ((1u64 << 52) as f64) - 1.;
    }
    let mut u = vec![[0.; RANK]; people];
    for _ in 0..5 {
        u.fill([0.; RANK]);
        for x in samples {
            for (out, value) in u[x.person].iter_mut().zip(&v[x.item]) {
                *out += x.residual * value;
            }
        }
        v.fill([0.; RANK]);
        for x in samples {
            for (out, value) in v[x.item].iter_mut().zip(&u[x.person]) {
                *out += x.residual * value;
            }
        }
        // Twice modified Gram-Schmidt. A zero or redundant direction
        // stays zero, including on problems with fewer than eight axes.
        for k in 0..RANK {
            let original = v.iter().map(|row| row[k] * row[k]).sum::<f64>();
            for _ in 0..2 {
                for j in 0..k {
                    let p = v.iter().map(|row| row[j] * row[k]).sum::<f64>();
                    for row in &mut v {
                        row[k] -= p * row[j];
                    }
                }
            }
            let norm2 = v.iter().map(|row| row[k] * row[k]).sum::<f64>();
            let scale = if norm2 > 1e-24 * original {
                1. / norm2.sqrt()
            } else {
                0.
            };
            for row in &mut v {
                row[k] *= scale;
            }
        }
    }
    for x in v.iter_mut().flatten() {
        *x *= 2.;
    }
    v
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

/// Solve (X' X + 3 I) z = X' r. The lower triangle is factored in place
/// by Cholesky. The diagonal penalty makes each system positive definite.
fn ridge<'a>(samples: impl Iterator<Item = (&'a Vector, f64)>) -> Result<Vector, &'static str> {
    let mut a = [[0.; RANK]; RANK];
    let mut b = [0.; RANK];
    for (x, r) in samples {
        for (i, &xi) in x.iter().enumerate() {
            b[i] += xi * r;
            for (cell, xj) in a[i][..=i].iter_mut().zip(x) {
                *cell += xi * xj;
            }
        }
    }
    for i in 0..RANK {
        a[i][i] += RIDGE;
        for j in 0..=i {
            let remainder = a[i][j] - dot(&a[i][..j], &a[j][..j]);
            a[i][j] = if i == j {
                if !remainder.is_finite() || remainder <= 0. {
                    return Err("invalid ridge system");
                }
                remainder.sqrt()
            } else {
                remainder / a[j][j]
            };
        }
        b[i] = (b[i] - dot(&a[i][..i], &b[..i])) / a[i][i];
    }
    for i in (0..RANK).rev() {
        b[i] /= a[i][i];
        let value = b[i];
        for (x, l) in b[..i].iter_mut().zip(&a[i]) {
            *x -= value * l;
        }
    }
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::{
        Pid, Tid,
        VoteChoice::{Agree, Disagree, Pass},
    };

    fn vote(tid: i32, pid: i32, choice: VoteChoice) -> Vote {
        Vote {
            tid: Tid(tid),
            pid: Pid(pid),
            choice,
            created: 1,
        }
    }

    #[test]
    fn typed_rates_ignore_missing_and_do_not_count_pass_as_disagreement() -> Result<(), &'static str>
    {
        let result = fit(&[
            vote(4, 0, Agree),
            vote(4, 1, Agree),
            vote(4, 2, Pass),
            vote(19, 0, Disagree),
            vote(19, 2, Pass),
            vote(i32::MAX, i32::MAX, Pass),
        ])?;
        // Six observed votes, three passes, two out of three decisions agree.
        // With Laplace smoothing the global rates are 1/2 and 3/5.
        assert_eq!(result.rows.len(), 3);
        assert_eq!(result.rows[0].rates, [3. / 7., (2. + 4. * 0.6) / 6.]);
        assert_eq!(result.rows[1].rates, [0.5, 4. * 0.6 / 5.]);
        assert_eq!(result.rows[2].rates, [0.6, 0.6]);
        assert_eq!(result.rows[2].vectors[1], [0.; RANK]);
        assert_eq!(result.probes[..16], [4; 16]);
        assert_eq!(result.probes[31], i32::MAX);
        Ok(())
    }

    #[test]
    fn all_passes_give_neutral_conditional_agreement_and_exact_probe_boundaries()
    -> Result<(), &'static str> {
        let ballots: Vec<_> = (0..64).map(|t| vote(10 * t, 0, Pass)).collect();
        let result = fit(&ballots)?;
        for (k, &tid) in result.probes.iter().enumerate() {
            assert_eq!(tid, 20 * k as i32);
        }
        for row in result.rows {
            assert_eq!(row.rates[1], 0.5);
            assert_eq!(row.vectors[1], [0.; RANK]);
            assert!(row.rates[0] > 0.9 && row.rates[0] < 1.);
        }
        Ok(())
    }

    #[test]
    fn ridge_solution_satisfies_every_normal_equation() -> Result<(), &'static str> {
        let samples: Vec<(Vector, f64)> = (0..16)
            .map(|i| {
                (
                    std::array::from_fn(|j| ((i * 17 + j * 11) % 13) as f64 / 13.),
                    ((i * 5) % 7) as f64 / 7. - 0.5,
                )
            })
            .collect();
        let z = ridge(samples.iter().map(|(x, y)| (x, *y)))?;
        for k in 0..RANK {
            let residual = samples
                .iter()
                .map(|(x, y)| (dot(x, &z) - y) * x[k])
                .sum::<f64>();
            assert!((residual + 3. * z[k]).abs() < 1e-12);
        }
        Ok(())
    }

    #[test]
    fn balanced_opposition_matches_the_scalar_six_sweep_solution() -> Result<(), &'static str> {
        let ballots: Vec<_> = (0..20)
            .flat_map(|t| {
                (0..20).map(move |p| vote(t, p, if (p + t) % 2 == 0 { Agree } else { Disagree }))
            })
            .collect();
        let result = fit(&ballots)?;
        // X = (1/2) * [+1,-1,...]' [+1,-1,...] has singular value 10.
        // The unique nonzero axis begins with norm 2. Check all inner
        // products so the reference is independent of its direction.
        let mut norm = 2.;
        for _ in 0..12 {
            norm = 10. * norm / (norm * norm + 3.);
        }
        for a in &result.rows {
            for b in &result.rows {
                let value = dot(&a.vectors[1], &b.vectors[1]);
                let reference = if (a.tid + b.tid) % 2 == 0 { 1. } else { -1. } * norm * norm / 20.;
                assert!((value - reference).abs() < 1e-11);
            }
        }
        Ok(())
    }

    #[test]
    fn both_tasks_repeat_bit_for_bit_with_irregular_coverage() -> Result<(), &'static str> {
        let ballots: Vec<_> = (0..30)
            .flat_map(|t| {
                (0..40).filter_map(move |p| {
                    let answer = match ((p + 11) * (t + 13)) % 17 {
                        0..=3 => Pass,
                        4..=7 => Disagree,
                        8..=11 => Agree,
                        _ => return None,
                    };
                    Some(vote(t, p, answer))
                })
            })
            .collect();
        let a = fit(&ballots)?;
        let b = fit(&ballots)?;
        assert_eq!(a.probes, b.probes);
        for task in 0..2 {
            for (x, y) in a.rows.iter().zip(&b.rows) {
                assert_eq!(x.tid, y.tid);
                assert_eq!(x.rates[task].to_bits(), y.rates[task].to_bits());
                assert_eq!(
                    x.vectors[task].map(f64::to_bits),
                    y.vectors[task].map(f64::to_bits)
                );
            }
            assert!(
                a.rows
                    .iter()
                    .any(|r| dot(&r.vectors[task], &r.vectors[task]) > 1e-6)
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_or_oversized_input_is_refused() {
        assert!(fit(&[]).is_err());
        assert!(fit(&[vote(i32::MIN, 0, Agree)]).is_err());
        assert!(fit(&[vote(2, i32::MIN, Pass)]).is_err());
        assert!(fit(&[vote(1, 1, Agree), vote(1, 1, Disagree)]).is_err());
        assert!(fit(&[vote(2, 0, Agree), vote(1, 0, Agree)]).is_err());
        assert!(fit(&[vote(1, 2, Pass), vote(1, 1, Agree)]).is_err());
        let mut too_many: Vec<_> = (0..=MAX_ROWS).map(|t| vote(t as i32, 0, Agree)).collect();
        assert!(matches!(fit(&too_many), Err("too many statements")));
        too_many = (0..=MAX_PEOPLE).map(|p| vote(0, p as i32, Agree)).collect();
        assert!(matches!(fit(&too_many), Err("too many participants")));
        too_many.resize(MAX_VOTES + 1, vote(0, 0, Pass));
        assert!(matches!(
            fit(&too_many),
            Err("vote count outside fitting limits")
        ));
    }

    /// Opt-in sizing check. Measures fitting only on a generated panel
    /// with ten responses per person, touching all three admission limits.
    /// Run as a release test with --ignored --nocapture.
    #[test]
    #[ignore = "million-response scale check"]
    fn sparse_fit_at_admission_limits() -> Result<(), &'static str> {
        let mut ballots: Vec<_> = (0..MAX_VOTES)
            .map(|i| {
                let tid = i * MAX_ROWS / MAX_VOTES;
                let pid = i % MAX_PEOPLE;
                let answer = match ((tid + 7) * (pid + 11) + i) % 13 {
                    0..=1 => Pass,
                    2..=6 => Disagree,
                    _ => Agree,
                };
                vote(tid as i32, pid as i32, answer)
            })
            .collect();
        ballots.sort_unstable_by_key(|v| (v.tid, v.pid));
        let started = std::time::Instant::now();
        let result = fit(&ballots)?;
        eprintln!(
            "Training on {} sparse responses took {:?}",
            ballots.len(),
            started.elapsed()
        );
        assert_eq!(result.rows.len(), MAX_ROWS);
        Ok(())
    }
}
