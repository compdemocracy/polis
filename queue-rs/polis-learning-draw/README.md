# In-memory comparison of comment lotteries

The functions in this crate have no authority to change a participant's offer. The caller must set `mode` to `Mode::Shadow`. The default setting is `Mode::Off`. Comparisons require a preloaded snapshot of comments bound to a separately verified generation, five distinct earlier responses and a bounded eligible set supplied by the caller. They do no training, network I/O or persistence.

The protected rules leave the normalized weight of each protected candidate unchanged. The caller marks comments with unknown eligibility metadata, unknown counts, fewer than twenty responses or metadata status as protected. A missing history row declines the comparison. The caller keeps the original draw on every refusal.

* `ShadowInput::plan` requires rows for every candidate when computing a learned distribution.
* `ShadowInput::reserve` preserves the probability of each missing candidate and scores only represented, unprotected comments. The maximum policy gives the remaining mass to the highest-utility choices. The guarded policy compares two ordinary draws and accepts a better challenger half the time. Both support at most 64 candidates.
* `pair::challenge` handles a single comparison using two candidates. This path requires the caller to draw the second candidate independently with replacement from the unprotected mass and ensure that missing rows are protected before the draw.

For a supported candidate, the projected answer probabilities weight three possible updates. Their value is the expected squared change in forecasts across a fixed set of 32 probes. Predicted answers never count as votes. A proposal affects which recorded answer an experiment would observe.

## Checks

Run `make check-polis-learning-draw` from the repository root for formatting, Clippy and all tests, including the allocation test. The check also verifies that the crate's only direct dependency is `sha2` from crates.io, used to verify snapshots and bind response counts to them.
