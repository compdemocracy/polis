# polis-routing-draw: the draw over given weights, and nothing that computes one

## 1. What this is

Comment routing is how Polis chooses which comment a participant sees next.
A comment is drawn from the candidates with a chance proportional to its
weight. Two questions are kept apart: how a rule makes the weights, and how
one comment is drawn from weights already given. This crate holds only the
second.

It is a pure library: no route, no database, no clock, no logging and no
randomness of its own. The caller hands it the weights and a unit in [0, 1);
it hands back the comment drawn and a receipt, or a refusal saying why.

The rules that compute weights from frames and counts live in
`queue-rs/polis-routing-equation` (its README), which depends on this crate
and re-exports what is here under the same paths. The reverse is refused:
this crate depends on no `polis-routing-*` crate.

## 2. Who calls it

The vote comparison in `polis-api` uses `stored_weights_1` to compare
receipts. Its stored plan loader and draw also use this crate. Registering
a rule here leaves the set of rules enabled by the caller unchanged.

polis-api depends on this crate alone and never on the equation or plan
crate, so the code that computes routing weights is not in the web program at
all. `make check-polis-api` refuses a build in which polis-api reaches either
of them (`cargo tree` and a name scan in `ci/local/polis-api.sh`, and the
Rust test `tests/no_rule_evaluation_crate.rs`).

## 3. What it holds

- **The draws** (`src/draw.rs`, `src/floor.rs`): `stored-weights/1`, today's
  draw over the math engine's stored `comment-priorities`
  (`stored_weights_1`, `StoredWeights`, `cdf`); `uniform/1`; the stable
  draw `stable-cdf/1`; and the floor rules' draw over given parts
  (`FloorParts`, `FloorRule`, `floor_marginals`). The equation crate's
  `FloorPlan::draw` is `FloorParts::draw` over the plan's parts: one code
  path.
- **One draw from a plan** (`src/plan_draw.rs`, `StoredPlan::draw`): the
  database's candidate ids and a unit in, the comment and its receipt out, or
  a closed reason (`Fallback`) for which the caller draws today's way. The
  plan crate's `Plan::draw` is the same steps over a plan as built. A comment
  the plan holds no score for is the rule's to decide: `stored-weights/1`
  counts it as 1 (`stored_weights_1`), as today's draw does; `uniform/1`
  reads no score; the floor counts it as 1 when the plan lists it as unscored
  and refuses the draw (`needs_baseline`) when the plan does not know it
  (`floor::resolve_with`).
- **The receipt** (`Drawn`, `src/receipt.rs`): which comment was drawn, its
  chance, the rule and its complete parameters, and where the weights came
  from (`WeightProvenance`), with one canonical plain form
  (`Drawn::to_plain`, `Drawn::from_plain`).
- **The parameter and provenance types, as data** (`src/params.rs`,
  `src/registry.rs`, `src/types.rs`): every rule's parameter type, with
  its validation and canonical text, the rule registry (`RuleId`,
  `ParamSet`, `describe`, `lookup`), and the ids and refusals. A receipt
  names them; nothing here evaluates them.

## 4. What it never holds

No function that reads frames or counts or computes a weight. The name scan
in `ci/local/polis-routing-draw.sh` refuses any of these names in code under
`src/` (text inside string literals is not code): `historical_1`,
`symmetric_1`, `symmetric_2`, `symmetric_gic_1`, `symmetric_gic_2`,
`consensus`, `importance_multipliers`, `with_importance`,
`issue217_voter_weight`, and the plan crate's `Projection`, `frames` and
`Plan::build`.

## 5. The hidden items

The following helpers are `pub` but `#[doc(hidden)]` for use across crates.
None computes a weight.

- **For the equation crate only, because they make a map or a provenance that
  says a rule made the weights:**
  `StoredWeights::computed` (`src/draw.rs`; it skips `StoredWeights::new`'s
  checks), `CorrectedProvenance::from_parts` (`src/draw.rs`) and
  `HistoricalProvenance::new` (`src/params.rs`). A map or receipt made with
  them claims a provenance; the draw still depends only on the map, and
  `stored_weights_1` still refuses a non-finite, non-positive or
  over-ceiling weight. `make check-polis-api` refuses a polis-api source that
  calls any of the three.
- **For the equation crate's in-module floor test:** `floor::resolve_ids`,
  `floor::Unresolved` and `FloorParts::draw_resolved`.
- **For the plan crate's `Plan::draw`:** `plan_draw::draw_plan`.
- **For the paired plan builder** use `StoredPair::from_scores` with the
  ordered `TicketPair` values from the equation.
- **Helpers for canonical text and validation:** `registry::number`,
  `registry::exact_keys`, `params::within` and `TermParams::from_value`.

## 6. How to run the checks

```
make check-polis-routing-draw
```

This runs, in `queue-rs`: `cargo fmt --check`, `cargo clippy -D warnings`,
the tests, and three rules a reviewer can hold the crate to (review aids, not
a proof): a source scan (nothing under `src/` reaches files, the network, the
clock, the environment, threads, processes, output or global state), the name
scan of section 4, and a dependency rule read from `cargo metadata` (the
crate depends on `serde`, `serde_json` and `sha2`, from crates.io, and reaches
no `polis-routing-*` crate).

## 7. Drawing from two ticket counts

For `divisive-gic/1` the platform supplies the full canonical rule text.
`ParamSet::from_plain` returns `ParamSet::DivisiveGic1` with validated
settings, including the pinned source and model. The rule fixes
`base-counts:lag-0`. The manifest supplies a test point only.
The final parameter is required. Write `"early":"spread"` or, for
example, `"early":{"extremity":{"n":2,"r":1.0}}`. The form, component
count and scale enter the rule digest. Component rows stay with the scorer.
For extremity the platform requires n = 2 and ¼ ≤ r ≤ 4, while replay
accepts any positive component count and any finite r > 0.

`StoredPair::read(bytes, expected_source, params)` accepts
`routing-plan-stored/2` only when the stored rule text matches
`params.to_plain()` byte for byte. The same `DivisiveGicParams` supplies
the cutoff h and entry weight w. The reader checks both columns with
`TicketPair::new` and holds the pairs in ascending comment id order.

`StoredPair::draw(ids, unit, stage)` takes the same ordered eligible ids
and unit as the other draws. The caller supplies the checked difference
between the total visible and remaining counts, including passes among
the votes. Missing or negative stage gives `missing_stage`. Below h the
draw uses early tickets for every candidate. At h and above it uses later
tickets. A candidate absent from the plan gets w in either column. A
comment absent from the candidates has no interval.

Before installation, `cache::HeldPlan::read_pair` checks for an active
chain and a math tick, verifies the SHA-256 of the whole published output,
reads the pair and checks the chain key for the conversation, math label
and rule. Reserve `MAX_PREFETCH_BYTES` per row for mixed batches and
`MAX_READ_PEAK_BYTES` for reading. Use the resulting handle's charge
when installing it.

The draw uses `stable_cdf` once. The result is a transient `PairDraw`
with the chosen tid, column, probability, order and source. Fetch the
comment by `tid()`. Keep the receipt out of replies and logs. Any refusal
leaves the same candidates and unit available for the ordinary draw.
`CachedPlan::draw` without a stage still draws the original three variants
and refuses a pair.
