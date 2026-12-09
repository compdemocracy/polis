# polis-pca-kmeans

The main math of a Polis conversation, as a Rust library: the vote matrix,
the PCA that places participants on the opinion map, and the k-means that
forms the opinion groups, with the silhouette and the smoother that choose
how many groups there are. It is the same math the Python engine
(`delphi/polismath`) runs on every math update, written so that it can run as
a job with an id and give the same answer on every machine.

**Called by the math worker only** (`polis-jobs`, class `math_compute`,
off unless switched on), which runs its PCA, k-means and representativeness
as three jobs and keeps their outputs in the stored forms below. It is a
library with no database, no network, no files, no clock, no threads and no
randomness from the operating system. It keeps no state: whatever
one update hands the next is an argument going in and part of the result
coming out, so the job that uses it will keep that state in Postgres, never
on a machine's disk.

## What it holds

- **The fold** (`src/fold.rs`, `fold`). A conversation's votes and its
  moderated-out comments become the vote matrix: one row per participant,
  one column per comment, as the Python engine builds it
  (`delphi/polismath/conversation/conversation.py`, `update_votes` and
  `_apply_moderation`). The rows and columns of the previous matrix keep
  their places and new participants and comments are added after them, in
  the order of their first vote in the input (the order is handed from one
  fold to the next). For each participant and comment the latest vote by
  time wins, and of two votes at the same time, the later one in the input.
  Agree is +1, disagree -1, pass 0, and no vote is "not a number" (NaN). A
  moderated-out comment keeps its column, set to 0 for everyone.
- **The PCA** (`src/pca.rs`, `pca` and `project`). From the matrix and the
  previous update's components (none for the first update), it returns the
  column means (`center`) and up to two components (`comps`); `project`
  gives each participant's two coordinates on the map. Missing votes are
  filled with the comment's mean; the components come from the power
  iteration, as in the Python engine, including its start from numpy's
  random generator with seed 42 on a first update (ported exactly, so the
  same draws come out).
- **k-means** (`src/kmeans.rs`, `kmeans_update`). Who is in the
  conversation (enough votes, or carried from before), then up to 100 small
  base clusters of participants, then the opinion groups for each number of
  groups from 2 to at most 5, each clustered over the base clusters. Cluster
  ids carry from update to update (a cluster that splits gets the next id),
  as the Python engine does (`legacy_kmeans.py` and
  `Conversation._compute_clusters`).
- **The silhouette** (`src/silhouette.rs`). How well each choice of the
  number of groups separates the base clusters, as scikit-learn's silhouette
  score measures it.
- **The smoother** (`src/smoother.rs`). Which number of groups to show: the
  best silhouette, a tie going to more groups, and a change only after four
  updates agree.
- **The ordered arithmetic** (`src/order.rs`), which every part uses (next
  section but one).
- **The stored form** (`src/state.rs`, `write_pca`, `read_pca`,
  `write_kmeans`, `read_kmeans`). What one update hands the next, as bytes
  a job keeps in Postgres: the PCA step's output (`PcaOutput`: the centre,
  the components, the fold's row and column order) and the k-means step's
  output (`KmeansOutput`: the in-conversation set, the base clusters, the
  grouping for each k tried, the silhouettes, the smoother's state, the
  chosen k). Next section.
- **The served axis** (`src/axis.rs`, `axis_factor`, `restore_axis`,
  `emit_axis`). The one place geometry moves between the engine's axis
  and the axis the Python engine writes its document in (next section but
  one).
- **The seed** (`src/seed.rs`, `seed_from_document`). A chain's starting
  state, built from the Python engine's stored document (`math_main`)
  through the one axis function (next section but one).
