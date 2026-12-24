//! The routing weights job's plans from a math document the Rust writer
//! produced (`polis_math_outputs::document`) against the plans from the
//! Python engine's own document for the same update, stated as what is true
//! of them: what does not read the PCA geometry is equal by its bits; a
//! weight that reads it is equal within a bound set just above the largest
//! difference measured; the order of comments by weight is the same wherever
//! it is not a near tie; and the share of draws whose comment would differ
//! is measured and held under a ceiling.
//!
//! **Why not every bit.** The weights read each comment's extremity, which
//! comes from the PCA's components, and the components differ in their last
//! bits. `every_difference_between_the_plans_comes_from_the_pca_components`
//! shows, on every recorded update, that the plans' inputs differ in nothing
//! else: every other part of the capture a plan reads is equal by bits, each
//! document's geometry follows from its own components, and Python's
//! components through the chain this test runs give Python's plans byte for byte.
//! Why the components differ is not shown: the one arithmetic difference in
//! the code of the power step is its summation order (the Rust PCA adds in
//! one written order; the Python engine's `_power_iteration`,
//! `delphi/polismath/pca_kmeans_rep/pca.py`, is a BLAS product whose order is
//! the BLAS kernel's and differs between CPUs), but the matrices are not
//! compared here and no summation order has been shown to give Python's
//! components to the bit. Neither side is the reference for those bits.
//!
//! **What is held first, on each side alone.** Before one writer's plan is
//! compared with the other's: each document's comment projection, extremity
//! and priorities must follow from its own components by their bits
//! (`own_chain`: no plan reads the components, so a component its geometry
//! does not follow from is found there or nowhere); and each stored plan must
//! pass what the job checks of a plan against its own capture before it
//! stores it, and be the bytes its capture builds (`own_input`). A stored
//! weight one bit away from its own capture is refused there, though it is
//! well inside the bound on the comparison between writers.
//!
//! **What runs.** For every recorded update of the document recordings
//! (copies in `tests/fixtures/from-rust-document/`, each read at run time
//! and checked against its SHA-256 there; the originals are
//! `polis-math-outputs/tests/fixtures/document/`: 90 updates
//! of eleven cases, made by the Python poller from public exports and small
//! made-up conversations), the Python document is the recording's, and the
//! Rust document is written by `polis_math_outputs::document` from the
//! whole chain run on the same votes and moderation polls (the chain
//! `polis-math-outputs/tests/document_witness.rs` runs; only the wall-clock
//! `math_tick` field is passed through from Python, as there). Each document is turned into the routing
//! capture exactly as `capture::ROUTING_CAPTURE_SQL` builds it from a
//! `math_main` row (the seven keys; `pca` with only `comment-extremity`;
//! each base cluster's members as zeros), read by `RoutingCapture::from_row`,
//! and the step's computation is run on it for each rule the job builds:
//! `decode::frames`, `Plan::build`, `to_stored`, read back with
//! `StoredPlan::read`; the facts and run record fields the step stores are
//! taken as `step::RoutingStep` takes them.
//!
//! **What must be equal by bits.** The refusal, when one refuses; the rule
//! digest; the plan's kind; every comment id both ways, and which are
//! `null` or `false`; the floor's unscored, excluded and meta lists and its
//! share; the comments a draw is made over; the stored facts but the three
//! that hash the whole capture (`math_tick`, T, `last_vote_timestamp`, the
//! counts, whether there is a map); and a meta comment's weight, which reads
//! no geometry (`7 ** 2`). Where the two captures are the same bytes, the
//! plans are the same bytes, and so are the capture digest, source id and
//! plan source.
//!
//! **What is measured.** Every other weight, within `WEIGHT_BOUND` of
//! Python's (relative); the order by weight, required wherever neither
//! document has the two weights within the bound of each other; and, for a
//! unit drawn uniformly from [0, 1) over the plan's own comments in id order
//! (a participant who has voted on none), the share of units for which the
//! two plans' draws (the running sums of `polis_routing_draw::cdf`) choose
//! different comments, under `PICK_CEILING`. On the lists a vote reply draws
//! over (the comments a participant has not voted on, by creation), the
//! change in each comment's chance of being shown and in any set's is
//! measured and held under what the weight bound allows.
//!
//! **What is not run here.** The capture statement itself, the admission,
//! the queue and the stored rows need a database: `polis-math-routing/tests/run.rs`'s
//! `published_stored_weights_reach_the_vote_reply` (`--features
//! jobs-integration`) runs them on Python-shaped rows. The vote reply's own
//! comparison (`polis-api` `routing_weights::replies`, `for_draw`) is
//! crate-private there; this test checks the two values it compares.
//!
//! No vote is written; the votes are read from the public exports through
//! the vote convention module (`export_votes` decodes with the export's
//! convention).
//!
//! **Why it is here.** This test lives in the parity crate, which no package
//! depends on, so that the crates it reaches (the routing job's, the math
//! outputs) gain no dependency of any kind for it: the routing job's own
//! manifest is part of its built-in code identity.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use polis_math_outputs::comment_geometry::{CommentGeometry, project_comments};
use polis_math_outputs::document::{
    DocumentInputs, EmptyContract, Json, Moderation, Object, document,
};
use polis_math_outputs::priorities::{
    CommentPriorities, comment_priorities, comment_priorities_of,
};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{GroupVotes, Tallies, tallies};
use polis_math_routing::capture::RoutingCapture;
use polis_math_routing::decode;
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, KmeansState, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{GroupId, Repness, repness, unfold_groups};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, Vote, fold, pca, project};
use polis_routing_draw::{
    CommentId, FloorParams, StoredBody, StoredPlan, StoredWeight, StoredWeights, floor_marginals,
};
use polis_routing_plan::{Plan, RuleConfig, SourceLimits};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The label the rows are read under (made up; the same for both).
const LABEL: &str = "prod";

/// The rules the job builds today.
fn rules() -> [RuleConfig; 3] {
    [
        RuleConfig::StoredWeights1,
        RuleConfig::Uniform1,
        RuleConfig::SymmetricGicFloor2(FloorParams::default()),
    ]
}

/// This test's fixtures: copies inside this crate (`PROVENANCE.txt` there
/// names each original), read at run time, never compiled in.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("from-rust-document")
}

/// The lowercase hex SHA-256 of `data`.
fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A fixture's text, by its name in `fixtures()`, refused unless its
/// SHA-256 is the one `SHA256SUMS` there lists for it.
#[allow(clippy::disallowed_methods)]
fn read(name: &str) -> String {
    let dir = fixtures();
    let at =
        |p: &PathBuf| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let sums = at(&dir.join("SHA256SUMS"));
    let listed = sums
        .lines()
        .find_map(|l| {
            l.split_once("  ")
                .filter(|(_, n)| *n == name)
                .map(|(d, _)| d)
        })
        .unwrap_or_else(|| panic!("{name}: not listed in SHA256SUMS"));
    let text = at(&dir.join(name));
    assert_eq!(
        sha256_hex(text.as_bytes()),
        listed,
        "{name}: not the copy SHA256SUMS lists"
    );
    text
}

/// A public export's rows as votes, in time order (stable): the reader of
/// `polis-pca-kmeans/tests/support/recorded.rs`. Public exports are agree =
/// +1; the convention's decoder is given the export's declared agree value,
/// so no sign is converted by arithmetic here.
fn export_votes(csv: &str) -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, choice) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut votes: Vec<Vote> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            assert_eq!(cells.len(), header.len(), "a row with a comma inside");
            Vote {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                choice: export.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                created: cells[time].parse::<i64>().unwrap() * 1000,
            }
        })
        .collect();
    votes.sort_by_key(|v| v.created);
    votes
}

/// The cases: (name, the votes, the recording). All eleven recordings.
fn cases() -> Vec<(&'static str, String, String)> {
    let vw = "2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv";
    let bio = "2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv";
    let degenerate = |f: &str| f.to_owned();
    let recording = |f: &str| read(&format!("{f}.json"));
    [
        ("vw-10", vw.to_owned()),
        ("vw-moderation-5", vw.to_owned()),
        ("biodiversity-6", bio.to_owned()),
        ("battery-vw-single-cut", vw.to_owned()),
        ("battery-vw-every-vote-56", vw.to_owned()),
        ("zero-votes", degenerate("zero-votes.csv")),
        (
            "zero-then-two-base-clusters",
            degenerate("two-base-clusters.csv"),
        ),
        ("one-participant", degenerate("one-participant.csv")),
        ("one-comment", degenerate("one-comment.csv")),
        ("one-base-cluster", degenerate("one-base-cluster.csv")),
        ("two-base-clusters", degenerate("two-base-clusters.csv")),
    ]
    .into_iter()
    .map(|(name, csv)| (name, read(&csv), recording(name)))
    .collect()
}

fn get<'a>(v: &'a Json, key: &str) -> &'a Json {
    match v {
        Json::Object(o) => o.get(key).unwrap_or_else(|| panic!("no {key}")),
        _ => panic!("not an object looking for {key}"),
    }
}

fn arr(v: &Json) -> &[Json] {
    match v {
        Json::Array(a) => a,
        _ => panic!("not an array: {v:?}"),
    }
}

fn int(v: &Json) -> i64 {
    match v {
        Json::Int(i) => *i,
        _ => panic!("not an integer: {v:?}"),
    }
}

fn text(v: &Json) -> &str {
    match v {
        Json::Str(s) => s,
        _ => panic!("not a string: {v:?}"),
    }
}

/// The recorder's form back to a value: `{"o": [[k, v], ...]}` an object in
/// that order, `{"f": hex}` a float by its bits.
fn decode_recorded(v: &Json) -> Json {
    match v {
        Json::Object(o) if o.len() == 1 && o.get("o").is_some() => Json::Object(
            arr(get(v, "o"))
                .iter()
                .map(|e| {
                    let e = arr(e);
                    (text(&e[0]).to_owned(), decode_recorded(&e[1]))
                })
                .collect::<Object>(),
        ),
        Json::Object(o) if o.len() == 1 && o.get("f").is_some() => Json::Float(f64::from_bits(
            u64::from_str_radix(text(get(v, "f")), 16).unwrap(),
        )),
        Json::Object(_) => panic!("an object the recorder does not write: {v:?}"),
        Json::Array(a) => Json::Array(a.iter().map(decode_recorded).collect()),
        other => other.clone(),
    }
}

fn tids(v: &Json) -> BTreeSet<Tid> {
    arr(v)
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect()
}

