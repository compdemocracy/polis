//! The pair judged: the Rust's whole document of the update, built from the
//! three results and the votes the sample read, against Python's document
//! of the same update, by `polis_math_parity::document_verdict::judge`. No
//! connection: the sample's connection is closed before this runs.
//!
//! What Python's document says of its own inputs is held against the Rust's
//! reading of the same rows before anything is judged: its column order
//! (`tids`) and row order (`in-conv`) against the PCA's order, its three
//! moderation sets against the comments' rows of the same snapshot (a set the
//! rows name no comment of is Python's own, kept as it gives it), and its
//! counts of its cells (`vote_stats`) against the same counts of the Rust's
//! matrix. A failed check refuses the pair (`moderation_changed`, `inputs`)
//! and the documents are still built and given to the verdict as refused, so
//! the line keeps the facts it found; such a pair is never judged.
use crate::read::Read;
use crate::{Reason, Refusal};
use polis_math_outputs::comment_geometry::project_comments;
use polis_math_outputs::document::{DocumentInputs, EmptyContract, Moderation, document};
use polis_math_outputs::moderation::{Cutoff, poll};
use polis_math_outputs::priorities::comment_priorities_of;
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::tallies;
use polis_math_outputs::vote_stats::{Counts, vote_stats};
use polis_math_parity::document_verdict::{Judged, NotCompared, Pairing, judge};
use polis_pca_kmeans::state::{read_kmeans, read_pca, read_repness};
use polis_pca_kmeans::{Pid, Tid, fold, row_order_agrees};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// What the calculation gives: the verdict's result when the documents were
/// built, and the refusal that kept the pair from being judged, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    pub judged: Option<Judged>,
    pub refusal: Option<Refusal>,
}

impl Computed {
    fn refused(refusal: Refusal) -> Self {
        Self {
            judged: None,
            refusal: Some(refusal),
        }
    }
}

/// One document's count of its cells: over the whole matrix, per comment and
/// per participant, the votes, the agrees and the disagrees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cells {
    pub all: [u64; 3],
    pub comments: BTreeMap<String, [u64; 3]>,
    pub participants: BTreeMap<String, [u64; 3]>,
}

impl Cells {
    /// From a document's `vote_stats`; none when it is not that shape.
    pub fn of_document(stats: &Value) -> Option<Self> {
        let counts = |v: &Value| -> Option<[u64; 3]> {
            Some([
                v.get("n_votes")?.as_u64()?,
                v.get("n_agree")?.as_u64()?,
                v.get("n_disagree")?.as_u64()?,
            ])
        };
        let each = |v: &Value| -> Option<BTreeMap<String, [u64; 3]>> {
            v.as_object()?
                .iter()
                .map(|(id, c)| Some((id.clone(), counts(c)?)))
                .collect()
        };
        Some(Self {
            all: counts(stats)?,
            comments: each(stats.get("comment_stats")?)?,
            participants: each(stats.get("participant_stats")?)?,
        })
    }

    /// The same cells with every agree read as a disagree and every disagree
    /// as an agree.
    pub fn exchanged(&self) -> Self {
        let turn = |c: &[u64; 3]| [c[0], c[2], c[1]];
        let each = |m: &BTreeMap<String, [u64; 3]>| {
            m.iter().map(|(id, c)| (id.clone(), turn(c))).collect()
        };
        Self {
            all: turn(&self.all),
            comments: each(&self.comments),
            participants: each(&self.participants),
        }
    }
}

/// A list of ids as a set; null or absent is the empty set; anything else
/// is none.
fn id_set<T: Ord>(v: Option<&Value>, id: impl Fn(i32) -> T) -> Option<BTreeSet<T>> {
    match v {
        None | Some(Value::Null) => Some(BTreeSet::new()),
        Some(Value::Array(list)) => list
            .iter()
            .map(|n| n.as_i64().and_then(|n| i32::try_from(n).ok()).map(&id))
            .collect(),
        Some(_) => None,
    }
}

