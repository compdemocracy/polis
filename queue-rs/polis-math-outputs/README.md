# polis-math-outputs

The math outputs beyond the three math steps, over polis-pca-kmeans'
vote matrix, PCA, k-means and representativeness: what the Python engine
writes into its document beyond those steps, and the parts of an update read
from the conversation's rows. A pure library, as polis-pca-kmeans is: no
database, no async runtime, no network, no files, no clock, no threads.

**polis-queue-adapter depends on this crate, and nothing calls it yet.** The
crate is a member of the `queue-rs` workspace, because the Delphi image
builds `polis-jobs` from `queue-rs` alone. The root package
(polis-queue-adapter, which builds `polis-jobs`) names it as a normal
dependency, so it is compiled with that package and with every package that
depends on it (polis-api, polis-math-routing and the others), and a change
here rebuilds them. No code outside this crate and its tests calls a function
of it: the math worker's steps, what it writes and what it logs are what they
were. `make check-polis-math-outputs` holds the edges (`cargo metadata`: the
packages that depend on this crate are exactly polis-queue-adapter, by a
normal dependency, and the parity harness polis-math-parity, by a
dev-dependency for its routing weights test; any other edge fails the check).

## What it holds

- `src/tallies.rs`: the group votes, votes-base and user vote counts, and
  group-informed consensus (the document's `group-aware-consensus`), counted
  on the matrix before moderation.
- `src/raw.rs`: that matrix (`RawMatrix`, `fold_raw`), polis-pca-kmeans'
  fold with no column zeroed; its moderated matrix is the fold itself.
- `src/priorities.rs`: the comment priorities.
- `src/companions.rs`: the participants' stats (`ptptstats`) and the
  base-cluster map (`bidToPid`).
- `src/comment_geometry.rs`: the comments' projections and extremities.
- `src/vote_stats.rs`: the vote counts the engine stores as `vote_stats`
  (its `n_pass` is the number of cells with no vote, as the engine counts
  it).
- `src/projection.rs`: the participants' projections as the engine stores
  them (`proj`), on the engine's axis.
- `src/participant_info.rs`: each participant's counts and its Pearson
  correlation with each group's mean vote (`participant_info`), in NumPy's
  order of operations: its pairwise summation, in blocks of 8,192 values
  (NumPy's buffer size), for the groups' means and standard deviations, its
  sequential sums along the Fortran-ordered matrix's rows for each
  participant's mean and standard deviation, and its BLAS kernel for the
  dot products (see below).
- `src/document.rs`: the stored document, written and read back. It writes
  every field the engine writes, and nothing is taken from the engine but the
  wall-clock `math_tick` (an input: this crate has no clock).
- `src/moderation.rs`: the moderation state the math reads, from the
  conversation's comment rows (the Python poller's rule).
- `src/atoms.rs`: the capture from the atoms: the document fields that
  name an update (`lastVoteTimestamp`, `mod-out`, `mod-in`, `meta-tids`,
  `tids`, `lastModTimestamp`), from rows of `votes` and `comments`.
- `src/bin/math-chain-outputs.rs`: polis-pca-kmeans' `math-chain` with these
  outputs as further outputs (`outputs` in its input), for a harness that
  runs the chain as a process.
  With no further output asked for it writes the same bytes as
  `math-chain` (`tests/math_chain_legacy.rs`).

These were written in polis-pca-kmeans and in the root package's
`src/math/`, and moved here unchanged; every test gives the same result.

## The vote sign

Votes enter through polis-pca-kmeans' typed `VoteChoice` and its storage
convention (`polis_pca_kmeans::votes`, polis-contracts' vote module). Nothing
here writes or compares a sign literal.

## How the stored fields are compared

`tests/document_witness.rs` writes the whole document from this crate's
chain and compares it, field by field, with the one the Python poller stored
for the same update (`tests/fixtures/document/`): discrete values equal,
floats from the geometry (the PCA's leaves, `proj`, the clusters' centres,
the comment priorities) within the certification's tolerance, every other
float equal as stored. Its keys must be the same at every level, so no field
is left out on either side; the zero-vote conversation's complete structure
is compared the same way. The tolerance is for one thing only, a BLAS
product in the engine whose summation order and fused multiply-adds are the
BLAS kernel's and differ between CPUs: the PCA's power step (and so the
geometry). This crate adds it in one written order, and its clippy
configuration refuses a fused multiply-add in its own code. The other BLAS
product, the matrix-vector product that gives `participant_info`'s
covariances, is added in one written order too (each product rounded, then
added: `src/participant_info.rs`, `covariance_sums`). The crate carries no
port of a BLAS kernel, so a correlation can differ from the engine's in its
last bits on every platform, and `group_correlations`, and no other field,
is compared within the rounding of that one product
(`participant_info::DOT_PRODUCT_ROUNDOFF`, 1e-9; 0.500 against 0.504 is a
difference). The tests print how many correlations differ in their bits and
the largest difference.

With more than one BLAS thread the engine's own correlations change with the
thread count: for M participants, K valid comments and T threads, OpenBLAS
splits the product by columns between threads when M × K is above 9,216, M
is at most 4(T − 1) and M × T is at most 1,024, and adds the partial sums in
another order (`dgemv_thread_n`). The repository's compose file sets one
thread for the math engine (`docker-compose.yml`, service `math-python`:
`OMP_NUM_THREADS=1`, `OPENBLAS_NUM_THREADS=1`, `MKL_NUM_THREADS=1`), and
every recording was made with one. Neither the split nor a kernel is
reproduced, and nothing here can tell how many threads an engine ran with:
either way the difference is the last bits of those correlations, inside the
same rounding. `tests/python_bytes.rs` holds 20 participants by 461 valid
comments: at one thread and at twelve all 40 correlations are the engine's
within the rounding, and all 40 of the engine's at twelve threads are other
bits than its own at one.

Every float is written as Python's `json.dumps` writes it (`repr`: the
fewest digits that read back, the nearer of two such strings, the even one
of a tie). `tests/python_bytes.rs` holds the float text, a `vote_stats` with
a decimal tie and the wide conversations to bytes and values recorded from
Python (`tests/fixtures/python-bytes/`), and the last test of
`tests/stored_fields_witness.rs` holds the three fields' text on every
recorded update to Python's own bytes (`participant_info`'s with each
correlation that is the engine's within the rounding written as the
engine's).

`tests/stored_fields_witness.rs` holds the two fields this crate added to
the document to the bit on every recorded update: `vote_stats` (integer
counts and one division each), and `proj` computed with the engine's own
centre and components read from the same document (the engine's projection
step is ordered arithmetic, so with its PCA held fixed the positions are its
bits). It holds `participant_info`, computed with the engine's own groups,
equal in every count, group, key and order, and every correlation the
engine's within the rounding of its one dot product: on the recordings,
6,800 correlations.

## Test fixtures

Everything under `tests/fixtures/` is public data or computed from it; each
folder's `SHA256SUMS` lists its files and `PROVENANCE.txt` (where there is
one) says what made them. The tests read them at run time from inside this
crate (`tests/support/fixtures.rs`, and `src/test_fixtures.rs` for the unit
tests), never by `include_str!` across crates or out of queue-rs. Files that
come from elsewhere in the repository are copies (`vw/`, `recorded/`,
`real-data/`, `empty-contract/`), and `tests/copies.rs` holds each to its
original. The recorders are beside their recordings (`tallies/`,
`document/`, `comment-geometry/`).

## How to run the check

```sh
make check-polis-math-outputs
```

It runs `ci/local/polis-math-outputs.sh`: format, clippy, the tests, the
source scan (polis-pca-kmeans' rules), the fixture checksums and the
dependents rule. It needs the pinned Rust and Python 3; no Docker, no
database.