/// Python's update_moderation on the poll it was given: each set replaced
/// only by a poll that names some.
fn moderate(m: &mut Moderation, poll: &Json) {
    if matches!(poll, Json::Null) {
        return;
    }
    let kept = |previous: &BTreeSet<Tid>, polled: BTreeSet<Tid>| {
        if polled.is_empty() {
            previous.clone()
        } else {
            polled
        }
    };
    m.mod_out = kept(&m.mod_out, tids(get(poll, "mod_out_tids")));
    m.mod_in = kept(&m.mod_in, tids(get(poll, "mod_in_tids")));
    m.meta = kept(&m.meta, tids(get(poll, "meta_tids")));
    let ptpts: BTreeSet<Pid> = arr(get(poll, "mod_out_ptpts"))
        .iter()
        .map(|p| Pid(i32::try_from(int(p)).unwrap()))
        .collect();
    if !ptpts.is_empty() {
        m.mod_out_ptpts = ptpts;
    }
    m.applied = true;
}

/// One recorded update: both documents as the text the writer stores, and
/// the row's other columns.
struct Update {
    at: String,
    zid: i32,
    /// The row's `math_tick` column: the publisher's tick, one atom for both
    /// writers (here the recording's update number).
    tick: i64,
    /// The poller's `last_updated`: the newest vote's time.
    last_updated: i64,
    python: Value,
    rust: Value,
    /// What the priorities read besides the extremity, as Rust's chain had
    /// them: the previous update's group votes (none on a chain's first
    /// update), the meta comments and the moderated matrix's rows.
    previous: Option<BTreeMap<GroupId, GroupVotes>>,
    meta: BTreeSet<Tid>,
    n_rows: usize,
    /// The comments each participant has voted on in this update's votes
    /// (any choice, pass included: `votes_latest_unique`, which the vote
    /// reply's candidates leave out), and the comments moderated out.
    voted: BTreeMap<Pid, BTreeSet<Tid>>,
    mod_out: BTreeSet<Tid>,
}

/// Every update of one case, with the Rust document written by the crate's
/// chain from the same votes and polls.
fn updates(name: &str, csv: &str, recording: &str) -> Vec<Update> {
    let rec: Json = serde_json::from_str(recording).unwrap();
    assert_eq!(
        sha256_hex(csv.as_bytes()),
        text(get(&rec, "votes_csv_sha256")),
        "{name}: the CSV is the one the recording was made from"
    );
    let votes = export_votes(csv);
    assert_eq!(votes.len() as i64, int(get(&rec, "n_votes")), "{name}");
    let zid = int(get(&rec, "zid"));
    let statement = read("pc-zerovote-01-empty.json");
    let contract = EmptyContract::from_statement(&statement).unwrap();
    let mut out = Vec::new();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut held: Option<Tallies> = None;
    let mut moderation = Moderation::default();
    for tick in arr(get(&rec, "ticks")) {
        let u = int(get(tick, "tick"));
        let at = format!("{name} update {u}");
        let python = decode_recorded(get(tick, "document"));
        let python_text = python.to_python_json().unwrap();
        if sha256_hex(python_text.as_bytes()) != text(get(tick, "encoded_sha256")) {
            println!(
                "RE-ENCODED {at}: Python's document written again is {} bytes, the engine's {}",
                python_text.len(),
                int(get(tick, "encoded_bytes"))
            );
        }
        let prefix = &votes[..usize::try_from(int(get(tick, "n_votes_so_far"))).unwrap()];
        moderate(&mut moderation, get(tick, "poll"));
        let last_updated = prefix.iter().map(|v| v.created).max().unwrap_or(0);
        let matrix = fold(&order, prefix, &moderation.mod_out);
        let raw = fold_raw(&order, prefix);
        let previous = held.as_ref().map(|h| h.priority_group_votes.clone());
        let n_rows = matrix.n_rows();
        let this_pca: Pca;
        let kmeans: KmeansOutput;
        let rep: Option<Repness>;
        let t: Tallies;
        let geometry: CommentGeometry;
        let priorities: CommentPriorities;
        if prefix.is_empty() {
            this_pca = pca(&matrix, &[]);
            kmeans = KmeansOutput {
                state: state.clone(),
                silhouettes: Default::default(),
                chosen_k: None,
                group_clusters: Vec::new(),
            };
            rep = None;
            t = Tallies::default();
            geometry = CommentGeometry::default();
            priorities = CommentPriorities::default();
        } else {
            let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
            this_pca = pca(&matrix, start);
            let proj: Vec<(Pid, Point)> = matrix
                .rows()
                .iter()
                .copied()
                .zip(project(&matrix, &this_pca))
                .collect();
            let counts = vote_counts_before_moderation(matrix.rows(), prefix);
            kmeans = kmeans_update(
                &KmeansInput {
                    proj: &proj,
                    vote_counts: &counts,
                    n_comments: matrix.n_cols(),
                },
                &state,
            );
            let groups =
                unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters).unwrap();
            rep = Some(repness(&matrix, &groups, &moderation.mod_out).unwrap());
            t = tallies(&raw, &kmeans).unwrap();
            geometry = project_comments(&this_pca).unwrap();
            priorities = comment_priorities(held.as_ref(), &geometry, &moderation.meta, &matrix);
            if priorities.keeps_this_update_s_group_votes() {
                held = Some(t.clone());
            }
        }
        let Json::Object(py) = &python else {
            panic!("{at}: the document is not an object")
        };
        let inputs = DocumentInputs {
            zid,
            raw: &raw,
            pca: &this_pca,
            geometry: &geometry,
            kmeans: &kmeans,
            repness: rep.as_ref(),
            tallies: &t,
            priorities: &priorities,
            moderation: &moderation,
            arrival_order: matrix.cols(),
            last_updated,
            math_tick: int(py.get("math_tick").unwrap()),
            empty_contract: &contract,
        };
        let written = document(&inputs).unwrap_or_else(|e| panic!("{at}: {e}"));
        out.push(Update {
            at,
            zid: i32::try_from(zid).unwrap(),
            tick: u,
            last_updated,
            python: serde_json::from_str(&python_text).unwrap(),
            rust: serde_json::from_str(&written.to_python_json()).unwrap(),
            previous,
            meta: moderation.meta.clone(),
            n_rows,
            voted: prefix.iter().fold(BTreeMap::new(), |mut voted, v| {
                voted
                    .entry(v.pid)
                    .or_insert_with(BTreeSet::new)
                    .insert(v.tid);
                voted
            }),
            mod_out: moderation.mod_out.clone(),
        });
        if !prefix.is_empty() {
            order = matrix.into_order();
            previous_pca = Some(this_pca);
            state = kmeans.state;
        }
    }
    out
}

/// What `capture::ROUTING_CAPTURE_SQL` builds from a `math_main` document,
/// as JSON text: the seven keys (a key the document lacks is null), `pca`
/// with only `comment-extremity`, and `base-clusters` with only `id` and
/// `members`, each members list a list of zeros of its length (a value of
/// another type passed on as stored).
fn projection(doc: &Value) -> String {
    let d = doc.as_object().expect("a document is an object");
    let key = |k: &str| d.get(k).cloned().unwrap_or(Value::Null);
    let base = match d.get("base-clusters") {
        Some(Value::Object(b)) => {
            let members = match b.get("members") {
                Some(Value::Array(ms)) => Value::Array(
                    ms.iter()
                        .map(|m| match m {
                            Value::Array(a) => Value::Array(vec![json!(0); a.len()]),
                            other => other.clone(),
                        })
                        .collect(),
                ),
                other => other.cloned().unwrap_or(Value::Null),
            };
            json!({"id": b.get("id").cloned().unwrap_or(Value::Null), "members": members})
        }
        other => other.cloned().unwrap_or(Value::Null),
    };
    let extremity = d
        .get("pca")
        .and_then(|p| p.get("comment-extremity"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "group-votes": key("group-votes"),
        "pca": {"comment-extremity": extremity},
        "tids": key("tids"),
        "meta-tids": key("meta-tids"),
        "comment-priorities": key("comment-priorities"),
        "group-clusters": key("group-clusters"),
        "base-clusters": base,
    })
    .to_string()
}

/// The row's `last_vote_timestamp` column as the Python writer sets it
/// (`math_writer.write_conv_updates`): the document's `lastVoteTimestamp`,
/// or the conversation's `last_updated` when that is null.
fn last_vote_timestamp(doc: &Value, last_updated: i64) -> i64 {
    match doc.get("lastVoteTimestamp") {
        None | Some(Value::Null) => last_updated,
        Some(v) => v.as_i64().expect("lastVoteTimestamp is an integer"),
    }
}

/// The capture the job reads from one row: its tick, its T, and the
/// database time, the same for both.
fn capture(u: &Update, doc: &Value, tick: i64) -> RoutingCapture {
    RoutingCapture::from_row(
        u.zid,
        LABEL,
        tick,
        last_vote_timestamp(doc, u.last_updated),
        Some(1_700_000_000_000 + tick),
        &projection(doc),
    )
    .unwrap_or_else(|e| panic!("{}: {e}", u.at))
}

/// What the job stores from one capture under one rule: the plan's stored
/// form read back, or the refusal; the facts and run record fields; and
/// whether the stored form is its own capture's plan (`own_input`).
struct Built {
    plan: Result<(Vec<u8>, StoredPlan), String>,
    stored: Value,
    own: Result<(), String>,
}

/// `step::RoutingStep::score_single`'s computation, through the same public
/// functions, and the facts and run record fields it takes.
fn build(c: &RoutingCapture, rule: &RuleConfig) -> Built {
    let limits = SourceLimits::default();
    let mut stored = json!({
        "capture_sha256": c.digest(),
        "source_id": c.source_id(),
        "math_tick": c.math_tick(),
        "t": c.t(),
    });
    let plan = decode::frames(c, rule, &limits)
        .map_err(|r| format!("routing_frames_{}", decode::refusal_name(&r)))
        .and_then(|frames| Plan::build(&frames, rule).map_err(|r| format!("routing_plan_{r:?}")))
        .map(|plan| {
            let bytes = plan.to_stored();
            let back = StoredPlan::read(&bytes).expect("the stored form reads back");
            assert_eq!(back.source(), plan.source());
            (bytes, back)
        });
    let own = match &plan {
        Ok((bytes, _)) => own_input(c, rule, bytes).map(|_| ()),
        Err(_) => Ok(()),
    };
    if let Ok((_, back)) = &plan {
        stored["plan_source"] = json!(back.source().as_str());
        match back.body() {
            StoredBody::StoredWeights { map, entries } => {
                stored["weights"] = json!(entries);
                stored["stored_map"] = json!(map.is_some());
                stored["last_vote_timestamp"] = json!(c.t());
            }
            StoredBody::Uniform => {}
            StoredBody::Floor(f) => {
                stored["weights"] = json!(f.scored().len());
                stored["unscored"] = json!(f.unscored().len());
                stored["excluded"] = json!(f.excluded().len());
            }
        }
    }
    Built { plan, stored, own }
}

