//! The smoother that steadies the chosen number of groups between updates.
//!
//! A port of the Python engine's `group_k_smoother_update`
//! (`delphi/polismath/pca_kmeans_rep/group_k_smoother.py`): this update's
//! best k is the highest silhouette, a tie going to the higher k; the
//! chosen k switches to it only once it has been the best for four updates
//! in a row; the first update takes it at once; a carried choice that is no
//! longer among this update's k values falls back to the best.

use std::collections::BTreeMap;

/// The number of updates in a row that must agree before k switches.
pub const GROUP_K_BUFFER: u32 = 4;

/// The smoother's carried integers. The default is the first update's
/// state: nothing chosen yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SmootherState {
    /// The previous update's best k.
    pub last_k: Option<usize>,
    /// How many updates in a row the best k has been `last_k`.
    pub last_k_count: u32,
    /// The k chosen at the previous update.
    pub smoothed_k: Option<usize>,
}

/// The best k: scanning k ascending, a score at least the best so far
/// replaces it, so a tie goes to the higher k (a NaN score never replaces a
/// number, and nothing replaces a NaN first score).
pub fn best_k(silhouettes: &BTreeMap<usize, f64>) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (&k, &score) in silhouettes {
        let replace = match best {
            None => true,
            Some((_, b)) => score >= b,
        };
        if replace {
            best = Some((k, score));
        }
    }
    best.map(|(k, _)| k)
}

/// Advance the smoother by one update: the new state and the chosen k, or
/// None when there are no silhouettes.
pub fn advance(
    previous: &SmootherState,
    silhouettes: &BTreeMap<usize, f64>,
) -> Option<(SmootherState, usize)> {
    let this_k = best_k(silhouettes)?;
    let same = previous.last_k == Some(this_k);
    let count = if same { previous.last_k_count + 1 } else { 1 };
    let mut smoothed = if count >= GROUP_K_BUFFER {
        this_k
    } else {
        previous.smoothed_k.unwrap_or(this_k)
    };
    if !silhouettes.contains_key(&smoothed) {
        smoothed = this_k;
    }
    Some((
        SmootherState {
            last_k: Some(this_k),
            last_k_count: count,
            smoothed_k: Some(smoothed),
        },
        smoothed,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scores(v: &[(usize, f64)]) -> BTreeMap<usize, f64> {
        v.iter().copied().collect()
    }

    #[test]
    fn smoother_switches_after_four_agreeing_updates() {
        let two = scores(&[(2, 0.6), (3, 0.4)]);
        let three = scores(&[(2, 0.4), (3, 0.6)]);
        let (mut state, k) = advance(&SmootherState::default(), &two).unwrap_or_default();
        assert_eq!(k, 2, "the first update takes its best k at once");
        for update in 1..=3 {
            let (s, k) = advance(&state, &three).unwrap_or_default();
            assert_eq!(k, 2, "update {update} of 3 still chooses 2");
            assert_eq!(s.last_k_count, update);
            state = s;
        }
        let (s, k) = advance(&state, &three).unwrap_or_default();
        assert_eq!(
            (k, s.last_k_count),
            (3, 4),
            "the fourth agreeing update switches"
        );
        // A different best resets the count without switching.
        let (s, k) = advance(&s, &two).unwrap_or_default();
        assert_eq!((k, s.last_k, s.last_k_count), (3, Some(2), 1));
        // A carried choice no longer tried falls back to the best.
        let only_two = scores(&[(2, 0.1)]);
        let (_, k) = advance(&s, &only_two).unwrap_or_default();
        assert_eq!(k, 2);
        let carried = SmootherState {
            last_k: Some(2),
            last_k_count: 1,
            smoothed_k: Some(5),
        };
        assert_eq!(advance(&carried, &two).map(|(_, k)| k), Some(2));
        assert_eq!(advance(&carried, &BTreeMap::new()), None);
    }

    #[test]
    fn smoother_higher_k_wins_ties() {
        assert_eq!(best_k(&scores(&[(2, 0.5), (3, 0.5), (4, 0.2)])), Some(3));
        assert_eq!(best_k(&scores(&[(2, 0.5), (3, 0.4), (4, 0.5)])), Some(4));
        assert_eq!(best_k(&scores(&[(2, 0.5), (3, f64::NAN)])), Some(2));
        assert_eq!(best_k(&BTreeMap::new()), None);
    }
}