/// The pair of one sample, judged.
pub fn compute(read: &Read) -> Computed {
    let Ok(python) = serde_json::from_str::<Value>(&read.python) else {
        return Computed::refused(Refusal::of(Reason::PythonUnreadable));
    };
    let unreadable = |field| Computed::refused(Refusal::at(Reason::ResultUnreadable, field));
    let Ok(pca) = read_pca(&read.pca.output) else {
        return unreadable("math_pca");
    };
    let Ok(kmeans) = read_kmeans(&read.kmeans.output) else {
        return unreadable("math_kmeans");
    };
    let Ok(repness) = read_repness(&read.repness.output) else {
        return unreadable("math_repness");
    };
    let votes = &read.votes.votes;
    // The first refusal found is the line's; the checks after it still run
    // so that the documents can be built.
    let mut refusal: Option<Refusal> = None;
    let mut refuse = |r: Refusal| {
        refusal.get_or_insert(r);
    };
    if votes.is_empty() {
        refuse(Refusal::at(Reason::Inputs, "no_votes"));
    }

    // The orders.
    let listed = |key: &str| -> Option<Vec<i32>> {
        python
            .get(key)?
            .as_array()?
            .iter()
            .map(|n| n.as_i64().and_then(|n| i32::try_from(n).ok()))
            .collect()
    };
    let columns: Vec<i32> = pca.order.cols.iter().map(|t| t.0).collect();
    if listed("tids").as_ref() != Some(&columns) {
        refuse(Refusal::at(Reason::Inputs, "column_order"));
    }
    let in_conv: Vec<Pid> = listed("in-conv")
        .unwrap_or_default()
        .into_iter()
        .map(Pid)
        .collect();
    if !row_order_agrees(&pca.order.rows, &in_conv) {
        refuse(Refusal::at(Reason::Inputs, "row_order"));
    }

    // The moderation: Python's sets against the rows of the same snapshot.
    let polled = poll(&read.comments, Cutoff::Every);
    let set = |key: &str| id_set(python.get(key), Tid);
    let (Some(mod_out), Some(mod_in), Some(meta)) =
        (set("mod-out"), set("mod-in"), set("meta-tids"))
    else {
        return Computed::refused(Refusal::at(Reason::PythonUnreadable, "moderation"));
    };
    for (of_python, of_rows) in [
        (&mod_out, &polled.mod_out),
        (&mod_in, &polled.mod_in),
        (&meta, &polled.meta),
    ] {
        // Where the rows name none, Python keeps the set it had (its rule).
        if !of_rows.is_empty() && of_python != of_rows {
            refuse(Refusal::of(Reason::ModerationChanged));
        }
    }
    let Some(mod_out_ptpts) = id_set(
        python
            .get("moderation")
            .and_then(|m| m.get("mod_out_ptpts")),
        Pid,
    ) else {
        return Computed::refused(Refusal::at(Reason::PythonUnreadable, "moderation"));
    };
    let moderation = Moderation {
        mod_out,
        mod_in,
        meta,
        mod_out_ptpts,
        applied: python.get("mod-out").is_some_and(|v| !v.is_null()),
        last_mod_timestamp: None,
    };

    // The cells' counts.
    let matrix = fold(&pca.order, votes, &moderation.mod_out);
    if matrix.order() != &pca.order {
        return Computed::refused(Refusal::of(Reason::RustDocumentRefused));
    }
    let raw = fold_raw(&pca.order, votes);
    let stats = vote_stats(&raw);
    let three = |c: &Counts| [c.n_votes, c.n_agree, c.n_disagree];
    let mine = Cells {
        all: [stats.n_votes, stats.n_agree, stats.n_disagree],
        comments: stats
            .comment_stats
            .iter()
            .map(|(tid, c)| (tid.0.to_string(), three(c)))
            .collect(),
        participants: stats
            .participant_stats
            .iter()
            .map(|(pid, c)| (pid.0.to_string(), three(c)))
            .collect(),
    };
    match python.get("vote_stats").and_then(Cells::of_document) {
        None => refuse(Refusal::at(Reason::Inputs, "cells_unknown")),
        Some(theirs) if theirs != mine => refuse(Refusal::at(
            Reason::Inputs,
            if mine.exchanged() == theirs {
                "vote_sign"
            } else if mine.all[0] > theirs.all[0] {
                "late_vote"
            } else {
                "cells"
            },
        )),
        Some(_) => {}
    }

    // The Rust's document.
    let Ok(tallies) = tallies(&raw, &kmeans) else {
        return Computed::refused(Refusal::of(Reason::RustDocumentRefused));
    };
    let Ok(geometry) = project_comments(&pca.pca) else {
        return Computed::refused(Refusal::of(Reason::RustDocumentRefused));
    };
    // The priorities are not judged (the verdict's own result says so): no
    // group votes of an earlier update are read for them.
    let priorities = comment_priorities_of(
        None,
        &geometry.extremity,
        &moderation.meta,
        matrix.cols(),
        matrix.n_rows(),
    );
    let Ok(contract) = EmptyContract::from_statement(r#"{"empty_output":{}}"#) else {
        return Computed::refused(Refusal::of(Reason::RustDocumentRefused));
    };
    let built = document(&DocumentInputs {
        zid: i64::from(read.manifest.zid),
        raw: &raw,
        pca: &pca.pca,
        geometry: &geometry,
        kmeans: &kmeans,
        repness: Some(&repness),
        tallies: &tallies,
        priorities: &priorities,
        moderation: &moderation,
        arrival_order: matrix.cols(),
        last_updated: votes.iter().map(|v| v.created).max().unwrap_or(0),
        math_tick: python.get("math_tick").and_then(Value::as_i64).unwrap_or(0),
        empty_contract: &contract,
    });
    let Ok(rust) = built else {
        return Computed::refused(Refusal::of(Reason::RustDocumentRefused));
    };
    let rust = rust.to_value();
    let pairing = match refusal {
        None => Pairing::Formed,
        Some(r) if r.reason == Reason::ModerationChanged => {
            Pairing::Refused(NotCompared::Moderation)
        }
        Some(_) => Pairing::Refused(NotCompared::Inputs),
    };
    Computed {
        judged: Some(judge(&python, &rust, pairing)),
        refusal,
    }
}