/// A stored plan held against the capture it is said to be built from, on
/// its own, before it is compared with the other writer's: what the job
/// checks before it stores a plan (`step.rs`, `score_single` and
/// `matches_priorities`: the stored form reads back; its rule digest is
/// the rule's and its source the plan's; for stored weights, its source and
/// its map's are the frames', and every stored weight is the capture's
/// priority for that comment by its bits, every comment once), and what this
/// test adds for every rule: the bytes are the bytes a fresh build from the
/// same capture writes. The job refuses the first set
/// (`routing_stored_form_*`, `routing_stored_weights_mismatch`); it has no
/// counterpart of the last, so a floor or uniform plan whose stored bytes
/// were changed after its build is refused only here.
fn own_input(c: &RoutingCapture, rule: &RuleConfig, bytes: &[u8]) -> Result<StoredPlan, String> {
    let frames = decode::frames(c, rule, &SourceLimits::default())
        .map_err(|r| format!("routing_frames_{}", decode::refusal_name(&r)))?;
    let plan = Plan::build(&frames, rule).map_err(|r| format!("routing_plan_{r:?}"))?;
    let back = StoredPlan::read(bytes).map_err(|r| format!("routing_stored_form_{}", r.name()))?;
    if back.rule_digest() != &rule.digest() || back.source() != plan.source() {
        return Err("routing_stored_form_differs".into());
    }
    if let StoredBody::StoredWeights { map, entries } = back.body()
        && (back.source() != frames.source()
            || map.as_ref().is_some_and(|m| m.source() != back.source())
            || !matches_priorities(c, map.as_ref(), *entries))
    {
        return Err("routing_stored_weights_mismatch".into());
    }
    if plan.to_stored() != bytes {
        return Err("not the bytes its own capture builds".into());
    }
    Ok(back)
}

/// `step.rs`'s `matches_priorities`, as it is: every stored weight is the
/// capture's own `comment-priorities` entry for that comment, a number by
/// its bits, `null` as null, `false` as false, and the map has as many
/// entries as the capture; no map only for a capture whose priorities are
/// null.
fn matches_priorities(
    capture: &RoutingCapture,
    map: Option<&StoredWeights>,
    entries: usize,
) -> bool {
    match (capture.field("comment-priorities"), map) {
        (Some(Value::Null), None) => entries == 0,
        (Some(Value::Object(values)), Some(map)) => {
            values.len() == entries
                && map.entries().all(|(id, weight)| {
                    match (values.get(&id.get().to_string()), weight) {
                        (Some(Value::Null), StoredWeight::Null)
                        | (Some(Value::Bool(false)), StoredWeight::False) => true,
                        (Some(Value::Number(n)), StoredWeight::Number(x)) => {
                            n.as_f64().map(f64::to_bits) == Some(x.to_bits())
                        }
                        _ => false,
                    }
                })
        }
        _ => false,
    }
}

/// The largest relative difference measured between a weight from Rust's
/// document and the same weight from Python's, over every recorded update
/// and rule (a weight that reads the geometry; on macOS on Apple silicon
/// and on Linux), and the bound the comparison holds them to, just above it.
const MEASURED_WEIGHT: f64 = 1.1506132331608671e-7;
const WEIGHT_BOUND: f64 = 1.2e-7;
/// The largest share of uniformly random draws measured to choose another
/// comment from Rust's plan than from Python's, and the ceiling it is held
/// under.
const MEASURED_PICK: f64 = 1.352603850573314e-7;
const PICK_CEILING: f64 = 1.4e-7;

/// A rule's name, as its plain text names it.
fn rule_name(rule: &RuleConfig) -> String {
    let v: Value = serde_json::from_str(&rule.to_plain()).unwrap();
    v["rule"].as_str().unwrap().to_owned()
}

/// The stored facts that hash the whole capture: equal only where the two
/// captures are the same bytes.
const HASHED: [&str; 3] = ["capture_sha256", "source_id", "plan_source"];

/// `C_LIBRARY_SQUARES` of the comment priorities test
/// (`polis-math-outputs/tests/priorities_witness.rs`), copied row for row so
/// that nothing outside this crate is read: (x, x * x, macOS's pow(x, 2),
/// glibc's pow(x, 2)) in their bits. When that table changes, copy it again.
const C_LIBRARY_SQUARES: [(u64, u64, u64, u64); 7] = [
    (
        0x400f_8ff1_200f_9eb6,
        0x402f_216a_a845_ba27,
        0x402f_216a_a845_ba26,
        0x402f_216a_a845_ba27,
    ),
    (
        0x3fff_7235_224c_c169,
        0x400e_e6de_8d61_5361,
        0x400e_e6de_8d61_5360,
        0x400e_e6de_8d61_5361,
    ),
    (
        0x3ff3_b3ae_877f_6e16,
        0x3ff8_42a0_5a56_3043,
        0x3ff8_42a0_5a56_3042,
        0x3ff8_42a0_5a56_3043,
    ),
    (
        0x3fe5_c176_de6f_a2fc,
        0x3fdd_94fb_4f0e_6e15,
        0x3fdd_94fb_4f0e_6e14,
        0x3fdd_94fb_4f0e_6e15,
    ),
    (
        0x3fd8_aa79_f14c_34d1,
        0x3fc3_0343_1b66_c8d7,
        0x3fc3_0343_1b66_c8d6,
        0x3fc3_0343_1b66_c8d7,
    ),
    (
        0x4007_0e56_207d_491e,
        0x4020_9ca2_3af8_557d,
        0x4020_9ca2_3af8_557e,
        0x4020_9ca2_3af8_557d,
    ),
    (
        0x4000_ab4f_cbc2_4237,
        0x4011_5dc9_d2b5_d2f7,
        0x4011_5dc9_d2b5_d2f7,
        0x4011_5dc9_d2b5_d2f6,
    ),
];

/// `C_LIBRARY_SQUARES` as rows.
fn c_library_squares() -> Vec<[u64; 4]> {
    let rows: Vec<[u64; 4]> = C_LIBRARY_SQUARES
        .iter()
        .map(|&(x, square, macos, glibc)| [x, square, macos, glibc])
        .collect();
    for [x, _, macos, glibc] in &rows {
        assert_ne!(macos, glibc, "a measured row of {x:#018x} is a difference");
    }
    rows
}

/// Is a weight that differs one of the measured pairs, on the one platform
/// they were measured for? Python's (the recording, glibc) must be the
/// row's glibc value and Rust's the row's macOS value.
fn allowed(rust: f64, python: f64, table: &[[u64; 4]]) -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && table
            .iter()
            .any(|&[_, _, macos, glibc]| python.to_bits() == glibc && rust.to_bits() == macos)
}

fn bits(x: f64) -> String {
    format!("{x:e} ({:#018x})", x.to_bits())
}

/// One stored weight as the draw reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    Number(f64),
    Null,
    False,
}

