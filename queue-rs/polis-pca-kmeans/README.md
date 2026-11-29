# polis-pca-kmeans

The main math of a Polis conversation, as a Rust library: the vote matrix
today, and (to come) the PCA that places participants on the opinion map and
the k-means that forms the opinion groups. It is the same math the Python
engine (`delphi/polismath`) runs on every math update, written so that it can
run as a job with an id and give the same answer everywhere.

**Nothing calls this crate.** It is a library with no database, no network,
no files, no clock, no threads and no randomness from the operating system.
Adding it changes nothing that any service does.

## What is here

- `src/fold.rs`, **the fold**: a conversation's votes and its moderated-out
  comments become the vote matrix, one row per participant and one column per
  comment, exactly as the Python engine builds it
  (`delphi/polismath/conversation/conversation.py`, `update_votes` and
  `_apply_moderation`):
  - the rows and columns of the previous matrix keep their places, and new
    participants and comments are added after them, in the order of their
    first vote in the input (the order is handed from one fold to the next);
  - for each participant and comment the latest vote by time wins, and of
    two votes at the same time, the later one in the input;
  - agree is +1, disagree -1, pass 0, and no vote is "not a number" (NaN);
  - a moderated-out comment keeps its column, set to 0 for everyone.
- `src/order.rs`, **the ordered arithmetic**: one written order for every sum
  and every dot product (below).
- `src/pca.rs`, `src/kmeans.rs`, `src/silhouette.rs`, `src/smoother.rs`:
  empty, one line each saying what will go there.

## The vote sign

Polis stores agree as -1 in its database, while exports and people use
agree = +1. This crate never sees a stored or wire number: votes come in as a
typed choice (agree, disagree or pass, `VoteChoice` of polis-contracts' vote
module, which the crate compiles in by path as `polis_pca_kmeans::votes`, the
way polis-api does), and the one conversion into the matrix's number is
`VoteChoice::semantic_value` in `queue-rs/polis-contracts/src/votes.rs`,
beside the other vote conversions. That file is where the sign is stated;
this crate states none. Inside the matrix agree is +1, as in the Python
engine, which converts its stored votes the same way before it builds the
matrix.

## "The same bits on every machine"

A computer adds decimals with rounding, so the order of an addition can
change the last digits of the answer: (a + b) + c is not always a + (b + c).
Numerical libraries such as NumPy and BLAS pick their own order, and the
order they pick depends on the processor and the number of threads, which is
why today's engine can give slightly different numbers on two machines.

Here every sum and every dot product is added one term at a time, from the
first to the last, starting from zero, each product rounded before it is
added. Nothing reorders them: no fused multiply-add (a single instruction
that multiplies and adds with one rounding, and gives a different last bit),
no library summation, no parallel threads. So the same inputs give the same
bits on any machine. Three things keep it that way:

- the tests in `src/order.rs`, which fail if the order changes (they use
  numbers whose sum differs by order);
- `clippy.toml`, which refuses fused multiply-add, the clock, files, the
  network, threads and hash maps (whose order is seeded at random) anywhere
  in the crate;
- the check script, which scans the source for the same things.

## What is not here yet

The PCA, k-means, the silhouette and the smoother that chooses the number of
groups. They will be added in that order, each against recordings of the
Python engine.

## Tests

- `cargo test -p polis-pca-kmeans` runs everything. By name:
  `fold_rows_in_first_appearance_order`, `fold_columns_in_first_vote_order`,
  `fold_latest_vote_per_participant_and_comment_wins`,
  `fold_zeroes_moderated_out_columns`,
  `fold_agree_is_plus_one_inside_the_matrix`,
  `fold_keeps_the_previous_order_and_appends_new_rows`,
  `fold_keeps_the_previous_order_and_appends_new_columns`,
  `ordered_sum_is_one_fixed_order`, `crate_dependencies_are_the_allowed_list`
  (reads this crate's `Cargo.toml`: serde and serde_json, which the vote
  module needs, are the only dependencies),
  and `witness_vw_cold_then_warm_folds_reproduce_the_python_matrices`.
