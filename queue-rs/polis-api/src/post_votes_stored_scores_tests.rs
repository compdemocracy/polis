//! The routing comparison's second draw, from stored scores held in memory,
//! with no database: the same choice as today's where both are for the same
//! math update, a word for every other end, and the first draw never changed
//! by it. Through the shadow, with the loader and two databases:
//! `post_votes_stored_scores_db_tests.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::routing_weights::start::tests::{Conversation, conversations};

const ZID: i32 = 4242;

fn comparing(scores: Arc<StoredScores>) -> Box<Compare> {
    let mut compare = Compare::new("2example00").unwrap().expect("listed");
    compare.stored = Some(Stored::new(scores));
    compare
}

/// The selection the vote observer records for this copy: today's choice of
/// `candidates` with `unit`, and the weights it used.
fn selected(c: &Conversation, tick: i64, candidates: &[i32], unit: f64) -> Selection {
    let weights = writer_priorities::Weights::for_test(c.priorities.as_deref());
    let mut selection = Selection::new(0);
    selection.next_tid = Some(candidates[weights.select(candidates, unit).unwrap().0]);
    selection.candidates = candidates.to_vec();
    selection.weights_tick = Some(tick);
    selection.weights = Some(DrawWeights(Arc::new(weights)));
    selection.zid = ZID;
    selection
}

fn units(n: usize) -> Vec<f64> {
    let mut units = vec![0.0, 1.0 - f64::EPSILON / 2.0];
    let mut x: u32 = 0x0027_0027;
    units.extend((0..n).map(|_| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        f64::from(x) / 4_294_967_296.0
    }));
    units
}

/// What a query may return: everything, another order, some, one, and a
/// comment newer than the scores.
fn candidate_lists(tids: &[i32]) -> Vec<Vec<i32>> {
    let mut reversed = tids.to_vec();
    reversed.reverse();
    let mut newer = tids.to_vec();
    newer.push(1_000_000);
    vec![
        tids.to_vec(),
        reversed,
        tids.iter().copied().skip(1).step_by(3).collect(),
        vec![tids[1]],
        newer,
    ]
}

fn named(name: &str) -> Conversation {
    conversations()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap()
}

/// The identity check. The bytes a job stores for the math engine's own
/// weights, held for the update today's weights came from, make today's
/// choice: for every candidate list, in its own order, and every unit.
#[tokio::test]
async fn stored_weights_through_the_pipeline_agree_at_equal_ticks() {
    let mut drawn = 0;
    for c in conversations() {
        let scores = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Active)));
        let compare = comparing(scores.clone());
        for candidates in candidate_lists(&c.tids) {
            for unit in units(2_000) {
                let today = selected(&c, 7, &candidates, unit).next_tid.unwrap();
                let drew = stored_draw(&scores, ZID, Some(7), &candidates, unit, today);
                assert!(
                    matches!(
                        drew,
                        StoredDrew::Compared {
                            agrees: true,
                            against: Against::Equal,
                            ..
                        }
                    ),
                    "{} {unit}: {drew:?}",
                    c.name
                );
                drawn += 1;
            }
            // And as a copy has it, both draws in one task: the same chance
            // in the same band.
            let mut selection = selected(&c, 7, &candidates, 0.25);
            let routing = compare.run(Some(&mut selection), 0.25).await;
            let Outcome::Compared {
                agrees: true,
                p_band,
            } = routing.outcome
            else {
                panic!("{}: {routing:?}", c.name);
            };
            assert_eq!(
                routing.stored.unwrap().drew,
                StoredDrew::Compared {
                    agrees: true,
                    against: Against::Equal,
                    p_band
                }
            );
        }
    }
    assert!(drawn > 30_000, "{drawn}");
}

/// The candidates and the unit are the copy's own: another unit, or another
/// order of the same candidates, is another choice often enough to be seen.
#[test]
fn candidate_draw_uses_the_same_candidates_and_unit() {
    let c = named("mixed");
    let scores = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Active)));
    let lists = candidate_lists(&c.tids);
    let (mut unit_seen, mut order_seen) = (0, 0);
    for unit in units(200) {
        let today = selected(&c, 7, &lists[0], unit).next_tid.unwrap();
        let agrees = |candidates: &[i32], unit: f64| match stored_draw(
            &scores,
            ZID,
            Some(7),
            candidates,
            unit,
            today,
        ) {
            StoredDrew::Compared { agrees, .. } => agrees,
            StoredDrew::Missed(name) => panic!("{name}"),
        };
        assert!(agrees(&lists[0], unit));
        unit_seen += u32::from(!agrees(&lists[0], (unit + 0.5) % 1.0));
        order_seen += u32::from(!agrees(&lists[1], unit));
    }
    assert!(
        unit_seen > 150 && order_seen > 150,
        "{unit_seen} {order_seen}"
    );
}