/// What one stored plan holds, as the comparison reads it.
#[derive(Clone, Debug)]
struct Held {
    kind: &'static str,
    /// Each comment the plan weighs, in ascending id, with its weight: a
    /// stored-weights plan's map, a floor's scored comments.
    weights: Vec<(u32, Slot)>,
    /// A floor's unscored, excluded and meta comments.
    lists: Vec<(&'static str, Vec<u32>)>,
    /// A floor's share, by its bits.
    share: Option<u64>,
    /// The comments a participant who has voted on none is drawn over, in
    /// ascending id (the order the candidates' query gives, by creation),
    /// and each one's draw weight as the plan's draw computes it.
    candidates: Vec<u32>,
    draw: Vec<f64>,
}

/// The plan's parts, and its draw weights: for stored weights the legacy
/// mapping of `stored_weights_1` (absent, `null`, `false` and 0 count 1);
/// for the floor `draw_stored_floor`'s resolution (a scored comment its
/// weight, an unscored one 1, an excluded one left out) and then
/// `floor_marginals`; for uniform none (every comment counts 1 in both).
fn held(plan: &StoredPlan) -> Held {
    match plan.body() {
        StoredBody::StoredWeights { map, .. } => {
            let weights: Vec<(u32, Slot)> = map
                .iter()
                .flat_map(|m| m.entries())
                .map(|(id, w)| {
                    let slot = match w {
                        StoredWeight::Number(x) => Slot::Number(x),
                        StoredWeight::Null => Slot::Null,
                        StoredWeight::False => Slot::False,
                    };
                    (id.get(), slot)
                })
                .collect();
            Held {
                kind: "stored-weights",
                candidates: weights.iter().map(|(id, _)| *id).collect(),
                draw: weights.iter().map(|(_, w)| legacy(*w)).collect(),
                weights,
                lists: Vec::new(),
                share: None,
            }
        }
        StoredBody::Uniform => Held {
            kind: "uniform",
            weights: Vec::new(),
            lists: Vec::new(),
            share: None,
            candidates: Vec::new(),
            draw: Vec::new(),
        },
        StoredBody::Floor(f) => {
            let ids = |v: &[CommentId]| v.iter().map(|i| i.get()).collect::<Vec<_>>();
            let mut candidates: Vec<CommentId> = f
                .scored()
                .iter()
                .map(|(i, _)| *i)
                .chain(f.unscored().iter().copied())
                .filter(|i| !f.excludes(*i))
                .collect();
            candidates.sort();
            let base: Vec<f64> = candidates
                .iter()
                .map(|i| f.weight(*i).unwrap_or(1.0))
                .collect();
            let draw = if base.is_empty() {
                Vec::new()
            } else {
                floor_marginals(f.floor_share(), &base)
                    .expect("the floor's marginals of a stored plan")
                    .draw_weights()
                    .to_vec()
            };
            Held {
                kind: "floor",
                weights: f
                    .scored()
                    .iter()
                    .map(|(i, w)| (i.get(), Slot::Number(*w)))
                    .collect(),
                lists: vec![
                    ("unscored", ids(f.unscored())),
                    ("excluded", ids(f.excluded())),
                    ("meta", ids(f.meta())),
                ],
                share: Some(f.floor_share().to_bits()),
                candidates: candidates.iter().map(|i| i.get()).collect(),
                draw,
            }
        }
    }
}

/// `stored_weights_1`'s mapping of one stored value to its draw weight.
fn legacy(w: Slot) -> f64 {
    match w {
        Slot::Number(x) if x != 0.0 => x,
        _ => 1.0,
    }
}

/// The parts of two plans that read no geometry, by bits: the kind, the
/// comment ids both ways, which are `null` or `false`, the floor's lists
/// and share, and the comments drawn over.
fn check_exact(at: &str, p: &Held, r: &Held) -> Result<(), String> {
    if r.kind != p.kind {
        return Err(format!("{at}: a {} plan, Python's {}", r.kind, p.kind));
    }
    let pm: BTreeMap<u32, Slot> = p.weights.iter().copied().collect();
    let rm: BTreeMap<u32, Slot> = r.weights.iter().copied().collect();
    if let Some(id) = pm.keys().find(|id| !rm.contains_key(id)) {
        return Err(format!("{at}: comment {id} is in Python's weights only"));
    }
    if let Some(id) = rm.keys().find(|id| !pm.contains_key(id)) {
        return Err(format!("{at}: comment {id} is in Rust's weights only"));
    }
    for (id, pw) in &pm {
        let rw = rm[id];
        if matches!(pw, Slot::Number(_)) != matches!(rw, Slot::Number(_))
            || (!matches!(pw, Slot::Number(_)) && *pw != rw)
        {
            return Err(format!("{at}: comment {id}: rust {rw:?}, python {pw:?}"));
        }
    }
    for ((what, rl), (_, pl)) in r.lists.iter().zip(&p.lists) {
        if rl != pl {
            return Err(format!(
                "{at}: {what} comments\n  rust   {rl:?}\n  python {pl:?}"
            ));
        }
    }
    if r.share != p.share {
        return Err(format!("{at}: the floor's share"));
    }
    if r.candidates != p.candidates {
        return Err(format!(
            "{at}: the comments drawn over\n  rust   {:?}\n  python {:?}",
            r.candidates, p.candidates
        ));
    }
    Ok(())
}

/// The relative difference of two weights: `|r - p| / max(|p|, |r|)`, 0
/// when both are 0.
fn relative(p: f64, r: f64) -> f64 {
    let scale = p.abs().max(r.abs());
    if scale == 0.0 {
        0.0
    } else {
        (r - p).abs() / scale
    }
}

/// How the weights of one pair of plans compared.
#[derive(Clone, Debug, Default)]
struct WeightStats {
    compared: usize,
    meta: usize,
    differ: usize,
    max_abs: f64,
    max_rel: f64,
    at_max: String,
}

/// The weights, after `check_exact`: a value that is not finite is refused
/// first, on either side; a meta comment's weight must be Python's by its
/// bits; every other must be within `bound` of Python's, relatively.
fn check_weights(
    at: &str,
    p: &Held,
    r: &Held,
    meta: &BTreeSet<u32>,
    bound: f64,
) -> Result<WeightStats, String> {
    for (who, side) in [("rust", r), ("python", p)] {
        for (id, w) in &side.weights {
            if let Slot::Number(x) = w
                && !x.is_finite()
            {
                return Err(format!(
                    "{at}: {who}'s weight of comment {id} is not finite: {x}"
                ));
            }
        }
    }
    let mut s = WeightStats::default();
    for ((id, pw), (rid, rw)) in p.weights.iter().zip(&r.weights) {
        if id != rid {
            return Err(format!("{at}: comment {rid}, Python's {id}"));
        }
        let (Slot::Number(pv), Slot::Number(rv)) = (*pw, *rw) else {
            continue;
        };
        s.compared += 1;
        if meta.contains(id) {
            s.meta += 1;
            if pv.to_bits() != rv.to_bits() {
                return Err(format!(
                    "{at}: the weight of meta comment {id} reads no geometry and must be Python's by its bits:\n  rust   {}\n  python {}",
                    bits(rv),
                    bits(pv)
                ));
            }
            continue;
        }
        if pv.to_bits() != rv.to_bits() {
            s.differ += 1;
        }
        let rel = relative(pv, rv);
        s.max_abs = s.max_abs.max((rv - pv).abs());
        if rel > s.max_rel {
            s.max_rel = rel;
            s.at_max = format!("{at}, comment {id}: rust {}, python {}", bits(rv), bits(pv));
        }
        if rel > bound {
            return Err(format!(
                "{at}: the weight of comment {id} is past the bound: relative difference {rel:e}, bound {bound:e} (the largest measured {MEASURED_WEIGHT:e})\n  rust   {}\n  python {}",
                bits(rv),
                bits(pv)
            ));
        }
    }
    Ok(s)
}

/// How the order by weight of one pair of plans compared.
#[derive(Clone, Debug, Default)]
struct OrderStats {
    pairs: usize,
    /// Pairs whose two weights are within the bound of each other in either
    /// document: either order is accepted.
    near: usize,
    python_ties: usize,
    rust_ties: usize,
    /// Pairs ordered differently, an exact tie on one side only included.
    differ: usize,
}

fn within(a: f64, b: f64, bound: f64) -> bool {
    (a - b).abs() <= bound * a.abs().max(b.abs())
}

/// The order of every pair of numeric weights, after `check_exact`: where
/// neither document has the two within `bound` of each other, Rust's must
/// order them as Python's does, strictly. A pair within the bound in either
/// document (an exact tie is) may come in either order; it is counted.
fn check_order(at: &str, p: &Held, r: &Held, bound: f64) -> Result<OrderStats, String> {
    let numbers = |h: &Held| -> Vec<(u32, f64)> {
        h.weights
            .iter()
            .filter_map(|(id, w)| match w {
                Slot::Number(x) => Some((*id, *x)),
                Slot::Null | Slot::False => None,
            })
            .collect()
    };
    let (pn, rn) = (numbers(p), numbers(r));
    let mut s = OrderStats::default();
    for (i, (&(a, pa), &(_, ra))) in pn.iter().zip(&rn).enumerate() {
        for (&(b, pb), &(_, rb)) in pn.iter().zip(&rn).skip(i + 1) {
            s.pairs += 1;
            let (po, ro) = (pa.partial_cmp(&pb), ra.partial_cmp(&rb));
            s.python_ties += usize::from(po == Some(Ordering::Equal));
            s.rust_ties += usize::from(ro == Some(Ordering::Equal));
            s.differ += usize::from(po != ro);
            if within(pa, pb, bound) || within(ra, rb, bound) {
                s.near += 1;
                continue;
            }
            if po != ro {
                return Err(format!(
                    "{at}: comments {a} and {b} are ordered differently by weight, and neither document has them within the bound ({bound:e}) of each other:\n  rust   {ra:e} {rb:e}\n  python {pa:e} {pb:e}"
                ));
            }
        }
    }
    Ok(s)
}

/// The draw's interval boundaries for a list of draw weights: the running
/// sums in order from +0.0, as `polis_routing_draw::cdf` adds them, each over
/// the total. A unit `u` chooses the first position whose boundary is above
/// `u` (the draw's first running sum above `u * total`).
fn boundaries(draw: &[f64]) -> Vec<f64> {
    let mut total = 0.0f64;
    let mut sums = Vec::with_capacity(draw.len());
    for w in draw {
        total += w;
        sums.push(total);
    }
    sums.iter().map(|c| c / total).collect()
}

fn chosen(boundaries: &[f64], unit: f64) -> usize {
    boundaries.partition_point(|c| *c <= unit)
}

/// For a unit drawn uniformly from [0, 1): the share of units for which the
/// two lists of draw weights (the same comments in the same order) choose
/// different positions, and the summed shift of their boundaries (which is
/// that share when no boundary passes another's neighbour).
fn pick_difference(p: &[f64], r: &[f64]) -> (f64, f64) {
    if p.is_empty() {
        return (0.0, 0.0);
    }
    let (bp, br) = (boundaries(p), boundaries(r));
    let shift = bp
        .iter()
        .zip(&br)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f64, |s, x| s + x);
    let mut cuts: Vec<f64> = bp
        .iter()
        .chain(&br)
        .copied()
        .filter(|c| *c < 1.0)
        .chain([0.0, 1.0])
        .collect();
    cuts.sort_by(f64::total_cmp);
    cuts.dedup();
    let mut share = 0.0f64;
    for w in cuts.windows(2) {
        let (x, y) = (w[0], w[1]);
        let mid = x + (y - x) / 2.0;
        if chosen(&bp, mid) != chosen(&br, mid) {
            share += y - x;
        }
    }
    (share, shift)
}

fn check_pick(at: &str, share: f64, shift: f64, ceiling: f64) -> Result<(), String> {
    if !(share <= ceiling && shift <= ceiling) {
        return Err(format!(
            "{at}: one draw in {:.3e} would choose another comment (summed boundary shift {shift:e}), the ceiling {ceiling:e} (the largest measured {MEASURED_PICK:e})",
            1.0 / share
        ));
    }
    Ok(())
}

/// The stored facts but the three that hash the capture, equal; where the
/// two captures are the same bytes, every fact and the stored bytes.
fn check_facts(
    at: &str,
    p: &Built,
    r: &Built,
    same_capture: bool,
    bytes: Option<(&[u8], &[u8])>,
) -> Result<(), String> {
    let strip = |b: &Built| {
        let mut s = b.stored.clone();
        for k in HASHED {
            s.as_object_mut().unwrap().remove(k);
        }
        s
    };
    if strip(r) != strip(p) {
        return Err(format!(
            "{at}: what the job stores\n  rust   {}\n  python {}",
            r.stored, p.stored
        ));
    }
    if same_capture {
        if r.stored != p.stored {
            return Err(format!("{at}: the same capture, other stored facts"));
        }
        if let Some((pb, rb)) = bytes
            && pb != rb
        {
            return Err(format!("{at}: the same capture, other stored bytes"));
        }
    }
    Ok(())
}

