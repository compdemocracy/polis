# polis-math-parity

Every part of the main math that moves from the Python engine to Rust has to
be shown to give the same results as Python. This crate is the one place that
says what "the same" means and judges it. It holds four things:

- **the case**: one conversation's inputs (its votes, with the sign they are
  written in declared; its comments' moderation and meta flags; the schedule
  of updates; a sign self-check; a tier);
- **the recording**: what an engine computed for one named output at every
  update of a case, with the binding that says what made it (the engine's
  commit, the lock file's SHA-256, the platform, the BLAS library, its thread
  count);
- **the rule table**: for one output, which rule judges each part of it,
  addressed by path;
- **the comparer**: Rust's value and Python's value and a rule table in; a
  report out, with every discrete difference (its update and path), the
  largest float difference of every field, and every tie it named.

It is a library. It is a member of the `queue-rs` workspace, and one package
depends on it: the whole-document observer (polis-math-observer), a program
no production image builds. No production package compiles it.
It touches no database, it is not on the participation path, and it writes no
vote. It is pure: no files, network, clock, environment, threads or hash
maps; whoever runs it reads the files and hands it their bytes.

## The case (`polis-parity-case/1`)

```json
{"format": "polis-parity-case/1",
 "id": "made-up-small",
 "source": {"kind": "generated", "generator": "polis-math-parity/hand", "version": "1",
            "seed": 7, "params": {}},
 "source_agree": "+1",
 "votes": [[1000, 0, 0, 1], [2000, 1, 0, 1], [3000, 1, 1, 0]],
 "comments": [{"tid": 0, "moderated": 0, "is_meta": false}],
 "schedule": [{"votes": 2}, {"votes": 3, "math_tick": 2}],
 "self_check": {"tid": 0, "agrees": 2, "disagrees": 0},
 "tier": "short"}
```

- `id`: lowercase letters, digits, `.`, `_`, `-`.
- `source`: `{"kind": "public", "dataset", "file", "sha256"}` for a public
  export (the SHA-256 of the votes file the rows came from), or
  `{"kind": "generated", "generator", "version", "seed", "params"}`.
- `source_agree` is required and is one of polis-contracts' two
  declarations: `"+1"` (`SOURCE_AGREE_EXPORT`: agree is plus one, as in the
  exports, the CSV downloads and the public datasets) or `"-1"`
  (`SOURCE_AGREE_WIRE`: agree is minus one, as on the wire and, today, in
  storage, `StorageConvention::CURRENT`). It is the same field, with the same
  two values, as the `math-chain` binary's input in polis-pca-kmeans.
- `votes`: rows `[created_ms, pid, tid, vote]` (the `math-chain` input's
  order), the number in the declared sign. Each row is decoded once, through
  polis-contracts' `StorageConvention::decode` with the declared number, into
  a typed `VoteChoice`; a null or any other number refuses the whole case. In
  memory a case holds `VoteChoice`s, never numbers. Writing a case encodes
  them back in its declared sign.
- `comments`: each comment's `moderated` (the comments table's `mod`: one of
  minus one, 0 or 1) and `is_meta`.
- `schedule`: one entry per update. `votes` is how many rows, in file order,
  the engine has seen (file order is the order rows arrive in; it need not be
  time order). `math_tick`, when the output depends on the tick, is given
  here, never read from a clock. `comments`, when present, replaces the
  case's comment flags from that update on (a comment moderated out and back
  in is two cuts).
- `self_check`: one comment and how many of the case's rows on it agree and
  disagree, counted every row, from a source other than the rows (for an
  export, its comments file; for a generated case, the generator). A case
  whose rows give the two counts swapped is refused as flipped; any other
  disagreement is refused as not matching; a self-check with equal counts is
  refused because it could not see a flip. Only a case whose every row is a
  pass (or that has none) may leave it out.
- `tier`: `short` (checked in, run by the short check) or `long` (held by
  SHA-256, run by command); decided by size.

A case's identity is the SHA-256 of its file's bytes. `Case::to_json` writes
the same bytes for the same case. `Case::from_export_votes_csv` builds a case
from a public export's votes file (time order with a stable sort, seconds to
milliseconds, as the Python replay reads them).

## The recording (`polis-parity-recording/1`)

```json
{"format": "polis-parity-recording/1",
 "output": "kmeans",
 "case": {"id": "made-up-small", "sha256": "<SHA-256 of the case file>"},
 "binding": {"engine_commit": "<40-digit commit>", "lock_sha256": "<SHA-256 of the lock file>",
             "platform": "x86_64-linux-glibc2.39", "blas": "openblas 0.3.27 Haswell", "threads": 1},
 "updates": [{"in-conv": [0, 1]}, {"in-conv": [0, 1, 2]}]}
```

