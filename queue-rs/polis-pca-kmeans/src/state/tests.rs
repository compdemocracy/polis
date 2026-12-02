#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::kmeans::{KmeansInput, kmeans_update, vote_counts_before_moderation};
use crate::{Vote, VoteChoice, fold, pca, project};

/// A small conversation's votes: 30 participants on 9 comments, choices
/// varied by participant so that groups form.
fn votes(participants: i32) -> Vec<Vote> {
    let choices = [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass];
    let mut out = Vec::new();
    let mut t = 0;
    for p in 0..participants {
        for c in 0..9 {
            t += 1;
            let pick = ((p % 3) * 2 + c * (1 + p % 2)) % 5 % 3;
            out.push(Vote {
                pid: Pid(p),
                tid: Tid(c),
                choice: choices[pick as usize],
                created: t,
            });
        }
    }
    out
}

/// Two updates of the chain, each output stored and read back before the
/// next update reads it.
fn chain() -> Vec<(PcaOutput, KmeansOutput)> {
    let mut prev_pca = PcaOutput::cold();
    let mut prev_kmeans = cold_kmeans();
    let mut out = Vec::new();
    for n in [18, 30] {
        let vs = votes(n);
        let matrix = fold(&prev_pca.order, &vs, &BTreeSet::new());
        let this = pca(&matrix, &prev_pca.pca.comps);
        let proj: Vec<(Pid, [f64; 2])> = matrix
            .rows()
            .iter()
            .copied()
            .zip(project(&matrix, &this))
            .collect();
        let counts = vote_counts_before_moderation(matrix.rows(), &vs);
        let k = kmeans_update(
            &KmeansInput {
                proj: &proj,
                vote_counts: &counts,
                n_comments: matrix.n_cols(),
            },
            &prev_kmeans.state,
        );
        let p = PcaOutput {
            pca: this,
            order: matrix.into_order(),
        };
        prev_pca = read_pca(&write_pca(&p).unwrap()).unwrap();
        prev_kmeans = read_kmeans(&write_kmeans(&k).unwrap()).unwrap();
        assert_eq!(prev_pca, p);
        assert_eq!(prev_kmeans, k);
        out.push((p, k));
    }
    out
}

#[test]
fn each_output_reads_back_as_itself_and_writes_the_same_bytes() {
    for (p, k) in chain() {
        let pb = write_pca(&p).unwrap();
        assert_eq!(write_pca(&read_pca(&pb).unwrap()).unwrap(), pb);
        let kb = write_kmeans(&k).unwrap();
        assert_eq!(write_kmeans(&read_kmeans(&kb).unwrap()).unwrap(), kb);
        assert!(k.chosen_k.is_some(), "the test conversation forms groups");
    }
}