/// The meta comments both documents name: the same set, or a difference.
/// (The list's order is not read by any plan: the Python engine writes its
/// set's iteration order, the Rust writer ascending.)
fn meta_ids(at: &str, python: &Value, rust: &Value) -> Result<BTreeSet<u32>, String> {
    let ids = |d: &Value| -> Vec<u32> {
        d.get("meta-tids")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|t| u32::try_from(t.as_i64().unwrap()).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (p, r): (BTreeSet<u32>, BTreeSet<u32>) = (
        ids(python).into_iter().collect(),
        ids(rust).into_iter().collect(),
    );
    if p != r {
        return Err(format!("{at}: meta-tids\n  rust   {r:?}\n  python {p:?}"));
    }
    Ok(p)
}

/// What one update under one rule measured.
#[derive(Clone, Debug, Default)]
struct Measured {
    at: String,
    weights: WeightStats,
    order: OrderStats,
    share: f64,
    shift: f64,
    plans: usize,
}

/// Both documents of one update compared under one rule: what was measured,
/// or the first assertion that fails.
fn compare_rule(
    u: &Update,
    rust_doc: &Value,
    rust_tick: i64,
    rule: &RuleConfig,
) -> Result<Measured, String> {
    let python_capture = capture(u, &u.python, u.tick);
    let rust_capture = capture(u, rust_doc, rust_tick);
    let at = format!("{} {}", u.at, rule_name(rule));
    let p = build(&python_capture, rule);
    let r = build(&rust_capture, rule);
    // Each plan against its own capture first, as the job holds it before it
    // stores the plan: only then is one writer's plan compared with the
    // other's.
    for (who, b) in [("Python's", &p), ("Rust's", &r)] {
        if let Err(e) = &b.own {
            return Err(format!(
                "{at}: {who} stored plan is not its own capture's plan ({e}); the job refuses it, and it is not compared"
            ));
        }
    }
    let same = rust_capture.canonical_bytes() == python_capture.canonical_bytes();
    let mut m = Measured {
        at: at.clone(),
        ..Measured::default()
    };
    let ((pb, pp), (rb, rp)) = match (&p.plan, &r.plan) {
        (Err(pe), Err(re)) if pe == re => {
            check_facts(&at, &p, &r, same, None)?;
            return Ok(m);
        }
        (Err(pe), Err(re)) => return Err(format!("{at}: refused as {re}, Python's as {pe}")),
        (Ok(_), Err(re)) => return Err(format!("{at}: refused as {re}, Python's built")),
        (Err(pe), Ok(_)) => return Err(format!("{at}: built, Python's refused as {pe}")),
        (Ok(p), Ok(r)) => (p, r),
    };
    m.plans = 1;
    if rp.rule_digest() != pp.rule_digest() {
        return Err(format!("{at}: rule digest"));
    }
    check_facts(&at, &p, &r, same, Some((pb.as_slice(), rb.as_slice())))?;
    let (ph, rh) = (held(pp), held(rp));
    check_exact(&at, &ph, &rh)?;
    let meta = meta_ids(&at, &u.python, rust_doc)?;
    m.weights = check_weights(&at, &ph, &rh, &meta, WEIGHT_BOUND)?;
    m.order = check_order(&at, &ph, &rh, WEIGHT_BOUND)?;
    let (share, shift) = pick_difference(&ph.draw, &rh.draw);
    check_pick(&at, share, shift, PICK_CEILING)?;
    m.share = share;
    m.shift = shift;
    Ok(m)
}

/// The two values the stored-weights vote reply compares, from one row: the
/// result's (`facts.math_tick`, `facts.last_vote_timestamp`), which the step
/// takes from the capture, and the post-commit read of the same row's
/// columns (`array[math_tick, last_vote_timestamp]`).
fn reply_check(u: &Update, doc: &Value, tick: i64) -> ((i64, i64), (i64, i64)) {
    let c = capture(u, doc, tick);
    let b = build(&c, &RuleConfig::StoredWeights1);
    let facts = (
        b.stored["math_tick"].as_i64().unwrap(),
        b.stored["last_vote_timestamp"]
            .as_i64()
            .unwrap_or_else(|| panic!("{}: no stored weights were built", u.at)),
    );
    (facts, (tick, last_vote_timestamp(doc, u.last_updated)))
}

fn all_updates() -> Vec<Update> {
    cases()
        .iter()
        .flat_map(|(name, csv, rec)| updates(name, csv, rec))
        .collect()
}

/// Every float of a document's value, in order (an object by its keys).
fn floats(v: Option<&Value>) -> Vec<(String, f64)> {
    fn walk(path: String, v: &Value, out: &mut Vec<(String, f64)>) {
        match v {
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(format!("{path}[{i}]"), x, out);
                }
            }
            Value::Object(o) => {
                for (k, x) in o {
                    walk(format!("{path}.{k}"), x, out);
                }
            }
            Value::Number(n) => out.push((path, n.as_f64().unwrap())),
            other => panic!("{path}: not a number: {other}"),
        }
    }
    let mut out = Vec::new();
    if let Some(v) = v {
        walk(String::new(), v, &mut out);
    }
    out
}

fn pca_of<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.get("pca").and_then(|p| p.get(key))
}

/// The quantities a stored weight is computed from, in the order each is
/// computed from the one before: the column means, the components, each
/// comment's projection, its extremity, its priority.
const STAGES: [&str; 5] = [
    "center",
    "comps",
    "comment-projection",
    "comment-extremity",
    "comment-priorities",
];

fn stage<'a>(doc: &'a Value, name: &str) -> Option<&'a Value> {
    if name == "comment-priorities" {
        doc.get(name)
    } else {
        pca_of(doc, name)
    }
}

/// How one stage differs between the two documents: (values, differing,
/// largest absolute difference, largest relative difference).
fn stage_difference(at: &str, name: &str, p: &Value, r: &Value) -> (usize, usize, f64, f64) {
    let (pv, rv) = (floats(stage(p, name)), floats(stage(r, name)));
    let (pk, rk): (Vec<&String>, Vec<&String>) = (
        pv.iter().map(|x| &x.0).collect(),
        rv.iter().map(|x| &x.0).collect(),
    );
    assert_eq!(rk, pk, "{at}: {name} has other entries");
    let mut d = (pv.len(), 0, 0.0f64, 0.0f64);
    for ((_, a), (_, b)) in pv.iter().zip(&rv) {
        if a.to_bits() != b.to_bits() {
            d.1 += 1;
            d.2 = d.2.max((a - b).abs());
            d.3 = d.3.max(relative(*a, *b));
        }
    }
    d
}

/// A document's components as the chain reads them: the column means (the
/// document serves them on the served axis; negated back) and the two
/// components. None for an update with no PCA.
fn components(doc: &Value) -> Option<Pca> {
    let center: Vec<f64> = floats(pca_of(doc, "center")).iter().map(|x| -x.1).collect();
    if center.is_empty() {
        return None;
    }
    let comps = pca_of(doc, "comps")?
        .as_array()?
        .iter()
        .map(|c| floats(Some(c)).iter().map(|x| x.1).collect())
        .collect();
    Some(Pca { center, comps })
}

/// The document with what follows from `pca` through the crate's chain put
/// in place of its own geometry: the comment projection and extremity
/// (`project_comments`) and the priorities (`comment_priorities_of`, from that
/// extremity and what Rust's chain had besides it: the previous group votes,
/// the meta comments and the rows; `tids` from the document). With `squares`
/// (Python's document, on macOS on Apple silicon), a priority that differs
/// from the document's by one of the C library's measured squares keeps the
/// document's value and is counted. Everything else in the document is kept.
fn rechain(
    u: &Update,
    doc: &Value,
    pca: &Pca,
    squares: Option<&[[u64; 4]]>,
) -> Result<(Value, usize), String> {
    let at = &u.at;
    let geometry = project_comments(pca).map_err(|e| format!("{at}: {e:?}"))?;
    let mut out = doc.clone();
    out["pca"]["comps"] = json!(pca.comps);
    out["pca"]["comment-projection"] = json!(geometry.served_projection());
    out["pca"]["comment-extremity"] = json!(geometry.extremity);
    let cols: Vec<Tid> = doc["tids"]
        .as_array()
        .ok_or_else(|| format!("{at}: no tids"))?
        .iter()
        .map(|t| Tid(i32::try_from(t.as_i64().unwrap()).unwrap()))
        .collect();
    let priorities = comment_priorities_of(
        u.previous.as_ref(),
        &geometry.extremity,
        &u.meta,
        &cols,
        u.n_rows,
    );
    let mut counted = 0;
    match (priorities.written(), out.get_mut("comment-priorities")) {
        (Some(ours), Some(Value::Object(theirs))) => {
            if ours.len() != theirs.len()
                || ours.keys().any(|t| !theirs.contains_key(&t.0.to_string()))
            {
                return Err(format!("{at}: the priorities' comments"));
            }
            for (t, x) in ours {
                let slot = theirs.get_mut(&t.0.to_string()).unwrap();
                let y = slot
                    .as_f64()
                    .ok_or_else(|| format!("{at}: priority {t:?}"))?;
                if x.to_bits() != y.to_bits() && squares.is_some_and(|s| allowed(*x, y, s)) {
                    counted += 1;
                    continue;
                }
                *slot = json!(x);
            }
        }
        (None, None | Some(Value::Null)) => {}
        _ => return Err(format!("{at}: priorities written on one side only")),
    }
    Ok((out, counted))
}

/// The geometry a capture reads, in the order each is computed from the
/// one before.
const CHAINED: [&str; 3] = [
    "comment-projection",
    "comment-extremity",
    "comment-priorities",
];

/// Does a document's geometry follow from its own components? Its comment
/// projection, extremity and priorities must be, by their bits, what
/// `rechain` gives from its own components (Python's: but for the measured
/// squares on macOS, counted). Held for both documents before any plan from
/// them is compared: the plans read the extremity and priorities, never the
/// components, so a component that its own geometry does not follow from is
/// found here or nowhere.
fn own_chain(
    u: &Update,
    who: &str,
    doc: &Value,
    squares: Option<&[[u64; 4]]>,
) -> Result<usize, String> {
    let Some(pca) = components(doc) else {
        return Ok(0);
    };
    if u.n_rows == 0 {
        return Ok(0);
    }
    let (chained, counted) = rechain(u, doc, &pca, squares)?;
    for name in CHAINED {
        let (a, b) = (floats(stage(doc, name)), floats(stage(&chained, name)));
        if a.len() != b.len() {
            return Err(format!("{}: {who}'s {name} has other entries", u.at));
        }
        if let Some(((k, x), (_, y))) = a
            .iter()
            .zip(&b)
            .find(|((_, x), (_, y))| x.to_bits() != y.to_bits())
        {
            return Err(format!(
                "{}: {who}'s {name}{k} does not follow from its own components: the document {}, its components give {}",
                u.at,
                bits(*x),
                bits(*y)
            ));
        }
    }
    Ok(counted)
}

/// Both documents of one update: each held to its own components
/// (`own_chain`), then compared under every rule (`compare_rule`).
fn compare_update(
    u: &Update,
    rust_doc: &Value,
    rust_tick: i64,
    squares: &[[u64; 4]],
) -> Result<Vec<Measured>, String> {
    own_chain(u, "Python", &u.python, Some(squares))?;
    own_chain(u, "Rust", rust_doc, None)?;
    rules()
        .iter()
        .map(|rule| compare_rule(u, rust_doc, rust_tick, rule))
        .collect()
}

