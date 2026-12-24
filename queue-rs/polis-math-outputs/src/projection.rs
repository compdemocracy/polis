//! The participants' projections as the Python engine stores them
//! (`proj`, written by `Conversation.to_dict` from `self.proj`, which
//! `_compute_pca` sets from `pca_project_dataframe`,
//! `delphi/polismath/pca_kmeans_rep/pca.py`, `_sparse_projections`): each
//! participant of the moderated matrix, in its row order, at its position
//! on the two components, on the engine's axis (the engine writes `proj`
//! unshaped: it does not go through `emit_axis`).
//!
//! The position is polis-pca-kmeans' [`project`]: the dot of the centred
//! row (+0.0 where there is no vote) with each component, sequential from
//! +0.0, times `sqrt(m / seen)` with `m / seen` rounded to sixteen
//! significant digits. That is the engine's `_sparse_projections` operation
//! for operation (`_ordered_row_dot`, its sixteen-digit `Decimal` ratio, a
//! correctly rounded `sqrt`): the projection step of the engine as served is
//! ordered arithmetic, so the same centre and components give the same bits.
//! The components themselves come from the engine's BLAS power step, whose
//! summation order is the BLAS kernel's (see polis-pca-kmeans' `pca`), so a
//! document written from this crate's own PCA holds positions within the
//! geometry tolerance of the engine's, not its bits.
//!
//! Pure: no database, no clock, no files.

use polis_pca_kmeans::kmeans::Point;
use polis_pca_kmeans::{Matrix, Pca, Pid, project};

/// Each participant of `matrix` (the moderated matrix the PCA was computed
/// from) with its position, in row order: what the engine holds as
/// `self.proj`.
pub fn participant_projections(matrix: &Matrix, pca: &Pca) -> Vec<(Pid, Point)> {
    matrix
        .rows()
        .iter()
        .copied()
        .zip(project(matrix, pca))
        .collect()
}