#[test]
fn the_bytes_are_deterministic_with_the_schema_first_and_fields_in_one_order() {
    let (a, b) = (chain(), chain());
    for ((pa, ka), (pb, kb)) in a.iter().zip(&b) {
        assert_eq!(write_pca(pa).unwrap(), write_pca(pb).unwrap());
        assert_eq!(write_kmeans(ka).unwrap(), write_kmeans(kb).unwrap());
    }
    let (p, k) = &a[0];
    let pca_text = String::from_utf8(write_pca(p).unwrap()).unwrap();
    assert!(pca_text.starts_with(r#"{"schema":"polis-math-state/1","step":"pca","rows":["#));
    let at = |s: &str, key: &str| s.find(&format!("\"{key}\":")).unwrap();
    assert!(at(&pca_text, "rows") < at(&pca_text, "cols"));
    assert!(at(&pca_text, "cols") < at(&pca_text, "center"));
    assert!(at(&pca_text, "center") < at(&pca_text, "comps"));
    let k_text = String::from_utf8(write_kmeans(k).unwrap()).unwrap();
    assert!(k_text.starts_with(r#"{"schema":"polis-math-state/1","step":"kmeans","in_conv":["#));
    let order = [
        "in_conv",
        "base_clusters",
        "group_clusterings",
        "silhouettes",
        "smoother",
        "chosen_k",
    ];
    for w in order.windows(2) {
        assert!(
            at(&k_text, w[0]) < at(&k_text, w[1]),
            "{} before {}",
            w[0],
            w[1]
        );
    }
    assert!(!pca_text.contains(' ') && !k_text.contains(' '), "compact");
}

#[test]
fn every_float_returns_to_the_bit() {
    let odd = [
        0.0,
        -0.0,
        f64::MIN_POSITIVE / 8.0,
        -1e-300,
        f64::MAX,
        0.1 + 0.2,
        f64::NAN,
        f64::INFINITY,
    ];
    let p = PcaOutput {
        pca: Pca {
            center: odd.to_vec(),
            comps: vec![odd.to_vec(), odd.iter().map(|x| -x).collect()],
        },
        order: Order {
            rows: vec![Pid(3), Pid(1)],
            cols: (0..8).map(Tid).collect(),
        },
    };
    let back = read_pca(&write_pca(&p).unwrap()).unwrap();
    let bits = |o: &PcaOutput| -> Vec<u64> {
        o.pca
            .center
            .iter()
            .chain(o.pca.comps.iter().flatten())
            .map(|x| x.to_bits())
            .collect()
    };
    assert_eq!(bits(&back), bits(&p));
    assert_eq!(back.order, p.order);

    // A silhouette only for a k that was grouped, and a base member only
    // from the in-conversation set (the form's rules).
    let mut k = cold_kmeans();
    k.state.group_clusterings.insert(2, Vec::new());
    k.state.group_clusterings.insert(3, Vec::new());
    k.state.in_conv.insert(Pid(1));
    k.silhouettes.insert(2, f64::NAN);
    k.silhouettes.insert(3, -0.0);
    k.state.base_clusters.push(Cluster {
        id: 0,
        members: vec![Pid(1)],
        center: [-0.0, f64::MIN_POSITIVE],
    });
    let back = read_kmeans(&write_kmeans(&k).unwrap()).unwrap();
    assert_eq!(back.silhouettes[&2].to_bits(), f64::NAN.to_bits());
    assert_eq!(back.silhouettes[&3].to_bits(), (-0.0_f64).to_bits());
    assert_eq!(
        back.state.base_clusters[0].center[0].to_bits(),
        (-0.0_f64).to_bits()
    );
}

#[test]
fn another_schema_is_refused() {
    let (p, k) = &chain()[0];
    for (bytes, step) in [
        (write_pca(p).unwrap(), "pca"),
        (write_kmeans(k).unwrap(), "kmeans"),
    ] {
        let text = String::from_utf8(bytes).unwrap();
        let other = text.replace("polis-math-state/1", "polis-math-state/2");
        let read = |b: &[u8]| {
            if step == "pca" {
                read_pca(b).map(|_| ())
            } else {
                read_kmeans(b).map(|_| ())
            }
        };
        assert_eq!(
            read(other.as_bytes()),
            Err(StateError::Schema(Some("polis-math-state/2".into())))
        );
        let none = text.replacen(r#""schema":"polis-math-state/1","#, "", 1);
        assert_eq!(read(none.as_bytes()), Err(StateError::Schema(None)));
        let number = text.replace(r#""polis-math-state/1""#, "1");
        assert!(matches!(
            read(number.as_bytes()),
            Err(StateError::Schema(Some(_)))
        ));
        assert!(matches!(read(b"[1,2]"), Err(StateError::NotJson(_))));
        assert!(matches!(read(b"not json"), Err(StateError::NotJson(_))));
    }
    // A PCA output is not read as k-means' and the other way round.
    assert!(matches!(
        read_kmeans(&write_pca(p).unwrap()),
        Err(StateError::Step {
            expected: "kmeans",
            ..
        })
    ));
    assert!(matches!(
        read_pca(&write_kmeans(k).unwrap()),
        Err(StateError::Step {
            expected: "pca",
            ..
        })
    ));
}

#[test]
fn an_unknown_or_missing_field_is_refused() {
    let (p, k) = &chain()[0];
    let pt = String::from_utf8(write_pca(p).unwrap()).unwrap();
    let extra = pt.replacen(r#""step":"pca","#, r#""step":"pca","extra":1,"#, 1);
    assert!(matches!(
        read_pca(extra.as_bytes()),
        Err(StateError::Malformed(_))
    ));
    let kt = String::from_utf8(write_kmeans(k).unwrap()).unwrap();
    let cut = kt.rfind(r#","chosen_k":"#).unwrap();
    let missing = format!("{}}}", &kt[..cut]);
    assert!(matches!(
        read_kmeans(missing.as_bytes()),
        Err(StateError::Malformed(_))
    ));
    let no_last_k = kt.replacen(r#""last_k":"#, r#""lastk":"#, 1);
    assert!(matches!(
        read_kmeans(no_last_k.as_bytes()),
        Err(StateError::Malformed(_))
    ));
}

#[test]
fn values_that_break_the_rules_are_refused_on_writing_and_reading() {
    let (p, k) = &chain()[1];
    let mut twice = p.clone();
    twice.order.rows.push(twice.order.rows[0]);
    assert!(write_pca(&twice).is_err());
    let mut short = p.clone();
    short.pca.comps[0].pop();
    assert!(write_pca(&short).is_err());

    let mut unsorted = k.clone();
    unsorted.state.base_clusters.reverse();
    assert!(write_kmeans(&unsorted).is_err());
    let mut wrong_groups = k.clone();
    wrong_groups.group_clusters.clear();
    assert!(
        write_kmeans(&wrong_groups).is_err(),
        "the chosen groups are the chosen k's grouping"
    );
    let mut no_grouping = k.clone();
    no_grouping.chosen_k = Some(9);
    assert!(write_kmeans(&no_grouping).is_err());

    // The same rules hold on reading bytes written by hand.
    let kt = String::from_utf8(write_kmeans(k).unwrap()).unwrap();
    let cut = kt.rfind(r#""chosen_k":"#).unwrap();
    let bad_k = format!(r#"{}"chosen_k":9}}"#, &kt[..cut]);
    assert!(
        matches!(read_kmeans(bad_k.as_bytes()), Err(StateError::Malformed(e)) if e.contains("chosen k 9"))
    );
    let unsorted_in = kt.replacen(r#""in_conv":["#, r#""in_conv":[999999,"#, 1);
    assert!(matches!(
        read_kmeans(unsorted_in.as_bytes()),
        Err(StateError::Malformed(_))
    ));
}

#[test]
fn a_carried_output_with_no_projections_round_trips() {
    // kmeans_update with no projections keeps the groupings and the
    // smoother, empties the base clusters and chooses nothing.
    let (_, k) = &chain()[1];
    let empty = kmeans_update(
        &KmeansInput {
            proj: &[],
            vote_counts: &vote_counts_before_moderation(&[], &[]),
            n_comments: 0,
        },
        &k.state,
    );
    assert_eq!(empty.chosen_k, None);
    assert!(!empty.state.group_clusterings.is_empty());
    let b = write_kmeans(&empty).unwrap();
    assert_eq!(read_kmeans(&b).unwrap(), empty);
    assert_eq!(
        read_pca(&write_pca(&PcaOutput::cold()).unwrap()).unwrap(),
        PcaOutput::cold()
    );
}

/// A k-means output that breaks a rule is refused when written, and its
/// bytes, made without the check, are refused when read.
fn refused_both_ways(bad: &KmeansOutput, says: &str) {
    assert!(
        matches!(write_kmeans(bad), Err(StateError::Malformed(e)) if e.contains(says)),
        "write: {says}"
    );
    let bytes = kmeans_bytes(bad).unwrap();
    assert!(
        matches!(read_kmeans(&bytes), Err(StateError::Malformed(e)) if e.contains(says)),
        "read: {says}"
    );
}

#[test]
fn a_chosen_k_that_is_not_the_smoothers_is_refused() {
    let (_, k) = &chain()[1];
    let chosen = k.chosen_k.expect("the chain chooses a k");
    let mut bad = k.clone();
    bad.state.smoother.smoothed_k = Some(chosen + 1);
    refused_both_ways(&bad, "smoother's k");
}

#[test]
fn a_silhouette_for_a_k_with_no_grouping_is_refused() {
    let (_, k) = &chain()[1];
    let mut bad = k.clone();
    bad.silhouettes.insert(9, 0.5);
    refused_both_ways(&bad, "silhouette for k 9");
}

#[test]
fn a_base_member_outside_the_conversation_is_refused() {
    let (_, k) = &chain()[1];
    let mut bad = k.clone();
    let member = bad.state.base_clusters[0].members[0];
    bad.state.in_conv.remove(&member);
    refused_both_ways(&bad, "not in the conversation");
}