/// A disagreement where both sides are for the same update has a word and a
/// count of its own, apart from one where the scores are behind.
#[tokio::test]
async fn a_disagreement_at_equal_updates_is_its_own_outcome() {
    let (today, other) = (named("mixed"), named("no-map"));
    // A unit for which the two conversations' weights choose differently.
    let candidates = &today.tids;
    let wrong = StoredScores::holding(ZID, Some((&other.stored, 7, ChainState::Active)));
    let unit = units(100)
        .into_iter()
        .find(|unit| {
            let choice = selected(&today, 7, candidates, *unit).next_tid.unwrap();
            wrong.draw(ZID, candidates, *unit).unwrap().tid() != choice
        })
        .unwrap();
    for (stored, state, tick, word, behind) in [
        (
            7,
            ChainState::Active,
            7,
            "differs_at_equal_update",
            json("0"),
        ),
        (6, ChainState::Active, 7, "differs_when_behind", json("1")),
        (5, ChainState::Active, 7, "differs_when_behind", json("2_9")),
        (
            7,
            ChainState::Active,
            17,
            "differs_when_behind",
            json("10_99"),
        ),
        (
            7,
            ChainState::Active,
            107,
            "differs_when_behind",
            json("ge_100"),
        ),
        (
            8,
            ChainState::Active,
            7,
            "differs_when_ahead",
            json("ahead"),
        ),
    ] {
        let compare = comparing(StoredScores::holding(
            ZID,
            Some((&other.stored, stored, state)),
        ));
        let mut selection = selected(&today, tick, candidates, unit);
        let routing = compare.run(Some(&mut selection), unit).await;
        assert!(matches!(
            routing.outcome,
            Outcome::Compared { agrees: true, .. }
        ));
        let mut line = js::Obj::new();
        routing.print_keys(&mut line);
        let printed = js::stringify(&Js::Obj(line));
        assert!(
            printed.contains(&format!("\"routing_stored\":\"{word}\"")),
            "{printed}"
        );
        assert!(
            printed.contains(&format!("\"routing_stored_behind\":{behind}")),
            "{printed}"
        );
        let health = js::stringify(&compare.health());
        let defects = u8::from(word == "differs_at_equal_update");
        assert!(
            health.contains(&format!("\"differedAtEqualUpdate\":{defects}")),
            "{health}"
        );
        assert!(
            health.contains(&format!("\"differedOtherwise\":{}", 1 - defects)),
            "{health}"
        );
    }
}

fn json(text: &str) -> String {
    format!("\"{text}\"")
}

/// No scores for the conversation, none loaded yet, another conversation and
/// a held lock are each a word at once, with today's comparison as it is.
#[tokio::test]
async fn candidate_miss_is_no_plan_and_never_waits() {
    let c = named("small");
    let missed =
        |scores: &StoredScores, zid| match stored_draw(scores, zid, Some(7), &c.tids, 0.5, 1) {
            StoredDrew::Missed(name) => name,
            drew => panic!("{drew:?}"),
        };
    let held = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Active)));
    let empty = StoredScores::holding(ZID, None);
    assert_eq!(missed(&StoredScores::waiting(), ZID), "not_started");
    assert_eq!(missed(&empty, ZID), "no_plan");
    assert_eq!(missed(&held, ZID + 1), "not_configured");
    // Shared active-only decision: stopped and superseded chains never count as equal.
    let stopped = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Stopped)));
    let superseded = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Superseded)));
    assert_eq!(missed(&stopped, ZID), "chain_stopped");
    assert_eq!(missed(&superseded, ZID), "chain_superseded");
    // On this thread, which holds the lock: a wait would never end.
    assert_eq!(held.while_locked(|| missed(&held, ZID)), "lock_busy");
    for scores in [StoredScores::waiting(), empty] {
        let compare = comparing(scores);
        let mut selection = selected(&c, 7, &c.tids, 0.5);
        let routing = compare.run(Some(&mut selection), 0.5).await;
        assert!(matches!(
            routing.outcome,
            Outcome::Compared { agrees: true, .. }
        ));
        assert!(matches!(
            routing.stored.unwrap().drew,
            StoredDrew::Missed("not_started" | "no_plan")
        ));
    }
}