/// What a plan reads of a capture besides the geometry (the extremity and
/// the priorities): the group votes, the comment ids, the meta comments (a
/// set: no plan reads their order), each group cluster's id and members and
/// the base clusters' ids and sizes.
fn read_but_geometry(doc: &Value) -> Value {
    let mut c: Value = serde_json::from_str(&projection(doc)).unwrap();
    c["pca"] = Value::Null;
    c["comment-priorities"] = Value::Null;
    if let Some(m) = c["meta-tids"].as_array_mut() {
        m.sort_by_key(Value::as_i64);
    }
    if let Some(gs) = c["group-clusters"].as_array_mut() {
        for g in gs.iter_mut().filter_map(Value::as_object_mut) {
            g.retain(|k, _| k == "id" || k == "members");
        }
    }
    c
}

/// What is shown of why the plans differ, on every recorded update. (1)
/// Every part of the capture a plan reads besides the geometry is equal by
/// bits between the two documents, so the plans' inputs differ only in the
/// comment extremity and priorities. (2) In each document those follow, by
/// their bits, from its own components through the crate's chain
/// (`own_chain`; Python's but for the measured squares). (3) From Python's
/// own components the chain gives Python's capture and Python's stored
/// plans under every rule byte for byte, the floor's group calculation
/// included, on every update with a PCA and so on every update where the
/// plans differ. (4) Where the documents differ at all, the column means and
/// the comment ids are equal and the first differing quantity is the
/// components. So every difference between the plans comes from the
/// components. **Not shown here: why the components differ.** The code's one
/// arithmetic difference in the power step is the summation order (Python's
/// BLAS product, Rust's written order: the file's first paragraph), but the
/// matrices themselves are not compared here (equal column means do not
/// make equal matrices) and no Rust summation order has been shown to give
/// Python's components to the bit.
#[test]
fn every_difference_between_the_plans_comes_from_the_pca_components() {
    let updates = all_updates();
    assert_eq!(updates.len(), 90);
    let table = c_library_squares();
    assert_eq!(table.len(), 7, "the measured squares");
    let mut worst: [(f64, f64, String); 5] = Default::default();
    let (mut differing, mut chained, mut replayed, mut squares) = (0, 0, 0, 0);
    let mut centres = 0;
    for u in &updates {
        let (p, r) = (&u.python, &u.rust);
        // (1)
        assert_eq!(
            read_but_geometry(r),
            read_but_geometry(p),
            "{}: what a plan reads besides the geometry",
            u.at
        );
        centres += usize::from(r.get("group-clusters") != p.get("group-clusters"));
        // (4)
        assert_eq!(r.get("tids"), p.get("tids"), "{}: the comment ids", u.at);
        let diffs: Vec<_> = STAGES
            .iter()
            .map(|s| stage_difference(&u.at, s, p, r))
            .collect();
        assert_eq!(diffs[0].1, 0, "{}: the column means differ", u.at);
        let differs = match diffs.iter().position(|d| d.1 > 0) {
            None => false,
            Some(1) => true,
            Some(i) => panic!(
                "{}: the first quantity that differs is {}, not the components",
                u.at, STAGES[i]
            ),
        };
        differing += usize::from(differs);
        for (w, d) in worst.iter_mut().zip(&diffs) {
            if d.3 > w.1 {
                *w = (d.2, d.3, u.at.clone());
            }
            w.0 = w.0.max(d.2);
        }
        // (2)
        squares += own_chain(u, "Python", p, Some(&table)).unwrap_or_else(|e| panic!("{e}"));
        own_chain(u, "Rust", r, None).unwrap_or_else(|e| panic!("{e}"));
        // (3)
        let Some(pca) = components(p) else {
            assert!(!differs, "{}: differs with no PCA", u.at);
            continue;
        };
        if u.n_rows == 0 {
            continue;
        }
        chained += 1;
        let (from_python, _) = rechain(u, p, &pca, Some(&table)).unwrap();
        let (a, b) = (capture(u, p, u.tick), capture(u, &from_python, u.tick));
        assert_eq!(
            b.canonical_bytes(),
            a.canonical_bytes(),
            "{}: the capture from Python's components",
            u.at
        );
        for rule in rules() {
            let (x, y) = (build(&a, &rule), build(&b, &rule));
            assert_eq!(
                y.plan.as_ref().map(|(bytes, _)| bytes),
                x.plan.as_ref().map(|(bytes, _)| bytes),
                "{} {}: the plan from Python's components",
                u.at,
                rule_name(&rule)
            );
        }
        replayed += usize::from(differs);
    }
    for (name, (abs, rel, at)) in STAGES.iter().zip(&worst) {
        println!(
            "STAGE {name}: largest absolute difference {abs:e}, largest relative {rel:e} ({at})"
        );
    }
    println!(
        "{differing} of {} updates differ, each first in the components; every capture's other parts equal (group-clusters' centres differ on {centres}); {chained} updates with a PCA: both documents' geometry follows from their own components ({squares} of Python's priorities are the measured squares on this platform), and Python's components give Python's plans under every rule byte for byte, on all {replayed} updates that differ",
        updates.len()
    );
    assert_eq!(replayed, differing, "every differing update replayed");
    // The first differing weight, traced: vw-10 update 1, comment 0.
    let u = &updates[0];
    assert_eq!(u.at, "vw-10 update 1");
    let k = u.python["tids"]
        .as_array()
        .unwrap()
        .iter()
        .position(|t| t.as_i64() == Some(0))
        .unwrap();
    for (who, d) in [("python", &u.python), ("rust", &u.rust)] {
        let f = |name: &str| floats(stage(d, name));
        let m = f("comment-extremity").len();
        println!(
            "TRACE {who} comment 0: center {} comps [{}, {}] projection [{}, {}] extremity {} priority {}",
            bits(f("center")[k].1),
            bits(f("comps")[k].1),
            bits(f("comps")[m + k].1),
            bits(f("comment-projection")[k].1),
            bits(f("comment-projection")[m + k].1),
            bits(f("comment-extremity")[k].1),
            bits(d["comment-priorities"]["0"].as_f64().unwrap()),
        );
    }
    assert!(
        differing > 0,
        "no update differs: say so, and bound nothing"
    );
}

#[test]
fn every_recorded_update_gives_the_same_routing_plan_from_rust_s_document_within_the_measured_bound()
 {
    let updates = all_updates();
    assert_eq!(updates.len(), 90, "every recorded update");
    let table = c_library_squares();
    let mut failures = Vec::new();
    let mut all: Vec<Measured> = Vec::new();
    for u in &updates {
        match compare_update(u, &u.rust, u.tick, &table) {
            Ok(m) => all.extend(m),
            Err(e) => failures.push(e),
        }
    }
    for rule in rules() {
        let name = rule_name(&rule);
        let here: Vec<&Measured> = all.iter().filter(|m| m.at.ends_with(&name)).collect();
        let sum = |f: &dyn Fn(&Measured) -> usize| here.iter().map(|m| f(m)).sum::<usize>();
        let worst_weight = here
            .iter()
            .max_by(|a, b| a.weights.max_rel.total_cmp(&b.weights.max_rel));
        let worst_pick = here.iter().max_by(|a, b| a.share.total_cmp(&b.share));
        println!(
            "RULE {name}: {} plans; {} weights compared ({} meta, by bits), {} differ in any bit, on {} updates; largest absolute difference {:e}, largest relative {:e} at {}",
            sum(&|m| m.plans),
            sum(&|m| m.weights.compared),
            sum(&|m| m.weights.meta),
            sum(&|m| m.weights.differ),
            here.iter().filter(|m| m.weights.differ > 0).count(),
            here.iter().map(|m| m.weights.max_abs).fold(0.0, f64::max),
            worst_weight.map_or(0.0, |m| m.weights.max_rel),
            worst_weight.map_or("-", |m| m.weights.at_max.as_str()),
        );
        println!(
            "RULE {name}: order: {} pairs, {} near (within the bound in either document), Python ties {}, Rust ties {}, pairs ordered differently (ties included) {}",
            sum(&|m| m.order.pairs),
            sum(&|m| m.order.near),
            sum(&|m| m.order.python_ties),
            sum(&|m| m.order.rust_ties),
            sum(&|m| m.order.differ),
        );
        if let Some(w) = worst_pick {
            println!(
                "RULE {name}: the largest share of draws choosing another comment {:e} (one in {:.3e}; summed boundary shift {:e}) at {}",
                w.share,
                1.0 / w.share,
                w.shift,
                w.at
            );
        }
        for m in here.iter().filter(|m| m.share > 0.0 || m.shift > 0.0) {
            println!("PICK {}: share {:e}, shift {:e}", m.at, m.share, m.shift);
        }
    }
    if !failures.is_empty() {
        panic!(
            "{} of {} updates fail; the first: {}",
            failures.len(),
            updates.len(),
            failures[0]
        );
    }
}

#[test]
fn the_vote_reply_s_tick_and_last_vote_timestamp_are_the_same_from_rust_s_document() {
    let updates = all_updates();
    for u in &updates {
        let python = reply_check(u, &u.python, u.tick);
        let rust = reply_check(u, &u.rust, u.tick);
        assert_eq!(
            python.0, python.1,
            "{}: Python's result matches its row",
            u.at
        );
        assert_eq!(rust.0, rust.1, "{}: Rust's result matches its row", u.at);
        assert_eq!(rust, python, "{}: the tick and last vote timestamp", u.at);
        assert_eq!(
            u.rust.get("lastVoteTimestamp"),
            u.python.get("lastVoteTimestamp"),
            "{}: the documents' lastVoteTimestamp",
            u.at
        );
    }
    assert_eq!(updates.len(), 90);
}

/// The table's allowance lets through exactly its measured pairs, on macOS
/// on Apple silicon only, and never the other way round.
#[test]
fn the_allowance_is_the_measured_squares_on_macos_only() {
    let table = c_library_squares();
    let [_, _, macos, glibc] = table[0];
    let (macos, glibc) = (f64::from_bits(macos), f64::from_bits(glibc));
    let on_macos = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    assert_eq!(allowed(macos, glibc, &table), on_macos);
    assert!(!allowed(glibc, macos, &table));
    assert!(!allowed(f64::from_bits(glibc.to_bits() + 2), glibc, &table));
}

