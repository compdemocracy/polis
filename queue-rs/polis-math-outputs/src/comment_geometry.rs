//! The comments' places on the map and their extremities, from a PCA result,
//! as the Python engine computes them for its document. Moved here from
//! polis-pca-kmeans' `pca` module unchanged; the math worker does not use it.
//!
//! **Comment projections and extremity** ([`project_comments`]): for
//! comment `j` of `m`, `sqrt(m) * (agree - center[j])` times each
//! component's value at `j`; the extremity `sqrt(x * x + y * y)`.
//!
//! Every product is rounded before it is added (no fused multiply-add), as in
//! polis-pca-kmeans.

use polis_pca_kmeans::pca::{N_COMPS, Pca};
use polis_pca_kmeans::votes::VoteChoice;

/// Each comment's place on the map and its extremity, one entry per
/// column of the matrix the PCA was computed from, in that column order
/// ([`project_comments`]). On the engine's axis (agree = +1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommentGeometry {
    /// Each comment's two coordinates: `sqrt(m) * (agree - center[j])`
    /// times each component's value at `j`.
    pub projection: Vec<[f64; 2]>,
    /// Each comment's distance from the origin, `sqrt(x * x + y * y)`.
    /// The same on either axis, so it is written as computed.
    pub extremity: Vec<f64>,
}

impl CommentGeometry {
    /// The projection as the Python engine writes `pca.comment-projection`
    /// in its document: transposed (the first component's value for every
    /// comment, then the second's), each value on the served axis through
    /// [`polis_pca_kmeans::axis::emit_axis`]. In this geometry's column order; the
    /// engine's document lists comments in their arrival order (`tids`), and
    /// whoever writes the document puts both in that order.
    pub fn served_projection(&self) -> [Vec<f64>; 2] {
        [0, 1].map(|k| {
            self.projection
                .iter()
                .map(|p| polis_pca_kmeans::axis::emit_axis(p[k]))
                .collect()
        })
    }
}

/// Why a PCA result cannot be projected as comments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentGeometryError {
    /// More than [`N_COMPS`] components; the engine projects on two.
    TooManyComponents { components: usize },
    /// A component does not have one value per centre entry.
    ComponentLength {
        component: usize,
        len: usize,
        center: usize,
    },
}

/// The comments' projections and extremities from a PCA result, as the
/// Python engine computes them for its document (`pca_project_cmnts` and
/// `compute_comment_extremity` in `delphi/polismath/pca_kmeans_rep/pca.py`,
/// called from `Conversation._apply_legacy_blob_shape`).
///
/// For column `j` of `m`: `coef = sqrt(m) * (agree - center[j])`, where
/// `agree` is the matrix's agree value (`VoteChoice::semantic_value`), then
/// `[coef * comps[0][j], coef * comps[1][j]]`, each product rounded once;
/// the extremity is `sqrt(x * x + y * y)`: each square rounded, one rounded
/// add, then the correctly rounded square root. That is numpy's
/// `linalg.norm(.., axis=1)` on a 2-vector (`sqrt(add.reduce(x * x))`),
/// not `hypot`, which scales first and differs in the last bit and where
/// the squares overflow or underflow.
///
/// With no centre entry the result is empty. With fewer than two components
/// (a matrix of one row or one column) every comment is at `[0.0, 0.0]`
/// with extremity 0.0, as in the engine. The engine's empty PCA (no row or
/// no column) has one centre entry, so it gives one comment at the origin,
/// as the engine's function does; the engine's document for a conversation
/// with no votes is its empty contract instead (`[[], []]` and `[]`,
/// `Conversation.to_dict`), which is for whoever writes the document.
pub fn project_comments(pca: &Pca) -> Result<CommentGeometry, CommentGeometryError> {
    let m = pca.center.len();
    if m == 0 {
        return Ok(CommentGeometry::default());
    }
    let components = pca.comps.len();
    if components < N_COMPS {
        return Ok(CommentGeometry {
            projection: vec![[0.0, 0.0]; m],
            extremity: vec![0.0; m],
        });
    }
    if components > N_COMPS {
        return Err(CommentGeometryError::TooManyComponents { components });
    }
    for (component, values) in pca.comps.iter().enumerate() {
        if values.len() != m {
            return Err(CommentGeometryError::ComponentLength {
                component,
                len: values.len(),
                center: m,
            });
        }
    }
    let scale = count_as_f64(m).sqrt();
    let agree = VoteChoice::Agree.semantic_value();
    let mut projection = Vec::with_capacity(m);
    let mut extremity = Vec::with_capacity(m);
    for ((c, a), b) in pca.center.iter().zip(&pca.comps[0]).zip(&pca.comps[1]) {
        let coef = scale * (agree - *c);
        let point = [coef * *a, coef * *b];
        projection.push(point);
        extremity.push(norm_2(point));
    }
    Ok(CommentGeometry {
        projection,
        extremity,
    })
}

/// numpy's `linalg.norm` of one 2-vector: `sqrt(x0 * x0 + x1 * x1)`, each
/// square rounded, then one rounded add, then the square root.
pub fn norm_2(p: [f64; 2]) -> f64 {
    let x = p[0] * p[0];
    let y = p[1] * p[1];
    (x + y).sqrt()
}

/// A count as f64: exact, since every count here is far below 2^53. The
/// same function as polis-pca-kmeans' `pca` module's own (private there).
fn count_as_f64(count: usize) -> f64 {
    match u32::try_from(count) {
        Ok(small) => f64::from(small),
        Err(_) => u64_as_f64(count as u64),
    }
}

/// u64 to f64, round to nearest; exact below 2^53.
#[allow(clippy::cast_precision_loss)]
fn u64_as_f64(value: u64) -> f64 {
    value as f64
}