/// One bound covers both draws, and the second's time or panic takes nothing
/// from the first: its result stands, and the permit is held until the task
/// has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_second_draw_never_changes_the_first() {
    let c = named("small");
    let compare = comparing(StoredScores::holding(
        ZID,
        Some((&c.stored, 7, ChainState::Active)),
    ));
    let drew = |routing: &Routing| routing.stored.as_ref().unwrap().drew;
    let run = async |between: Option<Between>| {
        *compare.between.lock().unwrap() = between;
        let mut selection = selected(&c, 7, &c.tids, 0.5);
        compare.run(Some(&mut selection), 0.5).await
    };
    let began = std::time::Instant::now();
    let slow = run(Some(Between::Sleep(COMPARE_BOUND * 5))).await;
    assert!(began.elapsed() < COMPARE_BOUND * 4, "{:?}", began.elapsed());
    assert!(matches!(
        slow.outcome,
        Outcome::Compared { agrees: true, .. }
    ));
    assert_eq!(drew(&slow), StoredDrew::Missed("timed_out"));
    let next = run(None).await;
    assert_eq!(next.outcome, Outcome::Shed);
    assert_eq!(drew(&next), StoredDrew::Missed("shed"));
    tokio::time::sleep(COMPARE_BOUND * 5).await;
    let panicked = run(Some(Between::Panic)).await;
    assert!(matches!(
        panicked.outcome,
        Outcome::Compared { agrees: true, .. }
    ));
    assert_eq!(drew(&panicked), StoredDrew::Missed("task_failed"));
    let after = run(None).await;
    assert!(matches!(
        drew(&after),
        StoredDrew::Compared { agrees: true, .. }
    ));
}

/// A copy waits 100 ms for both draws together, and not 150. The two timers are
/// on one clock and the comparison's is set first, so a machine that stalls
/// moves both and fails nothing.
#[tokio::test]
async fn a_copy_waits_one_hundred_milliseconds_for_both_draws() {
    let c = named("small");
    let compare = comparing(StoredScores::holding(
        ZID,
        Some((&c.stored, 7, ChainState::Active)),
    ));
    *compare.between.lock().unwrap() = Some(Between::Sleep(COMPARE_BOUND * 10));
    let mut selection = selected(&c, 7, &c.tids, 0.5);
    let mut run = std::pin::pin!(compare.run(Some(&mut selection), 0.5));
    tokio::select! {
        biased;
        routing = &mut run => panic!("ended at once: {routing:?}"),
        () = std::future::ready(()) => {}
    }
    let longer = tokio::time::sleep(Duration::from_millis(150));
    tokio::select! {
        biased;
        _ = &mut run => {}
        () = longer => panic!("a copy still waits after 150 ms"),
    }
}

/// The second draw's keys are the closed list, after the routing keys, and
/// every value is a word or the rule's digest: no participant, comment,
/// weight, unit or chance can be one of them. Without it the line and
/// `/health` are as they were.
#[tokio::test]
async fn candidate_line_carries_no_participant_comment_id_weight_or_unit() {
    let c = named("mixed");
    let scores = StoredScores::holding(ZID, Some((&c.stored, 7, ChainState::Active)));
    let rule = scores.rule_sha256();
    assert_eq!(rule.len(), 64);
    let mut compare = comparing(scores);
    let mut newer = c.tids.clone();
    newer.push(-1);
    let words = [
        "agrees",
        "differs_when_behind",
        "invalid_candidate_id",
        "no_selection",
    ];
    for (candidates, next, tick, word) in [
        (&c.tids, None, 7, words[0]),
        (&c.tids, Some(-7), 9, words[1]),
        (&newer, Some(-7), 7, words[2]),
        (&c.tids, Some(0), 7, words[3]),
    ] {
        let mut selection = selected(&c, tick, &c.tids, 0.123_456_789);
        selection.candidates = candidates.clone();
        match next {
            Some(0) => selection.next_tid = None,
            Some(tid) => selection.next_tid = Some(tid),
            None => {}
        }
        let mut line = js::Obj::new();
        let routing = compare.run(Some(&mut selection), 0.123_456_789).await;
        routing.print_keys(&mut line);
        let keys: Vec<&str> = line.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, [&ROUTING_KEYS[..], &STORED_KEYS[..]].concat());
        for (key, value) in line.iter().skip(ROUTING_KEYS.len()) {
            let closed = match value {
                Js::Null => true,
                Js::Str(v) if key == STORED_KEYS[0] => **v == *rule,
                Js::Str(v) if key == STORED_KEYS[1] => **v == *word,
                Js::Str(v) if key == STORED_KEYS[2] => ["0", "2_9"].contains(&&**v),
                Js::Str(v) => [0.0001, 0.002, 0.02, 0.2, 0.9].map(p_band).contains(&&**v),
                _ => false,
            };
            assert!(closed, "{key}: {value:?}");
        }
    }
    let health = js::stringify(&compare.health());
    assert!(health.contains("\"storedScores\""), "{health}");
    assert!(
        !health.contains("example") && !health.contains("4242"),
        "{health}"
    );
    compare.stored = None;
    let mut selection = selected(&c, 7, &c.tids, 0.5);
    let mut line = js::Obj::new();
    compare
        .run(Some(&mut selection), 0.5)
        .await
        .print_keys(&mut line);
    let keys: Vec<&str> = line.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ROUTING_KEYS);
    assert!(!js::stringify(&compare.health()).contains("storedScores"));
}