- `make check-polis-pca-kmeans` runs the format check, clippy, the tests, the
  source scan and the fixture checksums (`ci/local/polis-pca-kmeans.sh`).

### Test fixtures

`tests/fixtures/vw/` holds public data only; `SHA256SUMS` lists each file.

- `votes.csv` is a copy of the public vw export,
  `delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv`
  (4,683 votes, agree = +1).
- `t1_*.npy` and `t2_*.npy` are the vote matrix (`*_matrix`, float64, NaN for
  no vote), its row participants (`*_pids`) and its column comments
  (`*_tids`) as the Python engine built them from that file, on 2026-11-28,
  from `delphi/polismath` at commit c8ebd865e. The run read the export with
  `polismath.replay.real_data.read_export_vote_rows`, sorted the votes by
  time (a stable sort), called `Conversation.update_votes` with the first
  2,341 votes (update 1, from nothing) and then with the remaining 2,342
  (update 2), with no moderation, and saved `Conversation._get_clean_matrix()`
  after each, with numpy 1.26.4 and pandas 2.3.3.

## The PCA (`src/pca.rs`)

`pca(matrix, start_vectors) -> Pca` takes the fold's matrix (agree +1.0,
NaN for no vote) and the previous update's components (empty for a cold
start) and returns the column means (`center`) and up to two unit
components (`comps`), one value per column in the matrix's column order.
`project(matrix, &pca)` gives each participant's two coordinates, in row
order. Nothing is kept between calls: the warm start is an argument.

Every operation follows the arithmetic-ordered Python PCA
(`delphi/polismath/pca_kmeans_rep/pca.py` at commit 2e834d024): missing
votes imputed by the column's mean (a sum then one division); the centre
from row 0, then times `1.0 / n`; the power iteration `Xᵀ(X·v)` with each
chain sequential from +0.0, at most 101 products, an early exit only on an
eigenvalue exactly equal to the previous one, and the product itself
returned when the eigenvalue is 0.0; deflation before the second component;
a start vector padded with 1.0 for new columns; and a cold start from
numpy's `default_rng(42)` (`SeedSequence` and `PCG64` ported in integer
arithmetic, `random()` as `(next_u64 >> 11) * 2^-53`). A projection is the
dot of the observed centred cells with each component, times
`sqrt(m / seen)`, where `m / seen` is rounded to 16 significant digits, half
to even, before it becomes an f64. No fused multiply-add, no BLAS, no
threads; the one call outside the crate's own arithmetic is `f64::sqrt`,
which is correctly rounded.

Its tests (`tests/pca_witness.rs`, and the unit tests in `src/pca/tests.rs`):

- `pca_matches_ordered_reference_on_the_witness`: on the public vw votes,
  update 1 cold and update 2 warm from update 1's components, the centre,
  components and projections are the same bits as the arithmetic-ordered
  Python engine's.
- `pca_cold_draws_equal_numpy_pcg64`: the first 204 draws equal numpy's.
- `pca_against_served_engine_within_g12`: against the engine as served
  today (its power step is BLAS), every value is within
  `1e-6 + 1e-4 * max(|a|, |b|)`; the number of values that differ and the
  largest difference are printed for each array (`--nocapture`).
- `pca_bits_equal_on_aarch64_and_x86_64`: a digest of every output on the
  witness and on a larger generated conversation (with moderated-out
  columns) is a fixed constant. Run natively on aarch64, and on x86_64 in a
  container, for example
  `docker run --rm --platform linux/amd64 -v "$PWD":/src -w /src/queue-rs rust:1.98.1-slim cargo test --locked -p polis-pca-kmeans`.
- `pca_warm_start_pads_new_columns_with_one`,
  `pca_cold_components_take_consecutive_draws`,
  `pca_projection_ratio_is_sixteen_digit_half_even`, and the empty, one-row
  and no-variance cases.

### The PCA's fixtures