- `output`: lowercase letters, digits and `-`, starting with a letter.
- `updates`: one value per update of the case's schedule, in order, in the
  output's own shape. `Recording::check_against` refuses a recording whose
  case id or case SHA-256 is not the case's, or whose update count is not the
  schedule's.
- A float that is not finite is written as the string `"NaN"`,
  `"Infinity"` or `"-Infinity"` (JSON has no number for it; Python's
  `json.dumps` writes a bare `NaN`, which no JSON reader accepts). The
  recording maker converts; `compare::float` writes a Rust float that way.

## The rule table (`polis-parity-rules/1`)

```json
{"format": "polis-parity-rules/1",
 "output": "kmeans",
 "default": {"rule": "exact"},
 "rules": [
   {"path": "/proj/*/*", "rule": "float", "abs": 1e-6, "rel": 1e-4, "relative_to": "larger"},
   {"path": "/base_clusters", "rule": "set_of_sets", "members": "members"}]}
```

A path is a JSON Pointer in which a segment `*` stands for any one key or
index. A part is judged by the most specific entry of its own length that
matches it (a literal segment beats `*`, the earlier segment first), else by
its parent's rule, else by `default`. The rules:

| Rule | Judges |
|---|---|
| `exact` | same keys, lengths, leaf types (`3` is not `3.0`) and values; decimals by their bits, so `-0.0` is not `0.0` |
| `float` | the structure and leaf types as `exact`; numbers within `abs + rel * scale`, the scale the larger magnitude (`larger`) or Python's (`python`); a non-finite float is never within |
| `set_of_sets` | an array of member lists (or of objects with a `members` key), the same sets in any order; only membership is judged |
| `tie_aware_order` | an array ordered by the number at `key` in each element: Python's order cut into runs of exactly equal key; each run holds the same elements on both sides, in any order (a reordering is reported as a tie, not a difference); the order between runs is exact |
| `same_leaf_type` | the structure, and each leaf's type; no values |
| `no_non_finite` | the structure, and no non-finite float on either side; no values |