- **Representativeness and consensus** (`src/repness.rs`, `repness`). Which
  comments best describe each opinion group (up to five per group, the
  best-agree comment first), and which comments most of the conversation
  agrees or disagrees with (up to five each), from the matrix, the groups
  (members as participant ids; `unfold_groups` builds them from the k-means
  output) and the moderated-out set, as the Python engine computes them
  (`delphi/polismath/pca_kmeans_rep/repness.py`, `conv_repness`). The
  result is the engine's `repness_full`; `to_document` gives it with the
  served `repness` and `consensus` in the engine's key spellings. Every
  sum in it is an integer count, so it equals the engine bit for bit (the engine as recorded on arm64: an x86 Python may order exactly tied consensus entries differently when five or fewer qualify, and that is the one named case). Invalid
  input (a group twice, a member with no row or in two groups, a cell that is
  not a vote, a moderated-out column not zeroed) is a typed error
  (`RepnessError`), never an empty list.

## How a job will use it

One update is a chain, and each link's result is handed forward:

1. `fold(previous order, votes, moderated-out comments)` gives the matrix;
   `matrix.order()` is the order the next fold starts from.
2. `pca(&matrix, previous components)` gives the centre and components;
   `comps` are the next update's start.
3. `project(&matrix, &pca)` gives the coordinates, in the matrix's row
   order.