`tests/fixtures/vw-pca/` holds float64 arrays the Python engine computed
from the public vw export above (`tests/fixtures/vw/votes.csv`), in the same
two updates as the matrix fixtures, on 2026-11-28, with numpy 1.26.4 and one
BLAS thread; `SHA256SUMS` lists each file. `ordered_*` come from
`delphi/polismath` at commit 2e834d024 (the arithmetic-ordered PCA),
`edge_*` from commit c8ebd865e (the PCA as served, with a BLAS power step).
`t1_*` is update 1 and `t2_*` update 2: `center`, `comps` (components as
rows), `proj` (participants in matrix row order, two columns), and, from
the ordered run only, `t1_cold_draws` (the 2 x 102 draws of the cold start)
and `t2_start_vectors` (update 1's components, as fed to update 2).


## k-means, the silhouette and the smoother

`src/kmeans.rs` is the Python engine's k-means with lineage
(`delphi/polismath/pca_kmeans_rep/legacy_kmeans.py` and its caller,
`Conversation._compute_clusters`): the in-conversation set (at least
`min(7, comments)` votes, the carried set, the floor of 15 with ties in
Clojure hash-map key order), the base clusters (k = min(100, n), cold from
the first k distinct points, warm from the previous base clusters by
participant), and the group clusters for each k from 2 to at most 5 (over
the base centres weighted by member count, warm from the previous
clustering for the same k). `src/silhouette.rs` scores each group
clustering; `src/smoother.rs` chooses k (the highest silhouette, a tie to the
higher k, switching only after four updates agree). `kmeans_update` takes
the previous `KmeansState` (the in-conversation set, the base clusters, every
group clustering and the smoother's integers) as an argument and returns the
next one; nothing is kept anywhere else.

The rules are Python's; the arithmetic is one written order. The assignment
distance keeps Python's expanded form `(‖x‖² + ‖c‖²) − 2·(x·c)` (its
cancellation to exactly 0.0 decides ties) with each two-element dot product
written out and unfused. The silhouette is computed with distances
coordinate by coordinate and a sequential mean, where Python calls
scikit-learn (BLAS distances and a pairwise mean); on the fixtures below the
two silhouettes differ by at most 1.7e-16, and every id, member list,
in-conversation set, k and smoother state is equal to Python's.

Tests: `base_kmeans_matches_python_discrete_on_recorded_projections`,
`group_kmeans_matches_python_discrete_on_recorded_base_clusters`,
`base_kmeans_keeps_lineage_ids_across_updates`,
`in_conv_carry_unions_previous_set_on_the_witness`,
`clj_hash_order_matches_python_above_eight_clusters`,
`silhouette_matches_python_within_tolerance`,
`smoother_matches_python_on_the_witness` and
`kmeans_bits_equal_on_aarch64_and_x86_64` (`tests/kmeans_witness.rs`), and
in the modules `kmeans_dot_is_unfused`, `in_conv_carry_unions_previous_set`,
`group_kmeans_weights_by_member_counts`, `silhouette_order_is_the_written_order`,
`smoother_switches_after_four_agreeing_updates` and
`smoother_higher_k_wins_ties`.

`tests/fixtures/kmeans/` holds public data only; `SHA256SUMS` lists each
file. `vw.json` and `biodiversity.json` were made on 2026-11-28 by running
the Python engine's own functions (`delphi/polismath` at commit c8ebd865e,
Python 3.12, numpy 1.26.4, pandas 2.3.3, scikit-learn 1.7.2, scipy 1.16.3, as
`delphi/requirements.lock` pins them, one BLAS thread) on the public exports
`delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv`
(two updates, split as above) and
`delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv`
(six updates of equal size in time order, each warm from the one before),
read with `polismath.replay.real_data.read_export_vote_rows`, no moderation.
For each update they hold, every float as its IEEE-754 bits: the projections,
the vote counts, the carried and new in-conversation sets, the base
clusters, every group clustering, the silhouettes, the smoother's state and
the chosen groups; and test values of `polismath/utils/clj_hash.py`.