Named tolerances: `Tolerance::REPLAY` (`1e-6 + 1e-4 * max(|rust|, |python|)`,
the replay witnesses' rule in polis-pca-kmeans), `Tolerance::GEOMETRY`
(`1e-6 + 1e-2 * |python|`) and `Tolerance::COUNTED` (`1e-6 + 1e-4 * |python|`),
the production comparison's two classes. A tolerance is never set from Rust's
output.

## The report

`compare(table, rust, python)` judges one update; `compare_updates` every
update of a case (an update on one side only is a difference). The report is
plain JSON for a run folder:

```json
{"output": "kmeans", "updates": 2,
 "differences": [{"update": 1, "path": "/proj/3/0", "kind": "over_tolerance",
                  "difference": 0.001, "allowed": 1.0e-6, "rust": "0.25", "python": "0.251"}],
 "floats": {"/proj/*/*": {"values": 400, "bits_differ": 390, "max_abs": 1.3e-7,
                          "max_abs_at": {"update": 1, "path": "/proj/17/1"}, "max_rel": 4.1e-7, "over": 0}},
 "ties": []}
```

`report.agrees()` is the verdict: no difference at all. Ties are listed
beside the differences, never in place of one.

## Generated cases (`src/generate.rs`, the `parity-gen` binary)

The hard conversation shapes, made by a seeded generator: every one a
`polis-parity-case/1` file whose `source` is
`{"kind": "generated", "generator": "polis-math-parity/generate", "version": "1", "seed": <seed>, "params": {"comments", "density_ppm", "participants", "shape"}}`.
Generated data is made up; no row comes from any conversation.

| Shape (`generated-<shape>`) | Participants x comments, density | What it is |
|---|---|---|
| `zero-votes` | 0 x 5 | no votes: the empty conversation |
| `one-participant` | 1 x 8, every cell | one participant, every comment |
| `one-comment` | 20 x 1, every cell | one comment, every participant |
| `one-participant-one-comment` | 1 x 1 | one vote |
| `all-passes` | 20 x 10, 50% | every row a pass (no self-check) |
| `constant-column` | 30 x 12, 50% | everyone agrees with comment 0 |
| `voted-on-everything` | 40 x 30, 20% | participant 0 voted on every comment |
| `everyone-on-everything` | 30 x 20, every cell | the dense case |
| `ties-everywhere` | 11 x 6, every cell | five identical participants who agree with everything, four who disagree, two who pass (exactly between them); every comment the same column |
| `moderated-out` | 30 x 16, 50% | a quarter of the comments out, a quarter in |
| `all-moderated-out` | 20 x 8, 60% | every comment out |
| `moderated-out-and-back-in` | 25 x 10, 60% | comment 0 in, out, then in again: three cuts |
| `meta-comments` | 30 x 15, 50% | every fifth comment a meta comment |
| `revotes` | 40 x 25, 40% | a fifth of the cells voted again, later, with another choice |
| `equal-time-opposite-votes` | 30 x 20, 40% | some cells voted twice at the same time, opposite choices |
| `out-of-order-commits` | 30 x 20, 50% | adjacent rows swapped: file order is not time order |
| `few-comments-few-participants` | 12 x 6, 70% | fewer than 7 comments and 15 participants |
| `very-sparse` | 1,200 x 800, 0.23% | the largest real conversation's density |
| `very-dense` | 60 x 40, 60% | |
| `largest-real-shape` | 18,416 x 9,030, 0.23% | long tier: parameters only, made by command |
| `bg2050-shape` | 7,973 x 7,730, 1.68% | long tier: parameters only, made by command |

The modelled shapes put each participant in one of three opinion groups and
give each comment a lean per group; a cell holds a vote with the shape's
density, the group's lean three times in four. Rows arrive in a shuffled
order, one second apart from 2024-01-01T00:00:00Z. The schedule has three
updates (a third, two thirds and all of the rows). The rows are written in
storage's sign and declare `source_agree: "-1"`; the self-check is the
comment whose agrees and disagrees differ most.

Determinism: integer arithmetic only, on a SplitMix64 stream seeded from the
SHA-256 of `"polis-math-parity/generate:1:<seed>:<case id>"`, so a case
depends on its own identity alone and the same seed gives the same bytes on
every machine. A short case (at most 1,000,000 participant-by-comment cells)
is checked in at the default seed under `tests/fixtures/generated/`, with
`SHA256SUMS`; `tests/generated_fixtures.rs` makes every one again and
compares the bytes. A long case is made by command and held by its SHA-256.

```sh
parity-gen list                     # id, tier, participants, comments, density (ppm)
parity-gen case very-sparse         # one case file on standard output
parity-gen case very-dense --seed 2 --participants 200 --comments 80
parity-gen case largest-real-shape > largest-real-shape.json   # long tier
parity-gen sums                     # the SHA256SUMS of the short cases
```

To make the checked-in files again (after a change of the generator, which
is a new `GENERATOR_VERSION`), from `queue-rs/`:

```sh
cargo build --locked -p polis-math-parity --bin parity-gen
D=polis-math-parity/tests/fixtures/generated
for id in $(target/debug/parity-gen list | awk -F'\t' '$2=="short"{print $1}'); do
  target/debug/parity-gen case "$id" > "$D/$id.json"
done
target/debug/parity-gen sums > "$D/SHA256SUMS"
```

## How a later piece adds an output

1. Write the output's Rust result in the shape the recording uses (the
   Python engine's own keys where it has them), floats through
   `compare::float`.
2. Write its rule table (in Rust with `RuleTable::new(...).with(path, rule)`,
   or as a `polis-parity-rules/1` file), from the rule the math's parity
   map gives that output. Never widen a tolerance to make a case pass: a
   disagreement goes in the report and is brought back.
3. Add `tests/<output>.rs`: for each short case, read the case and its
   recording (`tests/fixtures/<output>/`, with a `SHA256SUMS` listing every
   file; the check below holds it), `check_against`, run the Rust, and
   `assert!(report.agrees())`, printing the report first.

`tests/chain.rs` is the worked example: polis-pca-kmeans' chain comparison
(fold, PCA, projections, k-means, silhouette and k-smoother over the public
vw and biodiversity exports) re-expressed through this crate, with the same
verdict and tolerances as that crate's `chain_witness.rs`.

Nothing is included across crates or from outside queue-rs, and no test
compiles a fixture in: the public exports are copied into
`tests/fixtures/real-data/`, polis-pca-kmeans' two k-means recordings into
`tests/fixtures/chain/`, the server's vote-declaration fixtures into
`tests/fixtures/vote-declaration/` and the routing test's recordings into
`tests/fixtures/from-rust-document/`; the tests read every fixture at run time
(`tests/support/fixtures.rs`, from `CARGO_MANIFEST_DIR`, refusing a file whose
SHA-256 is not its folder's `SHA256SUMS` line), and `tests/copies.rs` holds
each copy to its original (an original under delphi/ or server/ only when
that folder is there; otherwise the tests pass and name the originals they
could not compare).

The vote types are polis-contracts' vote module as polis-pca-kmeans compiles
it, re-exported (`pub use polis_pca_kmeans::votes`); the module's own unit
tests run where they always have (polis-contracts, polis-api,
polis-pca-kmeans), and `tests/votes.rs` holds the module as this crate
reaches it to the same fixtures, read from the copies.

## The routing weights test (`tests/from_rust_document.rs`)

The routing weights job's plans from a Rust-written math document against
the plans from the Python engine's own document, update by update (what it
holds is in the file's own header). It lives here, not in polis-math-routing,
because a test's dependency there would change that crate's manifest, which
the routing job hashes into the code identity every job records; this crate
is one nothing depends on. So this crate has dev-dependencies on
polis-math-outputs, polis-math-routing, polis-routing-plan and
polis-routing-draw (workspace crates only), and none of those crates gains a
dependency of any kind.

## The document verdict (`src/document_verdict.rs`)

`document_verdict::judge(python, rust, pairing)` takes the Python engine's
whole stored math document and the Rust's document of the same update (two
`serde_json::Value`s) and a `Pairing` (`Formed`, or `Refused` with the
reason the caller has: the inputs, the moderation, the size), and returns a
`Judged`:

- `verdict`: `identical` (same keys, types, array order and values, a float
  by its binary64 bits, signed zero included; object key order not read),
  `within_bounds` (not identical, every rule holds), `differs` (the first
  failing rule and its field, written only in the fixed list of the
  document's own names, `FIELD_NAMES`, and `*` for every id, position or
  other key) or `not_compared` (no valid pair, with the reason, and null for
  every fact, every maximum and the count of failures; a `Refused` pair is
  not read at all);
- `facts`: each true or false on a compared pair: every participant's group or
  unassigned status in each copy of the groups; each group's ordered
  representative comments with direction and best-agree marker;
  `consensus.agree` and `consensus.disagree` in order; the base clusters'
  id order, member sets and counts, the groups' references to them and the
  vote columns. Each fact is read from the failures found: false exactly
  when a failure of its rule is listed, whichever comparison found it;
- `maxima`: the largest absolute difference of each numeric family over
  every number compared, integers and floats alike, null where the ids do
  not align completely or an integer meets a float outside a bounded family
  (only the families the design names carry a bound);
- outside the bounded families every value is compared in its exact JSON
  type and value: an integer equals only an integer, a float only a float,
  an id or a count is an integer and a set of ids a list of integers; the
  one written exception is `FLOAT_FORM_ID`
  (`repness_full.group_repness.*.*.group_id`), which Python stores as an
  integral float and the Rust's writer copies, so the same integral float
  on both sides is the same id there;
- `priorities`: `not_compared`, its own result;
- `to_value()`: all of it as JSON with fixed names and no data.

The rules, the bounds and what is not compared are in the module's own
documentation. Ties have no exemption. It makes no claim about what any
client shows. Its tests (`tests/document_verdict.rs`) hold one case per
rule, Python's whole document at the 589 updates of the public replay
recordings (`tests/fixtures/math-document-replay/`), and pairs formed from
files: Python's stored documents of the writer's recordings and of the
readers' cases (`tests/fixtures/document-verdict/`) against the Rust's
documents of the same updates, built by the writer's chain in the test.

## How to run the check

```sh
make check-polis-math-parity
```

It runs `ci/local/polis-math-parity.sh`: format, clippy, this crate's tests,
the source scan (nothing in `src/` outside `src/bin/` reaches files,
network, clock, environment, threads, processes, output, global state or an
unordered hash map; `parity-gen` reads its arguments and writes standard
output, and nothing else), the fixture checksums (this crate's `tests/fixtures/*/SHA256SUMS`, and
its copies, in `tests/fixtures/chain/`, of the two polis-pca-kmeans recordings `tests/chain.rs`
reads), and the
dependents rule (the one package that depends on this crate is the observer,
polis-math-observer, by a normal dependency; any other edge fails), and
this crate's own dependency rule (normal dependencies polis-pca-kmeans,
serde, serde_json and sha2 only; dev-dependencies workspace crates only). It needs
the pinned Rust and Python 3; no Docker, no database.

## Decisions this crate made where the design left them open

- Rows of a case are `[created_ms, pid, tid, vote]`, as the `math-chain`
  binary reads them, and `source_agree` is that binary's field with its two
  values.
- A case always carries its rows inline (a public case names the export file
  and its SHA-256 as its source, and `Case::from_export_votes_csv` builds one
  from the export), so a case is one self-contained file held by one SHA-256.
- The sign self-check counts every row on its comment (the export's comments
  file counts them the same way, revotes included), and is required unless
  every row is a pass.
- A cut is a prefix of the rows in file order, with an optional tick and an
  optional replacement of the comment flags.
- A non-finite float is a string in both formats.
- `exact` compares decimals by their bits; `set_of_sets` judges membership
  only; `tie_aware_order` matches elements of a run by their exact value.
- A binding's commit is the full 40-digit commit.