4. `kmeans_update(input, previous state)` takes the coordinates, each
   participant's vote count and the number of comments, with the previous
   `KmeansState` (who was in, the base clusters, every grouping tried and
   the smoother's counters), and returns the next state, the silhouettes,
   the chosen number of groups and the chosen groups.

The test `chain_of_fold_pca_kmeans_matches_python_over_every_update` runs
exactly this, update after update, on two public conversations.

## The stored form (`polis-math-state/1`)

Each step's output is stored as compact JSON whose first two fields are
`"schema":"polis-math-state/1"` and `"step":"pca"`, `"step":"kmeans"` or
`"step":"repness"` (what `repness` returns, in `src/state/repness.rs`:
each group's list, the rows per group and comment, the consensus lists and
the comment order; refused when a group or comment is named twice, an entry
is outside its group or the comment order, a group has more than five
entries or two best-agree entries, or the rows and consensus do not fit the
groups).
A reader refuses another schema, the other step, an unknown field and a
missing one, and values that break the form's rules (a participant or
comment twice, ids out of order, a centre and components of different
lengths, chosen groups that are not the chosen k's grouping); a writer
refuses the same values, so nothing it writes is refused on reading.

- **Fixed order.** The fields are written in the order the wire types in
  `src/state.rs` declare them; lists are in the order the value holds them
  (rows and columns in matrix order, clusters by id, members as k-means
  gave them, k ascending). No map whose key order a library chooses, so the
  bytes do not depend on serde_json's features.
- **Kept as bytes, never as jsonb.** A job keeps the bytes `write_*`
  gives as `bytea` or `text` and digests exactly those. A `jsonb` column
  would reorder the keys (shorter keys first, so `step` before `schema`)
  and the bytes read back would no longer be the ones whose digest names
  the state; a reader outside Rust or Python would also lose the integers
  above 2^53 that the floats are written as.
- **Exact floats.** Every float is the unsigned 64-bit integer of its
  IEEE-754 bits (`f64::to_bits`), read back with `f64::from_bits`; the
  sign of zero, subnormals and a NaN silhouette come back to the bit.
- **Read back exactly.** Write, read, write gives equal bytes; the same
  value always gives the same bytes. The tests in `src/state/tests.rs` hold
  each of these.

The `math-chain` binary's carried state is these two stored forms (its
output's `state` holds them as `pca` and `kmeans`); its `blob` and
`chosen_k` are unchanged.

## The seed: Python's stored result as a chain's start

Each step starts from its own previous result; a chain's first step starts
from what the Python engine stored for the conversation. `seed_from_document`
reads the stored document's `tids` (the column order), `pca.center`,
`pca.comps`, `in-conv`, `base-clusters` (folded) and `group-clusters`
(members as base cluster ids), and gives a `Seed`: a `PcaOutput` and a
`KmeansOutput` the first PCA and k-means steps read as their previous
output.

- **The axis.** The Python engine writes the centre, the base clusters'
  `x` and `y` and the group centres on the served axis (`emit_axis` in
  `delphi/polismath/utils/vote_convention.py`) and the components as
  computed. The seed puts every centre back through `axis::restore_axis`
  (Python's `restore_axis`, the same factor: the wire's agree value times
  the math's semantic agree, both from the contracts file) and takes the
  components as stored. Python's own `from_dict` restores the centre and
  the base clusters but leaves served-only group centres as served; the
  seed restores those too, because they are the next update's start.
- **The row order.** The k-means starts from the order of its participants,
  which is Python's matrix row order, and that order depends on Python's
  process history (a restart rebuilds the rows from the whole history in
  (tid, pid, created) order). The document's `in-conv` list is written in
  that order, restricted to the participants the k-means sees, so the
  seed's rows are that list. The chain's first fold (`first_fold_rows`)
  takes the whole read order when the list follows it (as after Python
  rebuilt its rows) and otherwise puts the listed participants first.
  `carried_order_agrees` is the test the math worker's PCA admission makes
  at every update: Python's next list against the chain's carried rows;
  when they part, the chain is seeded again from that update. Before it,
  `in_conv_lost` compares Python's list with its list of the previous
  update: while Python runs its in-conversation set only grows, so a lost
  participant means it rebuilt its state, and the chain is seeded again
  too. `row_order_agrees` says whether one fold's rows give Python's list
  (it is about order, not membership).
- **The class of a new seed.** "rebuilt" (Python's list lost a
  participant, or is exactly the order a rebuild from the whole history
  gives): Python's smoother and its other groupings started cold too, so
  the seed is exact from that update; `Seed::after_rebuild` takes the
  smoother's count as the cold smoother's (0 before the update's own
  step). "parted" (the orders parted with no rebuild: polls folded
  together, an update passed over, a late vote, a wrong guess): Python's
  warm state was kept, a pending switch of k the document cannot show is
  lost, and the chosen k is not certifiable for 4 updates after it.
- **What no check sees.** A Python restart that loses no in-conversation
  participant and leaves the chain's order: Python's smoother and other
  groupings start cold while the chain's stay warm. Only a reload marker
  written by Python would show it (a change to Python's writer, not made).
- **What the document does not hold.** The order of the participants
  outside `in-conv` (see above); the groupings of
  the k not chosen (they start cold); the smoother's counter (the seed
  takes the chosen k as the last best k and the choice, seen once, so the
  stored choice is held unless the smoother's own rule moves it); the
  silhouettes (none).
- **The chosen k.** The document records no k, and the engine drops a group
  that ends an update with no members, so a grouping can hold fewer groups
  than its k. Group ids are lineage ids that climb as `max(ids) + 1`
  whenever a vanished or merged group is replaced, so an id does not bound
  k: the seed takes k as the count of distinct groups in `group-clusters`
  (groups [1, 2], [0, 2] and [5, 6] each seed k = 2). A group that emptied
  at the update the document was written cannot be seen, so such a document
  seeds a k smaller than the Python engine's (groups [0, 2] left from a k
  of 3 seed k = 2; a single group seeds k = 1). The chosen k and
  the chosen groups are not certifiable for 4 updates (`GROUP_K_BUFFER`)
  after a seed, nor after the Python engine restarts (its `from_dict`
  restores no smoother, no groupings and no in-conversation set). With no
  in-conversation set carried, a restarted Python rebuilds it from the vote
  threshold and the greedy floor alone, so for a conversation with fewer
  than 15 participants over the threshold the in-conversation set and the
  base clusters can differ too.
- **Checked against the recordings** (`tests/seed_witness.rs`):
  `a_seed_from_a_stored_document_puts_a_known_agree_on_pythons_side`
  reads the public vw conversation's stored document
  (`delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/`): the comment the export
  shows most agreed with is on the wire's side as served and on agree's
  side after the seed, and this crate's PCA from the export's votes, warm
  from the seed, gives the seed's centre for every comment (largest
  difference 5.6e-16); every base centre is on the side of its members'
  projections. A seed written from the ordered engine's update n gives
  update n + 1 to the bit (18 seeded updates over three recordings). A seed written
  from the k-means recordings' update n gives update n + 1's
  in-conversation set, base clusters, the stored k's groups and the chosen
  k exactly, with every centre equal in its bits (19 seeded updates over
  four recordings); what
  the document does not hold is printed, not asserted.
- **Read from jsonb.** A job reads the document from `math_main.data`
  (jsonb), which gives back decimal text that reads back to the float the
  Python engine wrote (keys reordered, `1e-05` written `0.00001`), so
  every number is exact, except that jsonb keeps no negative zero. No later
  arithmetic changes (a seed test reads a document as jsonb returns it and
  gets the same next update), but a comparison of document floats compares
  them by value, never by their bits.

## The vote sign

Polis stores agree as -1 in its database, while exports and people use
agree = +1. This crate never sees a stored or wire number: votes come in as
a typed choice (agree, disagree or pass, `VoteChoice` of polis-contracts'
vote module, which the crate compiles in by path as
`polis_pca_kmeans::votes`, the way polis-api does), and the one conversion
into the matrix's number is `VoteChoice::semantic_value` in
`queue-rs/polis-contracts/src/votes.rs`, beside the other vote conversions.
That file is where the sign is stated; this crate states none. Inside the
matrix agree is +1, as in the Python engine.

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
no library summation, no parallel threads, no hash map (whose order is
seeded at random). The one function used beyond plus, minus, times and
divide is the square root, which every processor rounds the same way. So the
same inputs give the same bits on any machine. What keeps it that way:

- the tests in `src/order.rs`, which fail if the order changes (they use
  numbers whose sum depends on the order);
- `clippy.toml`, which refuses fused multiply-add, the clock, files, the
  network, threads and hash maps anywhere in the crate;
- the check script, which scans the source for the same things;
- two digest tests, `pca_bits_equal_on_aarch64_and_x86_64` and
  `kmeans_bits_equal_on_aarch64_and_x86_64`, which reduce every output bit
  to one number recorded on an ARM machine. An x86_64 build of the same
  tests gives the same two numbers; so far that build has run only under
  emulation on an ARM machine. The hosted check `polis-pca-kmeans` runs
  the same tests on real x86_64 hardware whenever a pull request changes
  `queue-rs`.

One detail: a sum here starts from +0.0. Starting from +0.0 or from the
first term gives a different answer only when every term is -0.0 (then +0.0
against -0.0). The PCA seeds its column means with the first row, as the
Python engine does, and starts its dot products from +0.0, as the engine
does; the fold never writes -0.0, so the case cannot arise from a vote
matrix.

## How it is checked against the Python engine

Each check runs the Python engine on a public conversation, records what it
computed, and compares. Two kinds of comparison, depending on what exists:

**Bit for bit, where Python computes in one fixed order too.**

- The fold: the vote matrix of the public vw conversation (4,683 votes;
  57 participants by 102 comments after update 1, 69 by 125 after update 2),
  every cell, row and column equal to the engine's. Also when the votes come
  in the order the engine's database poll uses (comment, then participant,
  then time), starting from the first update's order.
