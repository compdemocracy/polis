//! The ordered arithmetic every module of this crate uses.
//!
//! Floating-point addition is not associative: `(a + b) + c` and
//! `a + (b + c)` can differ in the last bits. Libraries such as NumPy and
//! BLAS choose their own order (pairwise sums, blocked and fused products)
//! and that order differs between machines. Here every sum and every dot
//! product is one written chain, in index order, starting from +0.0:
//!
//! ```text
//! sum(x)    = ((((+0.0 + x[0]) + x[1]) + x[2]) + ...)
//! dot(a, b) = ((((+0.0 + a[0]*b[0]) + a[1]*b[1]) + ...)
//! ```
//!
//! Each product is rounded before it is added: there is no fused
//! multiply-add (no `mul_add` here, and `clippy.toml` refuses it in the
//! whole crate), no iterator `sum` or `fold` whose order is the library's,
//! no SIMD and no threads. Rust never fuses or reorders floating-point
//! operations on its own. The tests `ordered_sum_is_one_fixed_order` and
//! `ordered_dot_is_one_fixed_order` fail if this order changes.
//!
//! **Starting from +0.0 and starting from the first term.** The two differ
//! in one case only: when every term is -0.0 (a single -0.0 included), the
//! chain from +0.0 gives +0.0 and a chain seeded with the first term gives
//! -0.0. With any other term present they give the same bits. The Python
//! engine's ordered PCA starts its dot products from +0.0, as here, and
//! seeds the column means with the first row; the PCA does the same
//! (`pca.rs`, step 2), so it matches the engine either way. The fold never
//! writes -0.0 (a pass and a moderated-out cell are +0.0), so the matrix
//! cannot reach the one case where the start matters. The test
//! `ordered_sum_from_plus_zero_differs_only_when_every_term_is_minus_zero`
//! shows it.

/// The sum of `values`, added one at a time in index order from +0.0.
pub fn sum(values: &[f64]) -> f64 {
    let mut total = 0.0_f64;
    for &value in values {
        total += value;
    }
    total
}

/// The dot product of `a` and `b`, in index order from +0.0, each product
/// rounded before it is added.
///
/// # Panics
///
/// When the two slices differ in length: that is a caller's error, and a
/// shorter chain would silently be a different number.
pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len(), "dot of slices of different lengths");
    let mut total = 0.0_f64;
    for index in 0..a.len() {
        let product = a[index] * b[index];
        total += product;
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three orders of the same four numbers give two different answers;
    /// only the written order gives 1.0.
    const NUMBERS: [f64; 4] = [1e16, 1.0, -1e16, 1.0];

    fn pairwise(values: &[f64]) -> f64 {
        match values.len() {
            0 => 0.0,
            1 => values[0],
            n => pairwise(&values[..n / 2]) + pairwise(&values[n / 2..]),
        }
    }

    #[test]
    fn ordered_sum_is_one_fixed_order() {
        // (((0 + 1e16) + 1) + -1e16) + 1: the first 1 is lost to rounding.
        assert_eq!(sum(&NUMBERS), 1.0);
        // The same numbers in another association or order give 0.0, so a
        // change of order inside `sum` cannot pass this test.
        assert_eq!(pairwise(&NUMBERS), 0.0);
        let mut reversed = NUMBERS;
        reversed.reverse();
        assert_eq!(sum(&reversed), 0.0);
        assert_eq!(sum(&[]).to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn ordered_dot_is_one_fixed_order() {
        let ones = [1.0; 4];
        assert_eq!(dot(&NUMBERS, &ones), 1.0);
        let mut reversed = NUMBERS;
        reversed.reverse();
        assert_eq!(dot(&reversed, &ones), 0.0);
    }

    #[test]
    // The one use of mul_add in the crate: it shows the answer a fused step
    // would give, which `dot` must not.
    #[allow(clippy::disallowed_methods)]
    fn ordered_dot_rounds_each_product_before_adding() {
        // a = 1 + 2^-27, so a*a = 1 + 2^-26 + 2^-54 exactly; rounded to
        // binary64 it is 1 + 2^-26. The chain first holds -(1 + 2^-26), then
        // adds the rounded a*a: 0.0. A fused multiply-add of the second step
        // would keep the 2^-54 and give 2^-54.
        let a = 1.0 + f64::EPSILON * 2.0_f64.powi(25);
        let rounded = a * a;
        assert_eq!(dot(&[1.0, a], &[-rounded, a]), 0.0);
        assert_eq!(a.mul_add(a, -rounded), 2.0_f64.powi(-54));
    }

    #[test]
    fn order_source_has_no_fused_or_library_ordered_reduction() {
        let source = include_str!("order.rs");
        let code: String = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .take_while(|line| !line.contains("#[cfg(test)]"))
            .collect::<Vec<_>>()
            .join("\n");
        for banned in [
            "mul_add", ".sum(", ".sum::", ".fold(", ".reduce(", "rayon", "thread",
        ] {
            assert!(!code.contains(banned), "order.rs uses {banned}");
        }
    }

    #[test]
    fn ordered_sum_from_plus_zero_differs_only_when_every_term_is_minus_zero() {
        let from_first_term = |values: &[f64]| {
            let mut total = values[0];
            for value in &values[1..] {
                total += *value;
            }
            total
        };
        let (plus, minus) = (0.0_f64.to_bits(), (-0.0_f64).to_bits());
        for all_minus in [&[-0.0][..], &[-0.0, -0.0], &[-0.0, -0.0, -0.0]] {
            assert_eq!(sum(all_minus).to_bits(), plus);
            assert_eq!(from_first_term(all_minus).to_bits(), minus);
        }
        for mixed in [
            &[-0.0, 0.0][..],
            &[0.0, -0.0],
            &[-0.0, 1.0],
            &[-0.0, -1e-300, 1e-300],
            &[-0.0, -0.0, -2.5],
        ] {
            assert_eq!(sum(mixed).to_bits(), from_first_term(mixed).to_bits());
        }
        // A dot product whose only product is -0.0 is +0.0.
        assert_eq!(dot(&[-1.0], &[0.0]).to_bits(), plus);
    }
}