/// The update the edits below are made to: the first of the moderation case
/// with meta comments, whose weights differ in their last bits.
fn edit_update() -> Update {
    let (name, csv, rec) = cases()
        .into_iter()
        .find(|(n, _, _)| *n == "vw-moderation-5")
        .unwrap();
    updates(name, &csv, &rec)
        .into_iter()
        .find(|u| {
            u.python["meta-tids"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
        .unwrap()
}

/// Both plans of one update under stored weights, as the checks read them.
fn held_pair(u: &Update) -> (Held, Held, BTreeSet<u32>) {
    let rule = RuleConfig::StoredWeights1;
    let p = build(&capture(u, &u.python, u.tick), &rule);
    let r = build(&capture(u, &u.rust, u.tick), &rule);
    let meta = meta_ids(&u.at, &u.python, &u.rust).unwrap();
    (held(&p.plan.unwrap().1), held(&r.plan.unwrap().1), meta)
}

fn set(h: &mut Held, id: u32, x: f64) {
    let at = h.weights.iter().position(|(i, _)| *i == id).unwrap();
    h.weights[at].1 = Slot::Number(x);
    h.draw[at] = legacy(Slot::Number(x));
}

fn number(h: &Held, id: u32) -> f64 {
    match h.weights.iter().find(|(i, _)| *i == id).unwrap().1 {
        Slot::Number(x) => x,
        other => panic!("comment {id}: {other:?}"),
    }
}

/// Each assertion fails on a wrong value, made on Rust's side only, and
/// passes again once it is restored.
#[test]
fn each_assertion_fails_on_a_wrong_value() {
    let u = edit_update();
    let at = u.at.as_str();
    let (p, r, meta) = held_pair(&u);
    let all = |r: &Held| -> Result<(), String> {
        check_exact(at, &p, r)?;
        check_weights(at, &p, r, &meta, WEIGHT_BOUND)?;
        check_order(at, &p, r, WEIGHT_BOUND)?;
        let (share, shift) = pick_difference(&p.draw, &r.draw);
        check_pick(at, share, shift, PICK_CEILING)
    };
    all(&r).unwrap_or_else(|e| panic!("before any edit: {e}"));
    let s = check_weights(at, &p, &r, &meta, WEIGHT_BOUND).unwrap();
    assert!(s.differ > 0 && s.meta > 0, "{at}: {s:?}");
    let plain: Vec<u32> = p
        .weights
        .iter()
        .map(|(i, _)| *i)
        .filter(|i| !meta.contains(i))
        .collect();
    let (lowest, highest) = {
        let mut by: Vec<u32> = plain.clone();
        by.sort_by(|a, b| number(&p, *a).total_cmp(&number(&p, *b)));
        (by[0], *by.last().unwrap())
    };

    // A weight moved just past the bound.
    let mut e = r.clone();
    set(
        &mut e,
        plain[0],
        number(&p, plain[0]) * (1.0 + 2.0 * WEIGHT_BOUND),
    );
    let err = check_weights(at, &p, &e, &meta, WEIGHT_BOUND).unwrap_err();
    assert!(err.contains("past the bound"), "{err}");
    println!("PAST THE BOUND {err}");

    // A meta comment's weight one unit in the last place off.
    let mut e = r.clone();
    let m = *meta.iter().next().unwrap();
    set(&mut e, m, f64::from_bits(number(&p, m).to_bits() + 1));
    let err = check_weights(at, &p, &e, &meta, WEIGHT_BOUND).unwrap_err();
    assert!(err.contains("by its bits"), "{err}");
    println!("META ONE UNIT OFF {err}");

    // A weight that is not finite, refused before any bound.
    for x in [f64::NAN, f64::INFINITY] {
        let mut e = r.clone();
        set(&mut e, m, x);
        let err = check_weights(at, &p, &e, &meta, f64::INFINITY).unwrap_err();
        assert!(err.contains("not finite"), "{err}");
    }

    // Two comments' weights swapped: the lowest and the highest.
    let mut e = r.clone();
    let (lo, hi) = (number(&r, lowest), number(&r, highest));
    set(&mut e, lowest, hi);
    set(&mut e, highest, lo);
    let err = check_order(at, &p, &e, WEIGHT_BOUND).unwrap_err();
    assert!(err.contains("ordered differently"), "{err}");
    println!("ORDER SWAP {err}");

    // A comment dropped from Rust's weights.
    let mut e = r.clone();
    e.weights.retain(|(i, _)| *i != plain[0]);
    let err = check_exact(at, &p, &e).unwrap_err();
    assert!(err.contains("in Python's weights only"), "{err}");
    println!("DROPPED {err}");

    // The draw moved past the ceiling: one comment's draw weight doubled.
    let mut e = r.clone();
    e.draw[0] *= 2.0;
    let (share, shift) = pick_difference(&p.draw, &e.draw);
    let err = check_pick(at, share, shift, PICK_CEILING).unwrap_err();
    assert!(err.contains("would choose another comment"), "{err}");
    println!("PICK {err}");

    // Another tick on Rust's row.
    let err = compare_rule(&u, &u.rust, u.tick + 1, &RuleConfig::StoredWeights1).unwrap_err();
    assert!(err.contains("what the job stores"), "{err}");
    println!("ANOTHER TICK {err}");
    let python = reply_check(&u, &u.python, u.tick);
    let rust = reply_check(&u, &u.rust, u.tick + 1);
    assert_ne!(rust.0, python.0, "the vote reply sees the other tick");

    // One bit of one stored weight flipped in Rust's stored plan after its
    // build: within the bound, so every comparison with Python's plan lets
    // it through; held against its own capture it is refused, as the job
    // refuses it (`routing_stored_weights_mismatch`).
    let table = c_library_squares();
    let rc = capture(&u, &u.rust, u.tick);
    let rule = RuleConfig::StoredWeights1;
    let built = build(&rc, &rule);
    let (bytes, _) = built.plan.as_ref().unwrap();
    let flipped = flip_last_bit(bytes, number(&r, plain[0]));
    let fh = held(&StoredPlan::read(&flipped).expect("a flipped weight still reads"));
    assert_eq!(
        fh.weights
            .iter()
            .zip(&r.weights)
            .filter(|(a, b)| a != b)
            .count(),
        1,
        "one weight changed"
    );
    all(&fh).unwrap_or_else(|e| panic!("the comparisons alone found the flip: {e}"));
    let err = own_input(&rc, &rule, &flipped).unwrap_err();
    assert_eq!(err, "routing_stored_weights_mismatch");
    println!("ONE BIT OFF ITS OWN CAPTURE, stored weights: {err}");
    // The same in a floor plan's first scored weight: the job has no check
    // that finds it; this test's rebuild does.
    let rule = RuleConfig::SymmetricGicFloor2(FloorParams::default());
    let built = build(&rc, &rule);
    let (bytes, back) = built.plan.as_ref().unwrap();
    let flipped = flip_last_bit(bytes, back.floor().unwrap().scored()[0].1);
    StoredPlan::read(&flipped).expect("a flipped floor weight still reads");
    let err = own_input(&rc, &rule, &flipped).unwrap_err();
    assert_eq!(err, "not the bytes its own capture builds");
    println!("ONE BIT OFF ITS OWN CAPTURE, floor: {err}");

    // A nonzero component of Rust's document set to 0 in the document
    // alone (vw-10 update 1, the first component at comment position 54): no
    // plan reads the components, so every plan is the same and each
    // comparison of plans passes; the document's geometry no longer follows
    // from its components, and that is refused before any plan is compared.
    let v = all_updates().into_iter().next().unwrap();
    assert_eq!(v.at, "vw-10 update 1");
    let mut zeroed = v.rust.clone();
    assert_ne!(zeroed["pca"]["comps"][0][54].as_f64().unwrap(), 0.0);
    zeroed["pca"]["comps"][0][54] = json!(0.0);
    for rule in rules() {
        compare_rule(&v, &zeroed, v.tick, &rule).unwrap();
    }
    let err = compare_update(&v, &zeroed, v.tick, &table).unwrap_err();
    assert!(
        err.contains("does not follow from its own components"),
        "{err}"
    );
    println!("ZEROED IN THE DOCUMENT {err}");
    // The same component set to 0 in the PCA itself, carried through the
    // chain: the geometry follows from it, and the weights are past the
    // bound.
    let mut pca = components(&v.rust).unwrap();
    pca.comps[0][54] = 0.0;
    let (carried, _) = rechain(&v, &zeroed, &pca, None).unwrap();
    let err = compare_update(&v, &carried, v.tick, &table).unwrap_err();
    assert!(err.contains("past the bound"), "{err}");
    println!("ZEROED IN THE PCA {err}");

    // Restored: Rust's own plan passes every check again.
    all(&r).unwrap();
    for rule in rules() {
        compare_rule(&u, &u.rust, u.tick, &rule).unwrap();
    }
    compare_update(&v, &v.rust, v.tick, &table).unwrap();
}

/// The stored form with the last bit of one stored weight changed: the
/// first place its eight bytes (big-endian, as the stored form writes a
/// weight) appear.
fn flip_last_bit(bytes: &[u8], weight: f64) -> Vec<u8> {
    let target = weight.to_be_bytes();
    let at = bytes
        .windows(8)
        .position(|w| w == target)
        .expect("the weight's bytes are in the stored form");
    let mut out = bytes.to_vec();
    out[at + 7] ^= 1;
    out
}

/// Which changes to a component the checks see. In the document alone: a
/// change one unit in the last place of any one component is seen exactly
/// when it changes that comment's projection by a bit (`own_chain`), and a
/// change that does not cannot change any plan, which reads only the
/// geometry; counted here over every component of every Rust document. In
/// the PCA itself, carried through the chain: only the comparison with
/// Python's plans can see it, so it is seen once it moves a weight past the
/// bound or the draw past its ceiling; the smallest such relative change of
/// one component (vw-10 update 1, the first component at comment position
/// 54) is found by halving and printed.
#[test]
fn which_component_changes_the_checks_see() {
    let updates = all_updates();
    let table = c_library_squares();
    let (mut seen, mut unseen, mut unseen_zero_coef) = (0usize, 0usize, 0usize);
    let (mut smallest_unseen_coef, mut largest_unseen_coef) = (f64::INFINITY, 0.0f64);
    for u in &updates {
        let Some(pca) = components(&u.rust) else {
            continue;
        };
        if u.n_rows == 0 || pca.comps.len() < 2 {
            continue;
        }
        let base = project_comments(&pca).unwrap().served_projection();
        for k in 0..2 {
            for j in 0..pca.center.len() {
                let mut changed = pca.clone();
                let x = changed.comps[k][j];
                changed.comps[k][j] = f64::from_bits(x.to_bits() + 1);
                let after = project_comments(&changed).unwrap().served_projection();
                if after[k][j].to_bits() != base[k][j].to_bits() {
                    seen += 1;
                } else {
                    unseen += 1;
                    // The comment's coefficient, sqrt(m) * (agree - centre)
                    // on the engine's axis (agree = +1), is 0: its
                    // projection is 0 whatever the component. Otherwise the
                    // product rounds to the same value.
                    let coef = (pca.center.len() as f64).sqrt() * (1.0 - pca.center[j]);
                    if coef == 0.0 {
                        unseen_zero_coef += 1;
                    } else {
                        smallest_unseen_coef = smallest_unseen_coef.min(coef.abs());
                        largest_unseen_coef = largest_unseen_coef.max(coef.abs());
                    }
                }
            }
        }
    }
    println!(
        "ONE UNIT IN THE LAST PLACE of one component, in the document alone: {seen} seen, {unseen} unseen: {unseen_zero_coef} where the comment's coefficient is 0, {} where the product rounds to the same projection (coefficients {smallest_unseen_coef:e} to {largest_unseen_coef:e}); none of the unseen can change a plan",
        unseen - unseen_zero_coef
    );
    assert!(seen > 0);
    let v = updates.into_iter().next().unwrap();
    assert_eq!(v.at, "vw-10 update 1");
    let fails = |delta: f64| {
        let mut pca = components(&v.rust).unwrap();
        pca.comps[0][54] *= 1.0 + delta;
        let (doc, _) = rechain(&v, &v.rust, &pca, None).unwrap();
        compare_update(&v, &doc, v.tick, &table).err()
    };
    assert!(fails(0.0).is_none(), "Rust's own PCA passes");
    let (mut lo, mut hi) = (0.0f64, 1e-3f64);
    let first = fails(hi).expect("a change of one in a thousand is seen");
    for _ in 0..60 {
        let mid = lo + (hi - lo) / 2.0;
        if fails(mid).is_some() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    println!(
        "SMALLEST CARRIED CHANGE of the first component at position 54, vw-10 update 1: relative {hi:e} is seen, {lo:e} is not; at one in a thousand: {first}"
    );
    println!(
        "AT THE SMALLEST: {}",
        fails(hi).unwrap_or_else(|| "none".into())
    );
}

/// The share of draws that differ is the measure of the units whose chosen
/// position differs: worked on three comments.
#[test]
fn the_pick_difference_is_the_share_of_units_that_choose_another_comment() {
    // Boundaries 0.25, 0.75, 1 against 0.25, 0.7, 1: units in [0.7, 0.75)
    // choose the third comment on one side and the second on the other.
    let (share, shift) = pick_difference(&[1.0, 2.0, 1.0], &[1.0, 1.8, 1.2]);
    assert!((share - 0.05).abs() < 1e-15, "{share}");
    assert!((shift - 0.05).abs() < 1e-15, "{shift}");
    assert_eq!(pick_difference(&[1.0, 2.0], &[1.0, 2.0]), (0.0, 0.0));
    // A boundary passing its neighbour's: the shift counts more than the
    // share.
    let (share, shift) = pick_difference(&[1.0, 0.0, 1.0], &[0.0, 2.0, 0.0]);
    assert!(shift >= share, "{share} {shift}");
}

/// How many of an update's participants each exposure measurement samples,
/// evenly spaced in participant order.
const SAMPLED_PARTICIPANTS: usize = 25;

/// The comment lists a vote reply draws over at one update, as the API
/// builds them (`post_votes.rs` `select_comment`; `next_comment.rs` `read_until`; Node's
/// `_getCommentsList`): the conversation's comments that are not moderated
/// out and that the participant has not voted on, ordered by creation. Here:
/// the comments of the update's math (`tids`) less its moderated-out set and
/// less the participant's votes in the update's votes, in ascending id,
/// which for both public exports is their creation order (each comments
/// export's timestamps). First the list of a participant who has voted on
/// none (the whole list), then those of up to `SAMPLED_PARTICIPANTS` of the
/// update's own participants; an empty list, or one already listed, is left
/// out.
fn eligible_lists(u: &Update) -> Vec<(String, Vec<i32>)> {
    let mut all: Vec<i32> = u.python["tids"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|t| i32::try_from(t.as_i64().unwrap()).unwrap())
                .collect()
        })
        .unwrap_or_default();
    all.retain(|t| !u.mod_out.contains(&Tid(*t)));
    all.sort_unstable();
    let pids: Vec<&Pid> = u.voted.keys().collect();
    let step = pids.len().div_ceil(SAMPLED_PARTICIPANTS).max(1);
    let mut lists = Vec::new();
    if !all.is_empty() {
        lists.push(("voted on none".to_owned(), all.clone()));
    }
    for pid in pids.into_iter().step_by(step) {
        let voted = &u.voted[pid];
        let list: Vec<i32> = all
            .iter()
            .copied()
            .filter(|t| !voted.contains(&Tid(*t)))
            .collect();
        if !list.is_empty() && !lists.iter().any(|(_, l)| *l == list) {
            lists.push((format!("participant {}", pid.0), list));
        }
    }
    lists
}

/// A stored plan's draw weights over a list of candidates, as its draw
/// weighs them (`StoredPlan::draw`): for stored weights each candidate's stored
/// weight, 1 for one absent, null, false or 0 (`stored_weights_1`); for the floor
/// each candidate's base weight (its score; 1 for one the plan lists as
/// unscored) through `floor_marginals`, and None where the draw refuses (a
/// candidate the plan excludes, or one it does not know). Checked against
/// the plan's own draw at three units: the same comment at each.
fn list_weights(plan: &StoredPlan, list: &[i32]) -> Option<Vec<f64>> {
    let weights = match plan.body() {
        StoredBody::StoredWeights { map, .. } => {
            let stored: BTreeMap<u32, StoredWeight> = map
                .iter()
                .flat_map(|m| m.entries())
                .map(|(i, w)| (i.get(), w))
                .collect();
            Some(
                list.iter()
                    .map(|t| match stored.get(&(*t as u32)) {
                        Some(StoredWeight::Number(x)) if *x != 0.0 => *x,
                        _ => 1.0,
                    })
                    .collect(),
            )
        }
        StoredBody::Uniform => None,
        StoredBody::Floor(f) => list
            .iter()
            .map(|t| {
                let id = CommentId::new(*t as u32);
                if f.excludes(id) {
                    None
                } else if let Some(w) = f.weight(id) {
                    Some(w)
                } else {
                    f.unscored().binary_search(&id).is_ok().then_some(1.0)
                }
            })
            .collect::<Option<Vec<f64>>>()
            .map(|base| {
                floor_marginals(f.floor_share(), &base)
                    .expect("the floor's marginals")
                    .draw_weights()
                    .to_vec()
            }),
    };
    for unit in [0.123_456_789, 0.5, 0.987_654_321] {
        let real = plan.draw(list, unit).ok().map(|d| d.tid());
        let ours = weights.as_ref().map(|w| list[chosen(&boundaries(w), unit)]);
        assert_eq!(ours, real, "the plan's own draw at {unit}");
    }
    weights
}

/// The largest changes measured over one kind of list: in one comment's
/// chance of being shown, in the chance of any set of comments being shown
/// (half the summed absolute changes: total variation), and in the share of
/// units drawing another comment.
#[derive(Clone, Debug, Default)]
struct Exposure {
    lists: usize,
    comment: (f64, String),
    any_set: (f64, String),
    same_unit: (f64, String),
}

impl Exposure {
    fn add(&mut self, at: String, p: &[f64], q: &[f64]) {
        let (tp, tq): (f64, f64) = (p.iter().sum(), q.iter().sum());
        let changes: Vec<f64> = p
            .iter()
            .zip(q)
            .map(|(a, b)| (a / tp - b / tq).abs())
            .collect();
        let comment = changes.iter().copied().fold(0.0, f64::max);
        let any_set = changes.iter().sum::<f64>() / 2.0;
        let (same_unit, _) = pick_difference(p, q);
        self.lists += 1;
        for (slot, x) in [
            (&mut self.comment, comment),
            (&mut self.any_set, any_set),
            (&mut self.same_unit, same_unit),
        ] {
            if x > slot.0 {
                *slot = (x, at.clone());
            }
        }
    }
}

/// The exposure to the weights' last-bit differences, on the lists a vote
/// reply draws over, not only the whole list: for each recorded update,
/// rule (stored weights, the floor) and list (`eligible_lists`), the change in
/// each comment's chance of being shown between Python's plan and Rust's,
/// the change in the chance of any set of comments (total variation), and
/// the share of units that draw another comment. A per-weight relative
/// difference of at most ε keeps the total variation on any list at most
/// ε / (2 - ε) (the largest is two groups of weights at the two ends of the
/// bound); that is held, and the measurements are printed.
#[test]
fn the_chance_of_each_comment_being_shown_on_the_lists_a_vote_reply_draws_over() {
    let updates = all_updates();
    let bound = WEIGHT_BOUND / (2.0 - WEIGHT_BOUND);
    for rule in [
        RuleConfig::StoredWeights1,
        RuleConfig::SymmetricGicFloor2(FloorParams::default()),
    ] {
        let name = rule_name(&rule);
        let (mut whole, mut eligible, mut refused) = (Exposure::default(), Exposure::default(), 0);
        for u in &updates {
            let p = build(&capture(u, &u.python, u.tick), &rule);
            let r = build(&capture(u, &u.rust, u.tick), &rule);
            let (Ok((_, pp)), Ok((_, rp))) = (&p.plan, &r.plan) else {
                continue;
            };
            for (who, list) in eligible_lists(u) {
                let (a, b) = match (list_weights(pp, &list), list_weights(rp, &list)) {
                    (Some(a), Some(b)) => (a, b),
                    (None, None) => {
                        refused += 1;
                        continue;
                    }
                    _ => panic!("{}, {who}: one plan's draw refuses the list", u.at),
                };
                let at = format!("{}, {who} ({} comments)", u.at, list.len());
                if who == "voted on none" {
                    whole.add(at, &a, &b);
                } else {
                    eligible.add(at, &a, &b);
                }
            }
        }
        for (kind, e) in [("whole lists", &whole), ("participants' lists", &eligible)] {
            println!(
                "EXPOSURE {name}, {kind} ({} lists): one comment's chance {:e} ({}); any set's {:e} ({}); same unit, another comment {:e} ({})",
                e.lists,
                e.comment.0,
                e.comment.1,
                e.any_set.0,
                e.any_set.1,
                e.same_unit.0,
                e.same_unit.1
            );
            assert!(e.lists > 0, "{name}: {kind}");
            assert!(
                e.any_set.0 <= bound * (1.0 + 1e-9) + 1e-17,
                "{name}, {kind}: the chance of a set of comments changes by {:e}, past {bound:e}, at {}",
                e.any_set.0,
                e.any_set.1
            );
            assert!(e.comment.0 <= e.any_set.0 + 1e-18, "{name}, {kind}");
        }
        println!(
            "EXPOSURE {name}: up to {SAMPLED_PARTICIPANTS} participants sampled an update; {refused} lists the plan's draw refuses on both sides"
        );
    }
}
