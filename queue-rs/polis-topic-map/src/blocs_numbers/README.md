# Pure blocs computation

`compute(&Capture)` produces `polis-blocs/1` or a typed refusal. The default-off
stored blocs worker calls it through the immutable capture adapter. The pure
calculation reads no files or database, writes no votes, and changes no
participation or live math behavior. Call it on
report-side compute capacity only. The input is an immutable capture, not an
instruction to fetch current data.

`topic_selector` and `neighbourhood_selector` return canonical, source-bound
`polis-statement-set/1` values. `compute_selected` accepts either, verifies that
it is the captured vote-independent selection, and applies the same numerical
gates. Explicit selectors wider than ten statements are refused; no topic is
silently truncated. The document records a SHA-256 of the producing numerical
source and vote-boundary code as well as the caller's captured input binding.

The caller supplies the visible statement rows, original embeddings, captured
math membership and latest sparse storage votes. It must verify source artifact,
embedding receipt/revision/text hashes and coherent math before capture. This
function verifies the closed embedding digest, source-binding shape, IDs, count
relationships, finite geometry, vector shape and vote convention. It does not
claim to authenticate a source receipt that is not in its input. Identical latest
vote ties coalesce; conflicting ties refuse the analysis, matching report capture.
Timestamp and importance ranking belong to capture, before this function.

Storage decoding and the analysis numerical boundary use `StorageConvention`
and `VoteChoice::semantic_value`. Pass is an observed value; absence stays
missing. All captured people remain in the denominators, including those outside
captured math membership. Zero-vote people are explicitly too-few. Group labels
are never recomputed. Columns with no observations are retained in the document
but have no role in PCA or embedding candidate selection.

## Fixed recipe

`RULE` is immutable. Empty output is successful. Callers cannot lower thresholds,
change seeds, omit failed repeats or silently truncate oversized inputs.

1. Normalize original embeddings and compute cosine pairs over observed statement
   columns. The cutoff is the linearly interpolated quantile at
   `1 - max(.01, min(.05, 8 / column_count))`. Topic coordinates never enter it.
   Each seed gets up to nine other training-split statements with at least fifty
   observed votes and population variance at least .4. Sort by descending cosine,
   then statement ID; exclude copies with cosine at least .93 to any already
   selected statement. A candidate needs five statements including its seed.
2. Use eight deterministic half-splits. Inside each training half, run three
   repeated five-fold fits. The higher component grid is `[3,4,6,8,12,16,24,40]`,
   bounded by `min(columns/3, training_people/4)`. Means, PCA loadings, score
   standardization, ridge coefficients and component selection use only the
   relevant training rows. Project without the target or any embedding near-copy.
   Choose one grid entry minimizing total validation squared error over usable
   seed statements within the outer training half. This population is rebuilt
   independently for each half-split; failures in earlier repeats cannot remove
   seeds from a later grid fit. Smaller K wins ties.
3. For each observed target, average its paired squared-error improvement across
   all three repeats. Gain is their sum divided by mean fold-baseline SST; its
   standard error is the square root of the sum of squared deviations of those
   per-person improvements, divided by the same SST. Require gain strictly above
   twice that standard error. Every inner training fold needs eight observed
   targets and every validation fold at least one; a failed fold invalidates the
   seed, with no omitted-repeat average.
4. Fit a two-component PCA and per-statement ridge regressions on the outer
   training people only. Pairwise residual correlations require fifteen shared
   observations; zero variance or insufficient pairs give zero correlation.
   Orient by the largest algebraic eigenvector of this small correlation matrix.
   Drop the statement with the lowest mean signed correlation (smallest ID on a
   tie) until all means reach .15 or only three statements remain.
5. Evaluate that training-selected core on held-out people. Pair agreement is
   the average of each person's same-side pair fraction, requiring two side
   votes per person and twenty evaluable people. Passes never count as sides.
   Compare with thirty independent null worlds per split. Null worlds use the
   training-only two-dimensional fit, independently shuffle residuals per
   statement, rank fitted-plus-shuffled values, and assign the original sorted
   categories. They preserve every missing cell and exact statement totals,
   including pass totals. Every world and every half-split must be usable.
6. Require mean held-out excess at least .08 over all eight splits. Only now
   refit descriptive cores on all captured people. Require final minimum mean
   signed correlation at least .15 and one hundred people with three side votes.
   Deduplicate any overlapping cores in descending held-out excess, then sorted
   core IDs, then seed ID. An embedding medoid names each set by quoting its
   statement; orient the medoid toward agreement. Do not generate a title.
7. Compute for/against/mixed/too-few counts overall, for every math group, and for
   ungrouped people. Stream thirty additional descriptive null worlds; report
   mean counts and pooled eligible shares. The across-group ratio uses the larger
   consistent side overall, smallest/largest within-group eligible share, at .5.
   Missing eligibility in any captured group suppresses the claim. Ungrouped
   counts remain separate; captures with fewer than two groups never claim across groups.