- The PCA: on the same two updates, the centre, the components and the
  projections equal an arithmetic-ordered build of the engine's PCA, in
  every bit (0 values differ).
- k-means, given the engine's own recorded coordinates: the base and group
  centres are the same bits (0 of 1,654 differ), and every id and member
  equal.

**Every discrete value equal, and floats within `1e-6 + 1e-4 * max(|a|, |b|)`,
against the engine as served** (its PCA's power step uses BLAS, so its
coordinates differ from this crate's in the last bits):

- The PCA alone, on vw: largest difference 1.1e-7 (in the projections).
- The silhouette, given the engine's base clusters: largest difference
  1.7e-16 against scikit-learn's.
- **The whole chain** (fold, this crate's PCA, then this crate's k-means,
  silhouette and smoother, every result carried forward, nothing recorded
  from Python fed in), on vw over 2 updates and on the public biodiversity
  conversation over 6 updates (29,802 votes; 130 to 536 participants, 103 to
  314 comments, 109 to 441 of them in the conversation, 100 base clusters
  each update). Every discrete value is equal at every update: the row
  order, the vote counts, the in-conversation set, every base cluster's id
  and members, every grouping tried, the smoother's state, the chosen number
  of groups and the chosen groups. Largest float differences: projections
  1.3e-7, base centres 1.3e-7, group centres 6.5e-8, silhouettes 2.0e-9.
  The small differences in the coordinates never moved a participant into
  another cluster on these two conversations.

## For whoever uses it next

These are facts about the inputs the crate expects; each is also said where
it applies in the code.

- **The vote counts are counted before moderation.** `KmeansInput` takes
  each participant's vote count as an input. The fold writes 0 into a
  moderated-out comment's column in every row, voted or not, so counting
  the fold's matrix would count cells nobody voted in. The counts therefore
  have their own type, `VoteCounts`, which only
  `vote_counts_before_moderation(matrix.rows(), votes)` makes from votes
  (as the engine counts, before moderation); nothing makes one from a
  matrix. The number of comments is the fold's column count, which is right
  because the fold keeps a moderated-out comment's column.
- **The carried k-means state keeps its orders.** The base clusters and
  each grouping are sorted by id, and each cluster's members are in the
  order this crate gave them; both orders change the arithmetic. A store
  that keeps the state between updates must give it back exactly as it
  was, numbers to the bit (a debug build checks the id order).
- **A tie can be decided by the last bit of a distance.** This crate rounds
  each product before adding it; the Python engine's BLAS can fuse a
  multiply and an add into one rounding. On nearly identical points that
  can send a participant to a different cluster. A unit test pins one such
  case. A comparison with Python that meets one names it as a tie (which
  update, participant and clusters, both distances in bits), after showing
  that the fused arithmetic is what tipped it; it never loosens a tolerance.
- **A stored vote that is not agree, disagree or pass must be refused** by
  whoever reads storage (the job fails, saying how many such rows there
  are), never skipped. The type the fold takes cannot hold one, and skipping
  one can drop a participant's only vote and with it their row, which moves
  every later row.
- **The order of the votes is the reader's.** The fold keeps the input's
  order for new rows and columns, and the row order seeds k-means. The
  engine's database poll returns votes by comment, then participant, then
  time, and its order depends on when its polls fell; a job reproduces the
  engine only when it reads in that order and at the same update
  boundaries.
- **The PCA result is the centre and the components only.** Which comment
  each value belongs to stays with the matrix (`matrix.cols()`;
  `PcaOutput` keeps the two together). When the Python engine writes its
  document, it puts the centre, the comment projections, the base
  clusters' `x` and `y` and the group centres on the served axis, and
  writes the components unchanged. Whoever writes a result out does the
  same through `axis::emit_axis`; whoever reads Python's document back
  goes through `axis::restore_axis` (the seed does).
- **The next update starts from this update's components, exactly.** Never
  flip their sign: a flipped start gives flipped components and mirrored
  projections, bit for bit, and the clusters carried from the last update
  end up on the wrong side. And never let them drift by even one bit: the
  calculation stops when one of its estimates repeats exactly, so one bit
  of difference in the start can make it stop one step earlier or later,
  and the result then differs in about the eighth digit. Reading them back
  from JSON is exact here, because the crate's JSON reader is set to give
  back every number exactly (serde_json's `float_roundtrip`), and a test
  holds that.
- **Which comments count as moderated out is the caller's rule.** The fold
  takes the set as given.

## Test fixtures, and where each came from

Everything under `tests/fixtures/` is public data or computed from it;
`SHA256SUMS` in each folder lists each file, and the check script holds
them.

- `vw/votes.csv`: a copy of the public vw export,
  `delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv`
  (4,683 votes, agree = +1).
- `vw/t1_*.npy`, `vw/t2_*.npy`: the vote matrix (`*_matrix`, float64, NaN
  for no vote), its participants (`*_pids`) and its comments (`*_tids`) as
  the Python engine built them from that file on 2026-11-28, from
  `delphi/polismath` at commit c8ebd865e: the export read with
  `polismath.replay.real_data.read_export_vote_rows`, the votes sorted by
  time (a stable sort), `Conversation.update_votes` called with the first
  2,341 votes (update 1) and then the remaining 2,342 (update 2), no
  moderation, `Conversation._get_clean_matrix()` saved after each; numpy
  1.26.4, pandas 2.3.3.
- `vw-pca/`: the engine's PCA results for the same two updates, on
  2026-11-28, numpy 1.26.4, one BLAS thread. `edge_*` from the engine as
  served (`delphi/polismath` at commit c8ebd865e). `ordered_*` from
  `delphi/polismath` at commit 2e834d024 (the commit's own change is a CI
  helper; what matters is the engine in its tree). Its
  `pca_kmeans_rep/pca.py` is byte-identical to the one commit 7699a207a
  introduced, with every operation in one fixed order; commit 89268496c
  later put BLAS back into the power step. So anyone can regenerate these
  files from the public history by running the engine at 2e834d024 on the
  same two updates. `t1_*` is update 1 and `t2_*` update 2: `center`, `comps`
  (components as rows), `proj` (two columns, in the matrix's row order),
  and, from the ordered run only, `t1_cold_draws` (the cold start's draws)
  and `t2_start_vectors` (update 1's components as fed to update 2).
- `numpy-pcg64/`: numpy's own random draws, made on 2026-11-28 with
  Python 3.12 and numpy 1.26.4 (the version `delphi/requirements.lock`
  pins): `seed42_random_4096.npy` is
  `np.random.default_rng(42).random(4096)`, and `seeds_random_256.npy` is
  `np.stack([np.random.default_rng(s).random(256) for s in (0, 1, 7, 4294967295)])`,
  each saved with `np.save`. Anyone can regenerate them with those two
  lines.
- `kmeans/vw.json`, `kmeans/biodiversity.json`: made on 2026-11-28 by
  running the engine's own functions (`delphi/polismath` at commit
  c8ebd865e; Python 3.12, numpy 1.26.4, pandas 2.3.3, scikit-learn 1.7.2,
  scipy 1.16.3, as `delphi/requirements.lock` pins them; one BLAS thread)
  on the vw export (two updates, as above) and on the public biodiversity
  export,
  `delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv`
  (six updates of equal size in time order, each warm from the one before),
  read the same way, no moderation. For each update they hold, every float
  as its exact bits: the projections, the vote counts, the in-conversation
  sets, the base clusters, every grouping tried, the silhouettes, the
  smoother's state and the chosen groups; and test values of
  `polismath/utils/clj_hash.py`. Each names the SHA-256 of the export it
  was made from; the chain test reads the biodiversity export where the
  repository keeps it, and the check script holds that file to that
  SHA-256.

## Tests

- `cargo test -p polis-pca-kmeans` runs everything; `-- --nocapture`
  prints the sizes of the float differences and the digests.
- `tests/witness_vw.rs`: the fold against the engine's matrices (time
  order, and the poll's order from a carried order).
- `tests/pca_witness.rs`: the PCA against the ordered build (bits), the
  engine as served (within the tolerance), numpy's draws (the cold start's
  204, then 4,096 more and four other seeds), components through JSON and
  back (bits), and the digest test.
- `tests/kmeans_witness.rs`: k-means, the silhouette and the smoother fed
  the engine's recorded coordinates and states, and the digest test.
- `tests/chain_witness.rs`: the whole chain, as above.
- `tests/seed_witness.rs`: the seed from a stored document, as above.
- `tests/repness_witness.rs`: representativeness and consensus against the
  engine's own output on the public fixtures (`tests/fixtures/repness/`,
  eight recordings): for each update, given the engine's groups, the fold must
  be the engine's matrix (rows, columns, a digest of every cell's bits), and
  `repness`, `consensus` and `repness_full` must equal the engine's with
  every float equal in its bits; both shapes of an exact consensus tie; and
  the sign self-check (the most agreed comment, counted from the export,
  reads as agreed). The battery's restart entry was not recorded and is not
  tested here.
- `tests/dependencies.rs`: the crate depends on serde and serde_json only
  (the vote module needs them), and serde_json reads numbers back exactly.
- Unit tests beside each module: the fold's rules one by one, the bounds of
  `Matrix::get` and `Matrix::row`, the fixed order of sums and dot products
  and where the start of a sum matters, the PCA's warm and cold starts and
  edge cases, k-means' ties, merges, splits and weights, the silhouette's
  order, the smoother's switching rule.
- `make check-polis-pca-kmeans` runs the format check, clippy, the tests,
  the source scan and the fixture checksums (`ci/local/polis-pca-kmeans.sh`).

## The one-update binary, `math-chain` (nothing in production runs it)

`src/bin/math-chain.rs` runs one update of this crate's chain (the fold,
the PCA and projections, the in-conversation set, the base and group
clusters, the silhouette and the k-smoother) on one JSON document read
from standard input, and writes one to standard output. It opens no
database, network or file. The certification harness under `delphi/`
(`polismath/replay/rust_producer.py`) calls it once per recorded update of
the public battery, hands each call the state the call before it wrote, and
compares what it computes with the Python engine's recording. Every vote
crosses in with its source's declared convention (the public exports:
agree = +1) and is decoded by the contracts file's own conversion; a vote
it cannot read fails the update, never skipped. It does not compute the
comment projections or comment extremity.

