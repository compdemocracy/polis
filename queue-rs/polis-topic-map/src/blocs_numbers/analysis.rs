use super::*;
use numerics::{
    Matrix, Pca, Random, Regression, TwoDimensional, correlation, dot, leading_eigenvector, mean,
    null_world, stats,
};

pub(super) struct Geometry {
    pub similarity: Vec<f64>,
    pub cutoff: f64,
    pub m: usize,
}
impl Geometry {
    pub fn new(statements: &[&Statement]) -> Self {
        let m = statements.len();
        let normalized: Vec<Vec<f64>> = statements
            .iter()
            .map(|s| {
                let norm = dot(&s.embedding, &s.embedding).sqrt();
                s.embedding.iter().map(|x| x / norm).collect()
            })
            .collect();
        let mut similarity = vec![0.0; m * m];
        let mut pairs = Vec::with_capacity(m * (m.saturating_sub(1)) / 2);
        for a in 0..m {
            similarity[a * m + a] = 1.0;
            for b in 0..a {
                let c = dot(&normalized[a], &normalized[b]).clamp(-1.0, 1.0);
                similarity[a * m + b] = c;
                similarity[b * m + a] = c;
                pairs.push(c);
            }
        }
        pairs.sort_by(f64::total_cmp);
        let fraction = (8.0 / m.max(1) as f64).clamp(0.01, 0.05);
        let index = (pairs.len().saturating_sub(1) as f64) * (1.0 - fraction);
        let lo = index.floor() as usize;
        let hi = index.ceil() as usize;
        let cutoff = if pairs.is_empty() {
            1.0
        } else {
            pairs[lo] + (pairs[hi] - pairs[lo]) * (index - lo as f64)
        };
        Self {
            similarity,
            cutoff,
            m,
        }
    }
    pub fn cosine(&self, a: usize, b: usize) -> f64 {
        self.similarity[a * self.m + b]
    }
    pub fn neighbours(&self, seed: usize, split: &[bool]) -> Vec<usize> {
        let mut order: Vec<_> = (0..self.m)
            .filter(|&j| j != seed && split[j] && self.cosine(seed, j) >= self.cutoff)
            .collect();
        order.sort_by(|&a, &b| {
            self.cosine(seed, b)
                .total_cmp(&self.cosine(seed, a))
                .then(a.cmp(&b))
        });
        let mut selected = vec![seed];
        for j in order {
            if selected.len() >= RULE.maximum_set {
                break;
            }
            if selected
                .iter()
                .all(|&k| self.cosine(j, k) < RULE.near_copy_cosine)
            {
                selected.push(j);
            }
        }
        selected.sort_unstable();
        selected
    }
    pub fn candidate(
        &self,
        seed: usize,
        split: &[bool],
        allowed: Option<&BTreeSet<usize>>,
    ) -> Vec<usize> {
        if let Some(allowed) = allowed {
            if !allowed.contains(&seed) {
                return Vec::new();
            }
            let split: Vec<_> = split
                .iter()
                .enumerate()
                .map(|(j, &s)| s && allowed.contains(&j))
                .collect();
            self.neighbours(seed, &split)
        } else {
            self.neighbours(seed, split)
        }
    }
    fn twins(&self, j: usize) -> Vec<usize> {
        (0..self.m)
            .filter(|&k| k == j || self.cosine(j, k) >= RULE.near_copy_cosine)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Signal {
    pub k: usize,
    pub gain: f64,
    pub se: f64,
}
impl Signal {
    fn passes(&self) -> bool {
        self.gain > 2.0 * self.se
    }
}

/// All PCA fits, centring, target regressions and component-grid selection
/// happen inside the outer training half. Each observed target is evaluated
/// once per repeat, outside its inner training fold. Invalid folds invalidate
/// that statement; no failed repeat is silently omitted.
fn signals(v: &Matrix, geometry: &Geometry, seeds: &[usize]) -> BTreeMap<usize, Signal> {
    let grid: Vec<_> = RULE
        .component_grid
        .into_iter()
        .filter(|&k| k <= v.m / 3 && k <= v.n / 4)
        .collect();
    let Some(&max_k) = grid.last() else {
        return BTreeMap::new();
    };
    let mut ks = vec![2];
    ks.extend(&grid);
    let mut errors = vec![vec![vec![0.0; v.n]; ks.len()]; seeds.len()];
    let mut sst = vec![0.0; seeds.len()];
    let mut valid = vec![true; seeds.len()];
    let twins: Vec<_> = seeds.iter().map(|&j| geometry.twins(j)).collect();
    for repeat in 0..RULE.cv_repeats {
        let mut order: Vec<_> = (0..v.n).collect();
        Random(RULE.cv_seed + repeat as u64).shuffle(&mut order);
        let mut fold = vec![0; v.n];
        for (i, &p) in order.iter().enumerate() {
            fold[p] = i % RULE.folds;
        }
        for f in 0..RULE.folds {
            let train_rows: Vec<_> = (0..v.n).filter(|&i| fold[i] != f).collect();
            let test_rows: Vec<_> = (0..v.n).filter(|&i| fold[i] == f).collect();
            let train = v.rows(&train_rows);
            let test = v.rows(&test_rows);
            let pca = Pca::fit(&train, max_k);
            for (s, &j) in seeds.iter().enumerate() {
                if !valid[s] {
                    continue;
                }
                if (0..test.n).all(|i| !test.at(i, j).is_finite()) {
                    valid[s] = false;
                    continue;
                }
                let a = pca.scores(&train, &twins[s]);
                let b = pca.scores(&test, &twins[s]);
                let mu = stats(&train, j).1;
                for (i, &p) in test_rows.iter().enumerate() {
                    if v.at(p, j).is_finite() {
                        sst[s] += (test.at(i, j) - mu).powi(2);
                    }
                }
                for (g, &k) in ks.iter().enumerate() {
                    let Some(reg) = Regression::fit(&a, &train, j, k) else {
                        valid[s] = false;
                        break;
                    };
                    for (i, &p) in test_rows.iter().enumerate() {
                        let y = v.at(p, j);
                        if y.is_finite() {
                            errors[s][g][p] += (y - reg.predict(&b[i])).powi(2);
                        }
                    }
                }
            }
        }
    }
    // One grid choice over all usable seed statements, learned solely from
    // training people. Smaller component count wins an exact error tie.
    let best = (1..ks.len())
        .min_by(|&a, &b| {
            let total = |g: usize| {
                (0..seeds.len())
                    .filter(|&s| valid[s])
                    .map(|s| errors[s][g].iter().sum::<f64>())
                    .sum::<f64>()
            };
            total(a).total_cmp(&total(b)).then(a.cmp(&b))
        })
        .unwrap_or(1);
    let mut out = BTreeMap::new();
    for (s, &j) in seeds.iter().enumerate() {
        if !valid[s] || sst[s] <= 1e-12 {
            continue;
        }
        let dif: Vec<_> = (0..v.n)
            .filter(|&i| v.at(i, j).is_finite())
            .map(|i| (errors[s][0][i] - errors[s][best][i]) / RULE.cv_repeats as f64)
            .collect();
        let average = mean(&dif);
        let denominator = sst[s] / RULE.cv_repeats as f64;
        let gain = dif.iter().sum::<f64>() / denominator;
        let se = dif
            .iter()
            .map(|x| (x - average).powi(2))
            .sum::<f64>()
            .sqrt()
            / denominator;
        if gain.is_finite() && se.is_finite() {
            out.insert(
                j,
                Signal {
                    k: ks[best],
                    gain,
                    se,
                },
            );
        }
    }
    out
}

pub(super) fn split_statements(v: &Matrix) -> Vec<bool> {
    (0..v.m)
        .map(|j| {
            let (n, _, variance) = stats(v, j);
            n >= RULE.minimum_observed && variance >= RULE.minimum_variance
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Core {
    pub columns: Vec<usize>,
    pub orientations: Vec<VoteChoice>,
    pub minimum: f64,
}
impl Core {
    pub fn fit(residual: &Matrix, neighbours: &[usize]) -> Self {
        let mut columns = neighbours.to_vec();
        loop {
            let m = columns.len();
            let mut cm = vec![0.0; m * m];
            for a in 0..m {
                cm[a * m + a] = 1.0;
                for b in 0..a {
                    let c = correlation(residual, columns[a], columns[b]);
                    cm[a * m + b] = c;
                    cm[b * m + a] = c;
                }
            }
            let eigen = leading_eigenvector(cm.clone(), m);
            let orientations: Vec<_> = eigen
                .iter()
                .map(|&x| {
                    if x < 0.0 {
                        VoteChoice::Disagree
                    } else {
                        VoteChoice::Agree
                    }
                })
                .collect();
            let signed: Vec<_> = (0..m)
                .map(|a| {
                    (0..m)
                        .filter(|&b| b != a)
                        .map(|b| {
                            cm[a * m + b]
                                * orientations[a].semantic_value()
                                * orientations[b].semantic_value()
                        })
                        .sum::<f64>()
                        / m.saturating_sub(1).max(1) as f64
                })
                .collect();
            let worst = (0..m)
                .min_by(|&a, &b| {
                    signed[a]
                        .total_cmp(&signed[b])
                        .then(columns[a].cmp(&columns[b]))
                })
                .unwrap_or(0);
            if m <= RULE.minimum_core || signed[worst] >= RULE.minimum_signed_correlation {
                return Self {
                    columns,
                    orientations,
                    minimum: signed[worst],
                };
            }
            columns.remove(worst);
        }
    }
    pub fn orient_heading(&mut self, geometry: &Geometry) -> usize {
        let heading = *self
            .columns
            .iter()
            .max_by(|&&a, &&b| {
                let centrality = |j| {
                    self.columns
                        .iter()
                        .map(|&k| geometry.cosine(j, k))
                        .sum::<f64>()
                };
                centrality(a).total_cmp(&centrality(b)).then(b.cmp(&a))
            })
            .unwrap_or(&0);
        if self
            .columns
            .iter()
            .position(|&j| j == heading)
            .is_some_and(|j| self.orientations[j] == VoteChoice::Disagree)
        {
            for o in &mut self.orientations {
                *o = if *o == VoteChoice::Agree {
                    VoteChoice::Disagree
                } else {
                    VoteChoice::Agree
                };
            }
        }
        heading
    }
    fn sides(&self, v: &Matrix, i: usize) -> (usize, usize) {
        let mut yes = 0;
        let mut no = 0;
        for (&j, &o) in self.columns.iter().zip(&self.orientations) {
            let x = v.at(i, j);
            if x == o.semantic_value() {
                yes += 1;
            } else if x.is_finite() && x != VoteChoice::Pass.semantic_value() {
                no += 1;
            }
        }
        (yes, no)
    }
    pub fn class(&self, v: &Matrix, i: usize) -> Class {
        let (y, n) = self.sides(v, i);
        if y + n < 3 {
            Class::TooFew
        } else if n == 0 {
            Class::ConsistentFor
        } else if y == 0 {
            Class::ConsistentAgainst
        } else {
            Class::Mixed
        }
    }
    pub fn pair_score(&self, v: &Matrix) -> Option<(f64, usize)> {
        let mut sum = 0.0;
        let mut count = 0;
        for i in 0..v.n {
            let (y, n) = self.sides(v, i);
            let t = y + n;
            if t >= 2 {
                sum += (y * y.saturating_sub(1) + n * n.saturating_sub(1)) as f64
                    / (t * (t - 1)) as f64;
                count += 1;
            }
        }
        (count >= RULE.minimum_pair_people).then(|| (sum / count as f64, count))
    }
    pub fn counts(&self, v: &Matrix, rows: impl Iterator<Item = usize>) -> Classes {
        let mut counts = Classes::default();
        for i in rows {
            counts.add(self.class(v, i));
        }
        counts
    }
}

pub(super) struct Validated {
    pub seed: usize,
    pub validation: Vec<Validation>,
    pub excess: f64,
}

pub(super) fn validate(
    v: &Matrix,
    geometry: &Geometry,
    statements: &[&Statement],
    allowed: Option<&BTreeSet<usize>>,
) -> (Vec<Validated>, usize, bool) {
    validate_observed(v, geometry, statements, allowed, |_, _| {})
}

/// Inspect the training boundary without letting an observer affect selection.
pub(super) struct Training {
    pub candidates: BTreeMap<usize, Vec<usize>>,
    pub signals: BTreeMap<usize, Signal>,
    pub cores: BTreeMap<usize, Core>,
}

pub(super) fn validate_observed(
    v: &Matrix,
    geometry: &Geometry,
    statements: &[&Statement],
    allowed: Option<&BTreeSet<usize>>,
    mut observe: impl FnMut(usize, &Training),
) -> (Vec<Validated>, usize, bool) {
    let potential: Vec<_> = (0..v.m)
        .filter(|&j| {
            geometry.candidate(j, &vec![true; v.m], allowed).len() > RULE.minimum_neighbours
        })
        .collect();
    if potential.is_empty() {
        return (Vec::new(), 0, false);
    }
    let mut records: BTreeMap<usize, Vec<Validation>> =
        potential.iter().map(|&j| (j, Vec::new())).collect();
    let mut insufficient = false;
    for repeat in 0..RULE.half_splits {
        let mut order: Vec<_> = (0..v.n).collect();
        Random(RULE.split_seed + repeat as u64).shuffle(&mut order);
        let train = v.rows(&order[..v.n / 2]);
        let test = v.rows(&order[v.n / 2..]);
        let split = split_statements(&train);
        let support_missing: Vec<_> = (0..v.m)
            .map(|j| stats(&train, j).0 < RULE.minimum_observed)
            .collect();
        let support_relaxed: Vec<_> = split
            .iter()
            .zip(&support_missing)
            .map(|(&eligible, &missing)| eligible || missing)
            .collect();
        // Each repeat learns its shared grid from current training data and
        // fixed geometry only. Earlier signal or held-out failures must not
        // remove another seed's errors from that objective.
        let candidates: BTreeMap<_, _> = potential
            .iter()
            .filter(|&&j| split[j])
            .map(|&j| (j, geometry.candidate(j, &split, allowed)))
            .filter(|(_, a)| a.len() > RULE.minimum_neighbours)
            .collect();
        for &j in &potential {
            // Variance failures with enough observations are measured. If
            // absent observations prevent a required neighbourhood, it was
            // not measured, including when the seed itself has full support.
            insufficient |= support_missing[j]
                || (split[j]
                    && !candidates.contains_key(&j)
                    && geometry.candidate(j, &support_relaxed, allowed).len()
                        > RULE.minimum_neighbours);
        }
        if candidates.is_empty() {
            continue;
        }
        let signal = signals(
            &train,
            geometry,
            &candidates.keys().copied().collect::<Vec<_>>(),
        );
        insufficient |= candidates.keys().any(|j| !signal.contains_key(j));
        let fit = TwoDimensional::fit(&train);
        let residual = fit.residuals(&train);
        let fitted = fit.fitted(&test);
        let cores: BTreeMap<_, _> = candidates
            .iter()
            .filter(|(j, _)| signal.get(j).is_some_and(Signal::passes))
            .map(|(&j, a)| (j, Core::fit(&residual, a)))
            .collect();
        let training = Training {
            candidates,
            signals: signal,
            cores,
        };
        observe(repeat, &training);
        let Training {
            candidates,
            signals: signal,
            cores,
        } = training;
        let mut null_scores: BTreeMap<usize, Vec<(f64, usize)>> =
            cores.keys().map(|&j| (j, Vec::new())).collect();
        for world in 0..RULE.null_worlds {
            if cores.is_empty() {
                break;
            }
            let null = null_world(
                &test,
                &fitted,
                RULE.null_seed + (repeat * RULE.null_worlds + world) as u64,
            );
            for (&j, core) in &cores {
                if let Some(score) = core.pair_score(&null)
                    && let Some(values) = null_scores.get_mut(&j)
                {
                    values.push(score);
                }
            }
        }
        for (j, core) in cores {
            let Some((score, count)) = core.pair_score(&test) else {
                insufficient = true;
                continue;
            };
            let ns = &null_scores[&j];
            if ns.len() != RULE.null_worlds {
                insufficient = true;
                continue;
            }
            let Some(s) = signal.get(&j) else {
                continue;
            };
            let record = Validation {
                repeat,
                seed: statements[j].id,
                training_people: train.n,
                held_out_people: test.n,
                selected: candidates[&j].iter().map(|&k| statements[k].id).collect(),
                core: core.columns.iter().map(|&k| statements[k].id).collect(),
                orientations: core.orientations,
                signal_components: s.k,
                signal_gain: s.gain,
                signal_standard_error: s.se,
                pair_people: count,
                pair_agreement: score,
                null_pair_agreement: ns.iter().map(|x| x.0).sum::<f64>() / RULE.null_worlds as f64,
                null_pair_people_minimum: ns.iter().map(|x| x.1).min().unwrap_or(0),
            };
            if let Some(r) = records.get_mut(&j) {
                r.push(record);
            }
        }
    }
    let complete = records
        .values()
        .filter(|r| r.len() == RULE.half_splits)
        .count();
    let passed = records
        .into_iter()
        .filter(|(_, r)| r.len() == RULE.half_splits)
        .filter_map(|(seed, validation)| {
            let excess = validation
                .iter()
                .map(|r| r.pair_agreement - r.null_pair_agreement)
                .sum::<f64>()
                / RULE.half_splits as f64;
            (excess >= RULE.minimum_excess).then_some(Validated {
                seed,
                validation,
                excess,
            })
        })
        .collect();
    (passed, complete, insufficient)
}