8. Pick the first introductory statement by greatest full-data variance explained
   by the two-component fit (ID tie); the second is the first accepted set's
   medoid. Either can be absent. These are descriptive examples, never gates.
   Draw at most 1,600 people with document-local indices, named raw vote choices,
   aligned columns and classifications. Sampling is salted with the input digest.
   Geometry is a cold snapshot PCA, never a statement-topic position. A zero
   axis makes all person positions null. Counts always describe everyone.

PCA uses mean imputation and observed-cell projection scaled by the square root
of available columns over observed predictors. It uses 64 covariance power
products per component with double reorthogonalization, deterministic cold
vectors, and canonical axis signs. Regressions standardize training predictors,
leave the intercept unpenalized and use ridge `2 + .02 * observed_training_rows`.
Cholesky pivots below `1e-12` are unusable; predictor standard deviations have a
`1e-9` numerical floor. Zero PCA products below `1e-10` yield a zero axis.
Orientations use 32 cyclic Jacobi sweeps (off-diagonal floor `1e-12`), which handles
indefinite pairwise-deletion correlation matrices. These report primitives do not
change the live math implementation or assume its two-component limit can serve
higher-component validation.

The generator is SplitMix64, with rejection-sampled Fisher-Yates shuffles. Seeds:
PCA 42; half split `21 + repeat`; CV `100 + repeat`; validation null
`900 + 30 * half_repeat + world`; descriptive null `10900 + world`; drawing
`3 XOR first_64_bits(input_sha256)`. Iteration counts, tie order and denominators
are part of this version. Arithmetic is single-threaded and deterministic for the
same capture and floating-point platform; no cross-architecture bitwise promise
is made for floating-point square roots.

This is a corrected validation recipe, not numerical parity with exploratory
scripts: selection and residual fitting are inside validation; score projection
uses the observed-cell convention above, not per-person ridge inversion; there
are three repeated grid fits instead of a separate preliminary grid search and
ten follow-up fits; every repeat is required. These choices are frozen in version
one and disclosed in method text. Real conversation outcomes must not be used to
tune them. Thirty complete synthetic null conversations are tested, with fresh
selection each time; that test does not establish a population false-positive
rate or authorize launch.

## Limits and cost

Reject before dense allocation above 8 MiB serialized capture, 10,000 submitted
statements, 1,000,000 sparse rows, 1,000 observed statement columns, or 2,000,000
person-by-column cells. Original vector elements have a separate 8 MiB raw ceiling.
Statement-by-group count cells are also bounded at 2,000,000. The final document
must fit 1 MiB. A size refusal never samples the analysis or raises a gate.

Let P be captured people, S observed statement columns, E embedding dimensions,
V sparse rows, T visible statements, H captured groups, K <= 40 components,
G <= 9 grid entries, I = 64 power products, A <= S candidates, L <= 10 statements
per candidate, R = 8 half-splits, C = 3 CV repeats, F = 5 folds, W = 30 null worlds.
All loops have these explicit bounds; there is no unbounded convergence loop.

* Embeddings: `O(S² E + S² log S)` time and `O(S² + S E)` temporary memory.
* Each CV fit: `O(P S² + I K S² + A P (S K + G K²) + A G K³)` time. Multiply by
  at most R C F. The first terms are covariance/PCA; the other terms are excluded
  predictor scores and ridge fits. Increasing P is linear for this stage;
  increasing S is quadratic when A grows with it (K, G and I are fixed).
* Core fitting: `O(R A P L³ + R A L⁴)` time with L <= 10. Null validation adds
  `O(R W (P S log P + A P L))`. Descriptive refits/drawings add the same shape
  without the R C F factor. Null sorting makes voter growth `P log P`, not just P.
* Working memory is `O(V + P S G + S² + S E + T H + P + A L R + 1600 S)`.
  The CV error arrays are the largest dense term (at most nine arrays of at most
  2,000,000 f64 cells, 144 MB before smaller matrices/metadata). Only one null
  world at a time is retained. No P-by-P matrix is constructed.

Thus each additional voter adds O(S G) dense working cells and at most quadratic
S work per CV fit; each additional statement adds O(P G + S + E + H) working
cells and interacts with the existing S columns. These are analytical bounds,
not measured runtime claims at the ceilings. A caller comparing a reference set
should record P/S/E/V, serialized input/output bytes, runtime and peak memory for
each capture, serialize the calls, and report size refusals as results. No live
reference capture or benchmark is bundled in this public module.

The public biodiversity export exercises explicit export-to-storage conversion
and agree-count checks. The public biodiversity and Bowling Green map fixtures
exercise geometry/membership and missing-prerequisite behavior. They contain no
original embeddings; the Bowling Green fixture also contains no sparse votes.
Synthetic inputs exercise the complete positive/null calculation. No test asserts
that an exploratory real-world bloc must survive this corrected procedure.