The source scan holds the library (everything under `src/` except
`src/bin/`) to its whole list. A binary under `src/bin/` is a harness, not
the library, and has its own, narrower rule in the same script: it may use
standard input, standard output, standard error and the process exit code
(`std::process::exit`), and nothing else the library may not (no files,
network, clock, environment or arguments, threads, other process calls or
`dbg!`). `math-chain` uses exactly those four.

## Recorded witnesses and the tie namer

`tests/fixtures/recorded/` holds the Python engine's recordings, from the
public vw export, through a change in the chosen number of groups (ten
updates, k = 2 then 3) and through comments moderated out and back in (five
updates), and the ordered engine's PCA on vw (ten updates), vw with
moderation (five) and biodiversity (six); `PROVENANCE.txt` says how each
was made and `make_recorded_witness.py` makes them. `tests/recorded_*.rs`
compare the chain with them, and `tests/tie_namer.rs` (with
`tests/support/tie_namer.rs`) says whether a different k-means assignment
is a tie decided by the last bit of a distance (fused against unfused
arithmetic) or a real difference.

The tie namer's limits: it checks the assignment rule's arithmetic on
Python's own recorded centres and rows, so it can never excuse a wrong Rust
centre, and it is wired into the k-switch and moderation witnesses only, on
Python's recorded Lloyd steps, not into the battery producer. A difference
in the chain's own end state is located only to the update and the field.
Ties it names are collected and printed, not asserted; if one occurred, the
chain test's exact comparison would still fail, so nothing passes silently.

