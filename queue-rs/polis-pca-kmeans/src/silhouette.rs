//! The silhouette that scores each group clustering of the base clusters.
//!
//! The same quantity as the Python engine's
//! (`calculate_silhouette_sklearn` in
//! `delphi/polismath/pca_kmeans_rep/clusters.py`, which calls
//! scikit-learn's `silhouette_score`): unweighted, each base cluster counts
//! once; 0.0 when there are at most one or at least as many labels as base
//! clusters. Computed here in one written order instead of scikit-learn's:
//!
//! - the distance between two base centres is
//!   `sqrt((+0.0 + (x_i0 − x_j0)²) + (x_i1 − x_j1)²)` (scikit-learn uses
//!   `(−2·(x·y) + ‖x‖²) + ‖y‖²` through BLAS, clamped at 0, diagonal 0);
//! - for each base cluster, the sum of its distances to each label's base
//!   clusters, in base-id order, from +0.0 (as scikit-learn's `bincount`);
//! - `a` = own-label sum / (size − 1), `b` = the smallest other-label
//!   mean, `s = (b − a) / max(a, b)`, and 0 where that is not a number (a
//!   singleton label, or `a = b = 0`), as scikit-learn's `nan_to_num`;
//! - the score is the sum of the `s` in base-id order from +0.0, divided by
//!   the count (scikit-learn's `np.mean` sums pairwise).

use std::collections::BTreeMap;

use crate::kmeans::{ClusterId, GroupCluster, Point};

/// The label of each base cluster (in the given order): the index, in the
/// id-sorted group clustering, of the group that holds it; a base cluster in
/// no group gets a fresh label, counting up from the number of groups.
pub fn labels_from_clusters(base_ids: &[ClusterId], groups: &[GroupCluster]) -> Vec<usize> {
    let mut label_of: BTreeMap<ClusterId, usize> = BTreeMap::new();
    for (label, g) in groups.iter().enumerate() {
        for m in &g.members {
            label_of.insert(*m, label);
        }
    }
    let mut next = groups.len();
    base_ids
        .iter()
        .map(|id| match label_of.get(id) {
            Some(&l) => l,
            None => {
                next += 1;
                next - 1
            }
        })
        .collect()
}

/// The distance between two centres, coordinate by coordinate. A square is
/// never −0.0, so the +0.0 start changes no bit and is left out.
fn pair_distance(a: &Point, b: &Point) -> f64 {
    let d0 = a[0] - b[0];
    let d1 = a[1] - b[1];
    let s0 = d0 * d0;
    let s1 = d1 * d1;
    (s0 + s1).sqrt()
}

/// Each point's silhouette value, in the given order (0.0 everywhere when
/// the score itself is defined as 0.0).
pub fn silhouette_samples(points: &[Point], labels: &[usize]) -> Vec<f64> {
    let n = points.len().min(labels.len());
    let mut size: BTreeMap<usize, usize> = BTreeMap::new();
    for &l in &labels[..n] {
        *size.entry(l).or_insert(0) += 1;
    }
    if size.len() <= 1 || size.len() >= n {
        return vec![0.0; n];
    }
    // Dense label positions, so the per-label sums are a plain array.
    let slot: BTreeMap<usize, usize> = size.keys().enumerate().map(|(i, &l)| (l, i)).collect();
    let counts: Vec<f64> = size.values().map(|&c| c as f64).collect();
    let label_slot: Vec<usize> = labels[..n]
        .iter()
        .map(|l| slot.get(l).copied().unwrap_or(0))
        .collect();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut sums = vec![0.0_f64; counts.len()];
        for j in 0..n {
            sums[label_slot[j]] += pair_distance(&points[i], &points[j]);
        }
        let own = label_slot[i];
        let a = sums[own] / (counts[own] - 1.0);
        let mut b = f64::INFINITY;
        for (s, (&sum, &count)) in sums.iter().zip(counts.iter()).enumerate() {
            if s != own {
                let mean = sum / count;
                if mean < b {
                    b = mean;
                }
            }
        }
        let denominator = if a > b { a } else { b };
        let value = (b - a) / denominator;
        out.push(if value.is_nan() { 0.0 } else { value });
    }
    out
}

/// The silhouette score: the mean of [`silhouette_samples`], summed in
/// order from +0.0 and divided by the count; 0.0 when there are at most one
/// or at least as many labels as points.
pub fn silhouette(points: &[Point], labels: &[usize]) -> f64 {
    let samples = silhouette_samples(points, labels);
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for s in &samples {
        sum += *s;
    }
    sum / samples.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kmeans::Cluster;

    /// The score is the written order and no other: each step is done here
    /// by hand on four points in two labels, and the bits must agree.
    #[test]
    fn silhouette_order_is_the_written_order() {
        let p: [Point; 4] = [[0.1, 0.2], [0.4, -0.3], [3.0, 3.3], [2.7, 3.9]];
        let labels = [0, 0, 1, 1];
        let d = |i: usize, j: usize| {
            let d0 = p[i][0] - p[j][0];
            let d1 = p[i][1] - p[j][1];
            let s0 = d0 * d0;
            (s0 + d1 * d1).sqrt()
        };
        let mut expected = Vec::new();
        for i in 0..4 {
            let own = labels[i];
            let (mut s_own, mut s_other) = (0.0_f64, 0.0_f64);
            for (j, &label) in labels.iter().enumerate() {
                if label == own {
                    s_own += d(i, j);
                } else {
                    s_other += d(i, j);
                }
            }
            let a = s_own / 1.0;
            let b = s_other / 2.0;
            expected.push((b - a) / if a > b { a } else { b });
        }
        let got = silhouette_samples(&p, &labels);
        for (g, e) in got.iter().zip(expected.iter()) {
            assert_eq!(g.to_bits(), e.to_bits());
        }
        let mean = (((0.0 + expected[0]) + expected[1]) + expected[2]) + expected[3];
        assert_eq!(silhouette(&p, &labels).to_bits(), (mean / 4.0).to_bits());
    }

    #[test]
    fn silhouette_is_zero_when_undefined_and_for_singletons() {
        let p: [Point; 3] = [[0.0, 0.0], [1.0, 0.0], [5.0, 5.0]];
        assert_eq!(silhouette(&p, &[0, 0, 0]), 0.0);
        assert_eq!(silhouette(&p, &[0, 1, 2]), 0.0);
        // The singleton label's sample is 0.
        assert_eq!(silhouette_samples(&p, &[0, 0, 1])[2], 0.0);
    }

    #[test]
    fn labels_follow_the_group_order_and_strays_get_fresh_labels() {
        let groups = vec![
            Cluster {
                id: 3,
                members: vec![10, 12],
                center: [0.0, 0.0],
            },
            Cluster {
                id: 8,
                members: vec![11],
                center: [0.0, 0.0],
            },
        ];
        assert_eq!(
            labels_from_clusters(&[10, 11, 12, 13, 14], &groups),
            vec![0, 1, 0, 2, 3]
        );
    }
}