The moderation witness records a KNOWN DEFECT of the Python engine, not an
open question: when the last moderated-out comment is moderated back in,
the engine keeps its old set (it replaces the set only when the poll's list
is not empty), so that comment's column stays zeroed. The intended rule is
the poll's list, and the Rust job uses it. The tests named `known_defect_*`
pin today's engine behaviour. When the engine's fix lands: make the
recording again; the test on the true set must then fail, and is inverted to
"no difference at any update" with the prefix dropped; the test given the
engine's kept set becomes the same test and is removed; and the test of the
engine's set asserts the set it held equals the polled set.

## What is not here

- No database: nothing here reads votes or moderation from Postgres or
  writes a result. The stored forms and the seed are here; the reader of a
  conversation's votes, the jobs that run the steps (`queue-rs/src/jobs/math`)
  and the tables that keep their bytes are not.
- The comparisons with moderated-out comments and with a change in the
  chosen number of groups are on one conversation (vw) only, and none has
  run on real x86 hardware (the x86_64 runs so far were emulated; the
  hosted check is the first on real hardware). Given the moderated-out set
  the engine held, the chain equals it; given the set the moderation poll
  reported, it differs from the fourth update on, because the engine keeps
  its last non-empty set when the poll reports none. That is a known defect
  of the engine, to be fixed there; the poll's list is the intended rule.
- No comparison with Python on a tie decided by the last bit of a distance
  (see "For whoever uses it next"); one such case is pinned as a unit test.
- The PCA is compared bit for bit with the ordered engine on 21 updates of
  two conversations (vw and biodiversity): the public battery's 87
  checkpoints have no recording from the ordered engine yet.
- The other parts of the main math (representative comments, consensus
  across groups, vote statistics) are not ported.
