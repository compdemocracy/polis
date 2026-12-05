//! The public three-group document of the contract's own tests, taken apart
//! into what the jobs store, and put together again by the route.
use super::*;

const REPORT: &str =
    include_str!("../../polis-contracts/tests/fixtures/topic-report/three-groups.report.json");
/// The same with comment 2 held back, recorded by the contract's tests.
const READER: &str =
    include_str!("../../polis-contracts/tests/fixtures/topic-report/three-groups.reader.json");
const BIODIVERSITY: &str =
    include_str!("../../polis-contracts/tests/fixtures/topic-report/biodiversity.report.json");

fn report() -> Report {
    serde_json::from_str(REPORT).unwrap()
}

fn json<T: serde::Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

// Route metadata never becomes part of the stored document or numbers digest.
fn response_report(bytes: &[u8]) -> Report {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    let object = value.as_object_mut().unwrap();
    for key in ["version", "versions", "freshness"] {
        assert!(object.remove(key).is_some(), "missing {key}");
    }
    serde_json::from_value(value).unwrap()
}

/// The document and its texts as their jobs store them.
fn take_apart(report: &Report) -> Stored {
    Stored {
        documents: vec![json(&report.without_texts())],
        captures: BTreeMap::new(),
        how_groups_differ: report.how_groups_differ.iter().map(json).collect(),
        narratives: report
            .topics
            .iter()
            .filter_map(|t| t.narrative.as_ref().map(json))
            .collect(),
        statements: report
            .topics
            .iter()
            .filter_map(|t| t.statement.as_ref().map(json))
            .collect(),
    }
}

/// The same votes worked out again later, without texts.
fn later(report: &Report) -> Report {
    let mut inputs = report.inputs().unwrap();
    inputs.read_at_ms += 60_000;
    document::numbers::work_out(&inputs, &report.rule).unwrap()
}

/// `of`'s texts as if they had been written from `to`.
fn rewritten(of: &Report, to: &Report) -> Stored {
    let sha = to.numbers_sha256().unwrap();
    let mut of = of.clone();
    if let Some(t) = &mut of.how_groups_differ {
        t.made.numbers_sha256 = sha.clone();
    }
    for topic in &mut of.topics {
        if let Some(t) = &mut topic.narrative {
            t.made.numbers_sha256 = sha.clone();
        }
        if let Some(t) = &mut topic.statement {
            t.made.numbers_sha256 = sha.clone();
        }
    }
    let mut stored = take_apart(&of);
    stored.documents = vec![json(to)];
    stored
}

/// Both, `newer` first in every list.
fn with_older(newer: &Stored, older: &Stored) -> Stored {
    let both = |a: &Vec<Vec<u8>>, b: &Vec<Vec<u8>>| a.iter().chain(b).cloned().collect();
    Stored {
        documents: both(&newer.documents, &older.documents),
        captures: newer
            .captures
            .iter()
            .chain(&older.captures)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        how_groups_differ: both(&newer.how_groups_differ, &older.how_groups_differ),
        narratives: both(&newer.narratives, &older.narratives),
        statements: both(&newer.statements, &older.statements),
    }
}

fn served(stored: &Stored) -> (Option<Report>, Vec<LeftOut>) {
    let (mut candidates, left_out) = assemble(stored);
    let chosen = choose(&candidates).map(|i| candidates.swap_remove(i).report);
    (chosen, left_out)
}

#[test]
fn what_the_jobs_stored_comes_together_as_the_document() {
    let report = report();
    assert!(report.how_groups_differ.is_some());
    assert!(report.topics.iter().any(|t| t.narrative.is_some()));
    assert!(report.topics.iter().any(|t| t.statement.is_some()));
    assert_eq!(served(&take_apart(&report)), (Some(report), vec![]));
    // And one without a text is whole.
    let numbers: Report = serde_json::from_str(BIODIVERSITY).unwrap();
    assert_eq!(served(&take_apart(&numbers)), (Some(numbers), vec![]));
}

#[test]
fn a_comment_not_shown_now_takes_all_generated_prose_with_it() {
    let report = report();
    let all: Vec<i32> = report.comments.iter().map(|c| c.id).collect();
    let form = |shown: Vec<i32>| {
        let stored = take_apart(&report);
        let digest = stored.digest();
        let (form, making) = make(&read_of(stored, &shown), digest);
        assert_eq!(making.left_out, []);
        form.body.unwrap()
    };
    // Comments newer than the report change nothing of it.
    let whole = form(all.iter().copied().chain([1000, 1001]).collect());
    assert_eq!(response_report(&whole.plain), report);
    let without = form(all.iter().copied().filter(|id| *id != 2).collect());
    let reader: Report = serde_json::from_str(READER).unwrap();
    assert_eq!(response_report(&without.plain), reader.without_texts());
    for hidden in &all {
        let response =
            response_report(&form(all.iter().copied().filter(|id| id != hidden).collect()).plain);
        assert_eq!(response, response.without_texts());
        assert_eq!(response.held_back, 1);
        assert_eq!(response.comments.len(), report.comments.len() - 1);
    }
    assert_ne!(whole.tag, without.tag);
    // Nothing shown is nothing read, never everything.
    let none: Report = response_report(&form(vec![]).plain);
    assert_eq!(none.comments, []);
    assert_eq!(none.held_back as usize, all.len());
    assert!(none.how_groups_differ.is_none());
}

#[test]
fn newest_numbers_are_served_with_only_their_matching_texts() {
    let old = report();
    let new = later(&old);
    assert_ne!(old.numbers_sha256(), new.numbers_sha256());
    let before = take_apart(&old);
    // New numbers are immediately readable, without the old prose.
    let numbers = take_apart(&new);
    assert_eq!(
        served(&with_older(&numbers, &before)),
        (Some(new.clone()), vec![])
    );
    // Missing newer text remains missing; it never borrows the older text.
    let mut nearly = rewritten(&old, &new);
    nearly.narratives.pop().unwrap();
    let partial = served(&with_older(&nearly, &before)).0.unwrap();
    assert_eq!(partial.without_texts(), new);
    assert_eq!(
        partial
            .topics
            .iter()
            .filter(|t| t.narrative.is_some())
            .count(),
        nearly.narratives.len()
    );
    assert_eq!(partial.check(), Ok(()));
    // All of them: the newer one, and nothing of the older.
    let all = rewritten(&old, &new);
    let (report, left_out) = served(&with_older(&all, &before));
    let report = report.unwrap();
    assert_eq!((report.without_texts(), left_out), (new.clone(), vec![]));
    assert_eq!(report.check(), Ok(()));
    // With no text anywhere: the newest numbers.
    let older = Stored {
        documents: before.documents.clone(),
        ..Stored::default()
    };
    assert_eq!(served(&with_older(&numbers, &older)), (Some(new), vec![]));
}

#[test]
fn capture_time_orders_versions_even_when_an_older_job_finishes_last() {
    let old = report();
    let new = later(&old);
    assert_eq!(
        served(&with_older(&take_apart(&old), &take_apart(&new))).0,
        Some(new)
    );
    assert_eq!(choose(&[]), None);
    let list = vec![Candidate::of(old.clone()), Candidate::of(old)];
    assert_eq!(choose(&list), Some(0));
}

#[test]
fn an_invalid_new_capture_does_not_hide_the_last_complete_numbers() {
    let mut stored = take_apart(&report());
    stored.documents.insert(0, b"{}".to_vec());
    let (selected, rejected) = served(&stored);
    assert_eq!(selected, Some(report()));
    assert_eq!(rejected.len(), 1);
}

#[test]
fn freshness_without_a_committed_capture_boundary_is_unknown() {
    let report = report();
    let read = read_of(take_apart(&report), &[]);
    let (form, _) = make(&read, read.stored.digest());
    let value: serde_json::Value = serde_json::from_slice(&form.body.unwrap().plain).unwrap();
    assert_eq!(
        value["freshness"],
        serde_json::json!({
            "status": "unknown", "captured_at_ms": report.read_at_ms,
            "reason": "capture_boundary_unavailable",
            "checked_at_ms": value["freshness"]["checked_at_ms"]
        })
    );
    assert_eq!(value["version"], report.numbers_sha256().unwrap());
    assert!(value["freshness"]["checked_at_ms"].as_u64().unwrap() > 0);
    // No invented zero counts or claim to freshness.
    assert_eq!(
        value["versions"],
        serde_json::json!([{
            "numbers_sha256": report.numbers_sha256().unwrap(), "read_at_ms": report.read_at_ms
        }])
    );
}

#[tokio::test]
async fn dated_versions_have_separate_cached_forms_and_live_moderation() {
    let old = report();
    let new = later(&old);
    let stored = with_older(&take_apart(&new), &take_apart(&old));
    let all: Vec<i32> = old.comments.iter().map(|c| c.id).collect();
    let state = State::default();
    let place = state.admit().unwrap();
    let latest = state
        .form(read_of(stored.clone(), &all), place.clone())
        .await
        .unwrap();
    let latest_body = latest.body.as_ref().unwrap();
    assert_eq!(response_report(&latest_body.plain), new);
    let value: serde_json::Value = serde_json::from_slice(&latest_body.plain).unwrap();
    assert_eq!(value["versions"][0]["read_at_ms"], new.read_at_ms);
    assert_eq!(value["versions"][1]["read_at_ms"], old.read_at_ms);
    let mut dated = read_of(stored.clone(), &all);
    dated.version = Some(old.numbers_sha256().unwrap());
    let previous = state.form(dated, place.clone()).await.unwrap();
    assert_eq!(response_report(&previous.body.as_ref().unwrap().plain), old);
    assert_ne!(latest_body.tag, previous.body.as_ref().unwrap().tag);
    let mut dated = read_of(stored.clone(), &all);
    dated.version = Some(old.numbers_sha256().unwrap());
    dated.shown.retain(|id| *id != 2);
    let moderated = state.form(dated, place.clone()).await.unwrap();
    assert_eq!(
        response_report(&moderated.body.as_ref().unwrap().plain),
        serde_json::from_str::<Report>(READER)
            .unwrap()
            .without_texts()
    );
    let mut missing = read_of(stored, &all);
    missing.version = Some("0".repeat(64));
    let missing = state.form(missing, place).await.unwrap();
    assert_eq!(missing.body.as_ref().err(), Some(&Refused::UnknownVersion));
}

#[test]
fn a_text_that_does_not_hold_is_left_out_and_the_others_stay() {
    let report = report();
    let good = take_apart(&report);
    let mut stored = good.clone();
    // The newest text on the groups claims what the votes do not bear out; the
    // one before it holds and is in.
    let mut groups = report.how_groups_differ.clone().unwrap();
    groups.offered.pop();
    stored.how_groups_differ.insert(0, json(&groups));
    stored.statements.push(b"{\"secret words\": 1}".to_vec());
    let mut narrative = report
        .topics
        .iter()
        .find_map(|t| t.narrative.clone())
        .unwrap();
    narrative.topic = "9_9".into();
    stored.narratives.insert(0, json(&narrative));
    let (chosen, left_out) = served(&stored);
    assert_eq!(chosen, Some(report.clone()));
    let what: Vec<&str> = left_out.iter().map(|t| t.what.as_str()).collect();
    assert_eq!(
        what,
        ["a statement", "how the groups differ", "narrative 9_9"]
    );
    // Each says which job made it and which document it names.
    let sha = report.numbers_sha256().unwrap();
    for text in &left_out[1..] {
        assert_eq!(text.document.as_ref(), Some(&sha));
        assert!(text.job.is_some());
    }
    assert!(!format!("{left_out:?}").contains("secret"));
    // With no other text on the groups there is none, and the rest stays.
    stored.how_groups_differ.truncate(1);
    let mut without = report;
    without.how_groups_differ = None;
    assert_eq!(served(&stored).0, Some(without));
}

/// What is stored and not in the answer is left out of the log when nothing is
/// wrong with it, and in it when something is.
#[test]
fn only_what_does_not_hold_is_said_to_be_left_out() {
    let report = report();
    let good = take_apart(&report);
    // An older text in every place, which would hold: not a word.
    let mut older = report.clone();
    for topic in &mut older.topics {
        if let Some(t) = &mut topic.narrative {
            t.made.job_id = "older".into();
        }
        if let Some(t) = &mut topic.statement {
            t.made.job_id = "older".into();
        }
    }
    older.how_groups_differ.as_mut().unwrap().made.job_id = "older".into();
    let mut twice = with_older(&good, &take_apart(&older));
    twice.documents.truncate(1);
    assert_eq!(served(&twice), (Some(report.clone()), vec![]));
    // Of three for one place, the newest wrong: that one, and only it.
    let mut wrong = report
        .topics
        .iter()
        .find_map(|t| t.narrative.clone())
        .unwrap();
    wrong.made.job_id = "wrong".into();
    wrong.paragraphs.clear();
    twice.narratives.insert(0, json(&wrong));
    let (chosen, left_out) = served(&twice);
    assert_eq!(chosen, Some(report.clone()));
    let jobs: Vec<_> = left_out.iter().map(|t| t.job.as_deref()).collect();
    assert_eq!(jobs, [Some("wrong")]);
    // Texts of a document that is not stored: each of them.
    let mut lost = good.clone();
    lost.documents = vec![json(&later(&report))];
    let texts = lost.how_groups_differ.len() + lost.narratives.len() + lost.statements.len();
    assert_eq!(served(&lost).1.len(), texts);
}

#[test]
fn a_document_that_is_not_whole_is_never_served() {
    let report = report();
    let good = take_apart(&report);
    let mut wrong = report.without_texts();
    wrong.comments[0].votes.agree += 1;
    wrong.comments[0].groups[0].agree += 1;
    for bytes in [
        json(&wrong),
        b"{}".to_vec(),
        b"not json".to_vec(),
        READER.as_bytes().to_vec(),
    ] {
        let mut stored = good.clone();
        stored.documents.insert(0, bytes.clone());
        let (chosen, left_out) = served(&stored);
        assert_eq!(chosen, Some(report.clone()));
        assert_eq!(left_out.len(), 1);
        assert_eq!(left_out[0].what, "document 1 of 2");
        stored.documents = vec![bytes];
        let digest = stored.digest();
        let (form, _) = make(&read_of(stored, &[]), digest);
        assert_eq!(form.body.err(), Some(Refused::Unreadable));
    }
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Body({})", self.tag)
    }
}

#[test]
fn the_env_is_a_shadows() {
    assert_eq!(env_from_setting(Some("shadow-a")).unwrap(), "shadow-a");
    for value in [None, Some(""), Some("prod")] {
        assert!(env_from_setting(value).is_err());
    }
}

fn captured(report: &Report, votes: u64, comments: u64) -> Stored {
    let mut stored = take_apart(report);
    stored.captures.insert(
        report.numbers_sha256().unwrap(),
        json(&serde_json::json!({
            "schema": "polis-topic-report.inputs/1",
            "inputs": {"read_at_ms": report.read_at_ms, "freshness": {
                "vote_count": votes, "comment_count": comments, "newest_vote_created_ms": 203
            }}
        })),
    );
    stored
}

#[test]
fn exact_counts_use_the_selected_capture_and_keep_unknown_for_legacy_reports() {
    let old = report();
    let new = later(&old);
    let stored = with_older(&captured(&new, 12, 5), &captured(&old, 8, 3));
    let current = Activity {
        votes: Some(12),
        comments: Some(5),
        checked_at_ms: report().read_at_ms + 120_000,
    };
    assert_eq!(
        freshness(&new, &stored, Some(&current)),
        Ok(contract::Freshness::Fresh {
            captured_at_ms: new.read_at_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes: 0,
            new_comments: 0
        })
    );
    assert_eq!(
        freshness(&old, &stored, Some(&current)),
        Ok(contract::Freshness::Stale {
            captured_at_ms: old.read_at_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes: 4,
            new_comments: 2
        })
    );
    for current in [
        Activity {
            votes: Some(7),
            comments: Some(5),
            checked_at_ms: report().read_at_ms + 120_000,
        },
        Activity {
            votes: Some(12),
            comments: Some(2),
            checked_at_ms: report().read_at_ms + 120_000,
        },
    ] {
        assert_eq!(
            freshness(&old, &stored, Some(&current)),
            Ok(contract::Freshness::Unknown {
                captured_at_ms: old.read_at_ms,
                checked_at_ms: current.checked_at_ms,
                reason: contract::UnknownReason::ObservationIncomparable,
            })
        );
    }
    assert!(
        matches!(freshness(&old, &stored, None), Ok(contract::Freshness::Unknown {
        reason: contract::UnknownReason::ObservationUnavailable, checked_at_ms, ..
    }) if checked_at_ms > 0)
    );
    let before_capture = Activity {
        checked_at_ms: old.read_at_ms - 1,
        ..current.clone()
    };
    assert!(matches!(
        freshness(&old, &stored, Some(&before_capture)),
        Ok(contract::Freshness::Unknown {
            reason: contract::UnknownReason::ObservationIncomparable,
            ..
        })
    ));
    let mut legacy = take_apart(&old);
    legacy.captures.insert(
        old.numbers_sha256().unwrap(),
        json(&serde_json::json!({
            "schema": "polis-topic-report.inputs/1", "inputs": {"read_at_ms": old.read_at_ms}
        })),
    );
    assert!(matches!(
        freshness(&old, &legacy, None),
        Ok(contract::Freshness::Unknown { .. })
    ));
    legacy
        .captures
        .insert(old.numbers_sha256().unwrap(), b"{}".to_vec());
    assert_eq!(
        freshness(&old, &legacy, Some(&current)),
        Err(Refused::Unreadable)
    );
    let mut mismatch = captured(&new, 12, 5);
    mismatch.captures.insert(
        old.numbers_sha256().unwrap(),
        mismatch.captures[&new.numbers_sha256().unwrap()].clone(),
    );
    assert_eq!(
        freshness(&old, &mismatch, Some(&current)),
        Err(Refused::Unreadable)
    );
}

#[tokio::test]
async fn activity_changes_invalidate_the_form_and_etag_without_changing_numbers() {
    let report = report();
    let stored = captured(&report, 10, 3);
    let state = State::default();
    let place = state.admit().unwrap();
    let mut read = read_of(stored.clone(), &[]);
    read.activity = Some(Activity {
        votes: Some(10),
        comments: Some(3),
        checked_at_ms: report.read_at_ms + 120_000,
    });
    let first = state.form(read, place.clone()).await.unwrap();
    let mut missing = read_of(stored.clone(), &[]);
    missing.activity = Some(Activity::unavailable());
    let unknown = state.form(missing, place.clone()).await.unwrap();
    let value: serde_json::Value =
        serde_json::from_slice(&unknown.body.as_ref().unwrap().plain).unwrap();
    assert_eq!(value["freshness"]["status"], "unknown");
    assert_ne!(
        first.body.as_ref().unwrap().tag,
        unknown.body.as_ref().unwrap().tag
    );
    let mut read = read_of(stored.clone(), &[]);
    read.activity = Some(Activity {
        votes: Some(11),
        comments: Some(3),
        checked_at_ms: report.read_at_ms + 120_000,
    });
    let next = state.form(read, place.clone()).await.unwrap();
    assert_ne!(
        unknown.body.as_ref().unwrap().tag,
        next.body.as_ref().unwrap().tag
    );
    assert_ne!(
        first.body.as_ref().unwrap().tag,
        next.body.as_ref().unwrap().tag
    );
    let value: serde_json::Value =
        serde_json::from_slice(&next.body.as_ref().unwrap().plain).unwrap();
    assert_eq!(value["freshness"]["new_votes"], 1);
    assert_eq!(value["freshness"]["new_comments"], 0);
    assert_eq!(value["freshness"]["status"], "stale");
    assert_eq!(value["version"], report.numbers_sha256().unwrap());
    let mut read = read_of(stored, &[]);
    read.activity = Some(Activity {
        votes: Some(11),
        comments: Some(3),
        checked_at_ms: report.read_at_ms + 120_000,
    });
    let again = state.form(read, place).await.unwrap();
    assert!(Arc::ptr_eq(&next, &again));
}

fn read_of(stored: Stored, shown: &[i32]) -> Read {
    Read {
        zid: 7,
        stored,
        shown: shown.to_vec(),
        version: None,
        activity: None,
    }
}

#[tokio::test]
async fn a_form_is_made_once_until_what_it_is_made_from_changes() {
    let state = State::default();
    let place = state.admit().unwrap();
    let stored = take_apart(&report());
    let all: Vec<i32> = report().comments.iter().map(|c| c.id).collect();
    let made = || state.0.made.load(Ordering::Relaxed);
    let first = state
        .form(read_of(stored.clone(), &all), place.clone())
        .await
        .unwrap();
    // A comment that is not in the report is another conversation state and
    // the same form.
    let more: Vec<i32> = all.iter().copied().chain([1000]).collect();
    let again = state
        .form(read_of(stored.clone(), &more), place.clone())
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(made(), 1);
    // Several at once make the next form once.
    let without: Vec<i32> = all.iter().copied().filter(|id| *id != 2).collect();
    let forms = tokio::join!(
        state.form(read_of(stored.clone(), &without), place.clone()),
        state.form(read_of(stored.clone(), &without), place.clone()),
        state.form(read_of(stored.clone(), &without), place.clone()),
    );
    let forms = [forms.0.unwrap(), forms.1.unwrap(), forms.2.unwrap()];
    assert!(forms.iter().all(|f| Arc::ptr_eq(f, &forms[0])));
    assert_eq!(made(), 2);
    // The comment is shown again: the first form, still kept.
    let back = state.form(read_of(stored, &all), place).await.unwrap();
    assert!(Arc::ptr_eq(&first, &back));
    assert_eq!(made(), 2);
}

/// The next form waits for the rest to end.
#[tokio::test]
async fn the_process_rests_after_making_a_form() {
    let state = State::default();
    let place = state.admit().unwrap();
    let numbers: Report = serde_json::from_str(BIODIVERSITY).unwrap();
    let all: Vec<i32> = numbers.comments.iter().map(|c| c.id).collect();
    let stored = take_apart(&numbers);
    let before = Instant::now();
    state
        .form(read_of(stored.clone(), &all), place.clone())
        .await
        .unwrap();
    let took = before.elapsed();
    let next = state.0.maker.lock().await.unwrap();
    let rest = next.saturating_duration_since(before);
    assert!(rest > Duration::ZERO && rest <= took * (REST + 1));
    state.form(read_of(stored, &all[1..]), place).await.unwrap();
    assert!(Instant::now() >= next);
    eprintln!("biodiversity's form: {took:?} with its wait");
}

#[test]
fn the_rest_after_a_form_is_bounded() {
    let ms = Duration::from_millis;
    assert_eq!(rest(ms(10)), ms(90));
    assert_eq!(rest(ms(222)), ms(1998));
    assert_eq!(rest(ms(5000)), REST_MOST);
}

/// A stored report that is refused is refused again without being made again.
#[tokio::test]
async fn a_refusal_is_kept_as_a_form_is() {
    let state = State::default();
    let place = state.admit().unwrap();
    let mut inputs = report().inputs().unwrap();
    inputs.comments[0].text = "x".repeat(MAX_FORM_BYTES);
    let long = document::numbers::work_out(&inputs, &report().rule).unwrap();
    let broken = Stored {
        documents: vec![b"{}".to_vec()],
        ..Stored::default()
    };
    for (made, (stored, refused)) in [
        (take_apart(&long), Refused::TooLarge),
        (broken, Refused::Unreadable),
    ]
    .into_iter()
    .enumerate()
    {
        let all: Vec<i32> = long.comments.iter().map(|c| c.id).collect();
        for shown in [&all[..], &all[..], &[&all[..], &[1000]].concat()] {
            let form = state.form(read_of(stored.clone(), shown), place.clone());
            assert_eq!(form.await.unwrap().body.as_ref().err(), Some(&refused));
        }
        assert_eq!(state.0.made.load(Ordering::Relaxed) as usize, made + 1);
    }
}

/// Requests that wait to make a form leave a place for the forms that are kept.
#[tokio::test]
async fn a_kept_form_is_answered_while_others_wait_to_be_made() {
    let state = State::default();
    let place = state.admit().unwrap();
    let stored = take_apart(&report());
    let all: Vec<i32> = report().comments.iter().map(|c| c.id).collect();
    state
        .form(read_of(stored.clone(), &all), place.clone())
        .await
        .unwrap();
    let maker = state.0.maker.clone().lock_owned().await;
    let waiting: Vec<_> = (0..MAX_MAKING)
        .map(|n| {
            let (state, place) = (state.clone(), place.clone());
            let read = read_of(stored.clone(), &all[n + 1..]);
            tokio::spawn(async move { state.form(read, place).await.is_ok() })
        })
        .collect();
    while state.0.making.available_permits() > 0 {
        tokio::task::yield_now().await;
    }
    let one_more = state.form(read_of(stored.clone(), &all[5..]), place.clone());
    assert_eq!(one_more.await.err(), Some(Refused::Busy));
    let kept = state.form(read_of(stored, &all), place).await;
    assert!(kept.is_ok());
    drop(maker);
    for waited in waiting {
        assert!(waited.await.unwrap());
    }
    assert_eq!(state.0.making.available_permits(), MAX_MAKING);
}

#[test]
fn the_forms_kept_are_bounded_and_the_least_used_goes_first() {
    let state = State::default();
    let form = |n: u8, bytes| {
        Arc::new(Form {
            stored: [n; 32],
            version: None,
            activity: None,
            comments: vec![],
            held_back: BTreeSet::new(),
            body: Ok(Body {
                plain: vec![0; bytes],
                gzip: vec![],
                tag: String::new(),
            }),
        })
    };
    for n in 0..FORMS_KEPT as u8 {
        state.keep(form(n, 1));
    }
    assert!(state.kept(&[0; 32], &[], None, None).is_some());
    state.keep(form(200, 1));
    assert!(state.kept(&[0; 32], &[], None, None).is_some());
    assert!(state.kept(&[1; 32], &[], None, None).is_none());
    assert_eq!(lock(&state.0.forms).len(), FORMS_KEPT);
    state.keep(form(201, FORM_BYTES_KEPT));
    assert_eq!(lock(&state.0.forms).len(), 1);
}

#[test]
fn a_refusal_has_its_status_and_its_words() {
    let of = |r: Refused| (r.status(), serde_json::to_string(&r.body()).unwrap());
    assert_eq!(
        of(Refused::MissingReport),
        (
            400,
            r#"{"status":"error","message":"report_id is required"}"#.into()
        )
    );
    assert_eq!(
        of(Refused::UnknownReport("r1".into())),
        (404, r#"{"status":"error","message":"Could not find conversation for report_id","report_id":"r1"}"#.into())
    );
    assert_eq!(of(Refused::TooLarge).0, 422);
    assert_eq!(of(Refused::Unreadable).0, 500);
    // What nginx answers itself over its bound is this, to the byte.
    let busy = of(Refused::Busy);
    let template = include_str!(
        "../../../file-server/nginx/rust-api/delphiTopicReport.location.conf.template"
    );
    assert!(template.contains(&format!("return {} '{}';", busy.0, busy.1)));
    assert!(template.contains(&format!("Retry-After {} ", contract::RETRY_AFTER)));
}

#[cfg(feature = "db-tests")]
mod database {
    use super::*;
    use crate::delphi_topic_map::tests::{bytes, database_tests::Db, header};
    use crate::http::Headers;

    const ZID: i32 = 7;

    fn request(method: &str, target: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: method.into(),
            target: target.into(),
            headers: Headers::from_raw(headers.iter().copied()),
            body: vec![],
        }
    }

    fn database(label: &str) -> Db {
        let db = Db::new(label);
        let mut c = db.connect();
        c.batch_execute(
            "ALTER TABLE conversations ADD strict_moderation boolean;
             INSERT INTO reports VALUES('r1',7),('r0',NULL);
             INSERT INTO conversations(zid,owner,strict_moderation) VALUES(7,1,false);",
        )
        .unwrap();
        for comment in &report().comments {
            c.execute(
                "INSERT INTO comments(zid,tid,mod) VALUES($1,$2,1)",
                &[&ZID, &comment.id],
            )
            .unwrap();
        }
        db
    }

    fn app(db: &Db) -> Arc<App> {
        let cfg = crate::config::Config {
            listen: String::new(),
            math_env: "test".into(),
            cache_size: 10,
            pca_cache_size: 10,
            pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
            dev_mode: true,
            use_network_host: false,
            production: true,
            pool: pool_limits(),
        };
        let mut app = App::new(&cfg, db.pool(pool_limits()));
        app.delphi_topic_report_db = Some(db.pool(pool_limits()));
        app.delphi_topic_report_env = "shadow-test".into();
        stores(&app, Stored::default());
        Arc::new(app)
    }

    async fn ask(app: &Arc<App>, target: &str, headers: &[(&str, &str)]) -> Outgoing {
        route::handle(app.clone(), request("GET", target, headers)).await
    }

    fn stores(app: &App, stored: Stored) {
        *lock(&app.delphi_topic_report.0.fixture) = Some(Arc::new(move || stored.clone()));
    }

    fn served(out: &Outgoing) -> Report {
        assert_eq!(out.status, 200, "{}", String::from_utf8_lossy(&bytes(out)));
        response_report(&bytes(out))
    }

    const TARGET: &str = "/api/v3/delphi/topicReport?report_id=r1";

    fn vote_history(c: &mut postgres::Client) {
        c.batch_execute(
            "CREATE TABLE IF NOT EXISTS votes(zid integer, pid integer, tid integer,
            vote smallint, high_priority boolean, created bigint);
            CREATE INDEX ON votes(zid);",
        )
        .unwrap();
    }

    fn append_vote(
        c: &mut impl postgres::GenericClient,
        choice: crate::votes::VoteChoice,
        important: bool,
    ) {
        let stored =
            i16::try_from(crate::votes::StorageConvention::CURRENT.encode(choice)).unwrap();
        c.execute(
            "INSERT INTO votes(zid,pid,tid,vote,high_priority,created) VALUES($1,1,2,$2,$3,203)",
            &[&ZID, &stored, &important],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn raw_counts_include_revotes_passes_importance_and_held_back_comments() {
        let db = tokio::task::spawn_blocking(|| {
            let db = database("report_counts");
            vote_history(&mut db.connect());
            db
        })
        .await
        .unwrap();
        let app = app(&db);
        let baseline = report().comments.len() as u64;
        stores(&app, captured(&report(), 0, baseline));
        let first = ask(&app, TARGET, &[]).await;
        assert_eq!(first.status, 200);
        let tag = header(&first, "ETag").unwrap().to_owned();
        let value: serde_json::Value = serde_json::from_slice(&bytes(&first)).unwrap();
        assert_eq!(value["freshness"]["status"], "fresh");
        let config = db.config.clone();
        // Uncommitted submissions remain invisible; creation timestamps are
        // identical. Only committed raw rows change the later observation.
        let (ready, wait_ready) = tokio::sync::oneshot::channel();
        let (commit, wait_commit) = std::sync::mpsc::channel();
        let writer = tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            let mut tx = c.transaction().unwrap();
            use crate::votes::VoteChoice::{Agree, Disagree, Pass};
            for (choice, important) in [
                (Agree, false),
                (Disagree, false),
                (Pass, false),
                (Agree, true),
            ] {
                append_vote(&mut tx, choice, important);
            }
            tx.execute(
                "INSERT INTO comments(zid,tid,mod,active) VALUES($1,999,1,false)",
                &[&ZID],
            )
            .unwrap();
            ready.send(()).unwrap();
            wait_commit.recv().unwrap();
            tx.commit().unwrap();
        });
        wait_ready.await.unwrap();
        let unchanged = ask(&app, TARGET, &[("if-none-match", &tag)]).await;
        if unchanged.status != 304 {
            assert_eq!(unchanged.status, 200);
            let value: serde_json::Value = serde_json::from_slice(&bytes(&unchanged)).unwrap();
            assert_eq!(value["freshness"]["status"], "fresh");
            assert_eq!(value["freshness"]["new_votes"], 0);
            assert_eq!(value["freshness"]["new_comments"], 0);
        }
        commit.send(()).unwrap();
        writer.await.unwrap();
        let next = ask(&app, TARGET, &[("if-none-match", &tag)]).await;
        assert_eq!(served(&next), report());
        let value: serde_json::Value = serde_json::from_slice(&bytes(&next)).unwrap();
        assert_eq!(
            value["freshness"],
            serde_json::json!({"status":"stale",
            "captured_at_ms":report().read_at_ms, "checked_at_ms":value["freshness"]["checked_at_ms"], "new_votes":4, "new_comments":1})
        );
        assert!(value["freshness"]["checked_at_ms"].as_u64().unwrap() >= report().read_at_ms);
        assert_ne!(header(&next, "ETag"), Some(tag.as_str()));
        let config = db.config.clone();
        tokio::task::spawn_blocking(move || {
            config
                .connect(postgres::NoTls)
                .unwrap()
                .execute(
                    "INSERT INTO comments(zid,tid,mod,active) VALUES($1,1000,1,false)",
                    &[&ZID],
                )
                .unwrap();
        })
        .await
        .unwrap();
        let comment_only = ask(&app, TARGET, &[]).await;
        let value: serde_json::Value = serde_json::from_slice(&bytes(&comment_only)).unwrap();
        assert_eq!(value["freshness"]["new_votes"], 4);
        assert_eq!(value["freshness"]["new_comments"], 2);
        // The same observation compares against the explicitly selected version.
        let old = report();
        let new = later(&old);
        stores(
            &app,
            with_older(
                &captured(&new, 4, baseline + 2),
                &captured(&old, 0, baseline),
            ),
        );
        let current = ask(&app, TARGET, &[]).await;
        let value: serde_json::Value = serde_json::from_slice(&bytes(&current)).unwrap();
        assert_eq!(value["freshness"]["status"], "fresh");
        let historical = ask(
            &app,
            &format!("{TARGET}&version={}", old.numbers_sha256().unwrap()),
            &[],
        )
        .await;
        let value: serde_json::Value = serde_json::from_slice(&bytes(&historical)).unwrap();
        assert_eq!(value["freshness"]["new_votes"], 4);
        assert_eq!(value["freshness"]["new_comments"], 2);
        tokio::task::spawn_blocking(move || drop((app, db)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_blocked_count_preserves_the_report_and_recovers_from_unknown() {
        let db = tokio::task::spawn_blocking(|| {
            let db = database("report_count_timeout");
            vote_history(&mut db.connect());
            db
        })
        .await
        .unwrap();
        let app = app(&db);
        stores(&app, captured(&report(), 0, report().comments.len() as u64));
        let config = db.config.clone();
        let (ready, wait_ready) = tokio::sync::oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            let mut tx = c.transaction().unwrap();
            tx.batch_execute("LOCK TABLE votes IN ACCESS EXCLUSIVE MODE")
                .unwrap();
            ready.send(()).unwrap();
            wait_release.recv().unwrap();
            tx.rollback().unwrap();
        });
        wait_ready.await.unwrap();
        let blocked = ask(&app, TARGET, &[]).await;
        assert_eq!(served(&blocked), report());
        assert_eq!(header(&blocked, "Retry-After"), None);
        let value: serde_json::Value = serde_json::from_slice(&bytes(&blocked)).unwrap();
        assert_eq!(value["freshness"]["status"], "unknown");
        assert_eq!(value["freshness"]["reason"], "observation_unavailable");
        assert!(value["freshness"]["checked_at_ms"].as_u64().unwrap() > 0);
        assert!(value["freshness"].get("new_votes").is_none());
        let unknown_tag = header(&blocked, "ETag").unwrap().to_owned();
        // A baseline-free report does not wait on the vote table at all.
        stores(&app, take_apart(&report()));
        let legacy = ask(&app, TARGET, &[]).await;
        assert_eq!(legacy.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&bytes(&legacy)).unwrap();
        assert_eq!(value["freshness"]["status"], "unknown");
        let mut legacy_atom = take_apart(&report());
        legacy_atom.captures.insert(
            report().numbers_sha256().unwrap(),
            json(&serde_json::json!({
                "schema": "polis-topic-report.inputs/1",
                "inputs": {"read_at_ms": report().read_at_ms}
            })),
        );
        stores(&app, legacy_atom);
        let legacy = ask(&app, TARGET, &[]).await;
        assert_eq!(legacy.status, 200);
        let value: serde_json::Value = serde_json::from_slice(&bytes(&legacy)).unwrap();
        assert_eq!(value["freshness"]["status"], "unknown");
        release.send(()).unwrap();
        blocker.await.unwrap();
        stores(&app, captured(&report(), 0, report().comments.len() as u64));
        let recovered = ask(&app, TARGET, &[("if-none-match", &unknown_tag)]).await;
        assert_eq!(served(&recovered), report());
        let value: serde_json::Value = serde_json::from_slice(&bytes(&recovered)).unwrap();
        assert_eq!(value["freshness"]["status"], "fresh");
        assert_ne!(header(&recovered, "ETag"), Some(unknown_tag.as_str()));
        // A replica behind either captured total is unknown, never zero.
        for (votes, comments) in [
            (1, report().comments.len() as u64),
            (0, report().comments.len() as u64 + 1),
        ] {
            stores(&app, captured(&report(), votes, comments));
            let regressed = ask(&app, TARGET, &[]).await;
            assert_eq!(served(&regressed), report());
            let value: serde_json::Value = serde_json::from_slice(&bytes(&regressed)).unwrap();
            assert_eq!(value["freshness"]["reason"], "observation_incomparable");
            assert!(value["freshness"]["checked_at_ms"].as_u64().unwrap() > 0);
            assert!(value["freshness"].get("new_votes").is_none());
        }
        tokio::task::spawn_blocking(move || drop((app, db)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_request_is_answered_from_what_is_stored_and_shown_now() {
        let db = tokio::task::spawn_blocking(|| database("report_whole"))
            .await
            .unwrap();
        let app = app(&db);
        // The assembly fixture starts without any stored document.
        let out = ask(&app, TARGET, &[]).await;
        assert_eq!(out.status, 200);
        assert_eq!(
            String::from_utf8(bytes(&out)).unwrap(),
            r#"{"status":"success","message":"No topic report is stored for this conversation","report_id":"r1","reason":"not_stored"}"#
        );
        stores(&app, take_apart(&report()));
        let out = ask(&app, TARGET, &[]).await;
        assert_eq!(served(&out), report());
        assert_eq!(
            header(&out, "Content-Type"),
            Some("application/json; charset=utf-8")
        );
        let tag = header(&out, "ETag").unwrap().to_owned();
        // A client that holds it, the gzip of it, and a HEAD.
        let again = ask(&app, TARGET, &[("if-none-match", &tag)]).await;
        assert_eq!((again.status, bytes(&again).len()), (304, 0));
        let gzip = ask(&app, TARGET, &[("accept-encoding", "gzip")]).await;
        assert_eq!(header(&gzip, "Content-Encoding"), Some("gzip"));
        assert_eq!(header(&gzip, "ETag"), Some(tag.as_str()));
        assert!(bytes(&gzip).len() < bytes(&out).len() / 2);
        let head = route::handle(app.clone(), request("HEAD", TARGET, &[])).await;
        assert_eq!(head.status, 200);
        // Signed in or not, the answer is the same.
        let signed = ask(&app, TARGET, &[("authorization", "Bearer nobody")]).await;
        assert_eq!(bytes(&signed), bytes(&out));

        // Every way a comment stops being shown reaches the next request.
        let reader: Report = serde_json::from_str(READER).unwrap();
        for (gone, back) in [
            ("mod=-1", "mod=1"),
            ("active=false", "active=true"),
            ("velocity=0", "velocity=1"),
            ("zid=8", "zid=7"),
        ] {
            let (gone, back) = (
                format!("UPDATE comments SET {gone} WHERE tid=2"),
                format!("UPDATE comments SET {back} WHERE tid=2"),
            );
            let config = db.config.clone();
            let run = move |sql: String| {
                let config = config.clone();
                tokio::task::spawn_blocking(move || {
                    config
                        .connect(postgres::NoTls)
                        .unwrap()
                        .execute(&sql, &[])
                        .unwrap()
                })
            };
            assert_eq!(run(gone.clone()).await.unwrap(), 1);
            let out = ask(&app, TARGET, &[("if-none-match", &tag)]).await;
            assert_eq!(served(&out), reader.without_texts(), "{gone}");
            assert_eq!(run(back).await.unwrap(), 1);
            let out = ask(&app, TARGET, &[("if-none-match", &tag)]).await;
            assert_eq!(out.status, 304, "{gone}");
        }
        // One nobody has looked at is shown, except under strict moderation.
        let config = db.config.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            c.execute("UPDATE comments SET mod=0 WHERE tid=2", &[])
                .unwrap();
        })
        .await
        .unwrap();
        assert_eq!(served(&ask(&app, TARGET, &[]).await), report());
        let config = db.config.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            c.execute("UPDATE conversations SET strict_moderation=true", &[])
                .unwrap();
        })
        .await
        .unwrap();
        assert_eq!(
            served(&ask(&app, TARGET, &[]).await),
            reader.without_texts()
        );
        // Two forms were made for all of that.
        assert_eq!(app.delphi_topic_report.0.made.load(Ordering::Relaxed), 2);

        for (target, status) in [
            ("/api/v3/delphi/topicReport", 400),
            ("/api/v3/delphi/topicReport?report_id=", 400),
            ("/api/v3/delphi/topicReport?report_id=r2", 404),
            ("/api/v3/delphi/topicReport?report_id=r0", 404),
            // Node's, whose answer for this path is 404.
            ("/api/v3/delphi/topicReport?report_id=r1&x=1", 502),
            ("/api/v3/delphi/topicReport?report_id=r1&report_id=r1", 502),
            ("/api/v3/delphi/topicReport?report_id=r%201", 502),
        ] {
            assert_eq!(ask(&app, target, &[]).await.status, status, "{target}");
        }
        let post = route::handle(app.clone(), request("POST", TARGET, &[])).await;
        assert_eq!(post.status, 502);
        // Too much stored is refused, and nothing is cut short.
        let mut much = take_apart(&report());
        much.narratives.push(vec![b' '; MAX_STORED_BYTES]);
        stores(&app, much);
        assert_eq!(ask(&app, TARGET, &[]).await.status, 422);
        let mut many = take_apart(&report());
        many.documents = vec![many.documents[0].clone(); MAX_DOCUMENTS + 1];
        stores(&app, many);
        assert_eq!(ask(&app, TARGET, &[]).await.status, 422);
        // A comment moderated out while the report is being read is out of it.
        let config = db.config.clone();
        *lock(&app.delphi_topic_report.0.fixture) = Some(Arc::new(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            c.batch_execute("UPDATE conversations SET strict_moderation=false; UPDATE comments SET mod=-1 WHERE tid=2")
                .unwrap();
            take_apart(&report())
        }));
        let config = db.config.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            c.batch_execute("UPDATE comments SET mod=1").unwrap();
        })
        .await
        .unwrap();
        assert_eq!(
            served(&ask(&app, TARGET, &[]).await),
            reader.without_texts()
        );
        tokio::task::spawn_blocking(move || drop((app, db)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn version_requests_never_fall_back_to_newer_numbers() {
        let db = tokio::task::spawn_blocking(|| database("report_versions"))
            .await
            .unwrap();
        let app = app(&db);
        let old = report();
        let new = later(&old);
        assert_eq!(
            ask(
                &app,
                &format!("{TARGET}&version={}", old.numbers_sha256().unwrap()),
                &[]
            )
            .await
            .status,
            404
        );
        stores(&app, with_older(&take_apart(&new), &take_apart(&old)));
        let latest = ask(&app, TARGET, &[]).await;
        assert_eq!(served(&latest), new);
        let version = old.numbers_sha256().unwrap();
        let target = format!("{TARGET}&version={version}");
        let dated = ask(
            &app,
            &target,
            &[("if-none-match", header(&latest, "ETag").unwrap())],
        )
        .await;
        assert_eq!(served(&dated), old);
        assert_eq!(
            ask(
                &app,
                &target,
                &[("if-none-match", header(&dated, "ETag").unwrap())]
            )
            .await
            .status,
            304
        );
        assert_eq!(
            ask(&app, &format!("{TARGET}&version={}", "0".repeat(64)), &[])
                .await
                .status,
            404
        );
        for invalid in [
            "version=short".to_owned(),
            "version=".to_owned(),
            format!("version={version}&version={version}"),
            format!("version={}", "G".repeat(64)),
        ] {
            assert_eq!(
                ask(&app, &format!("{TARGET}&{invalid}"), &[]).await.status,
                502
            );
        }
        tokio::task::spawn_blocking(move || drop((app, db)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_route_sheds_its_own_load() {
        let db = tokio::task::spawn_blocking(|| database("report_shed"))
            .await
            .unwrap();
        let app = app(&db);
        stores(&app, take_apart(&report()));
        let state = &app.delphi_topic_report;
        let held: Vec<Place> = (0..MAX_IN_FLIGHT).map(|_| state.admit().unwrap()).collect();
        let before = app
            .delphi_topic_report_db
            .as_ref()
            .unwrap()
            .evidence
            .snapshot();
        let out = ask(&app, TARGET, &[]).await;
        assert_eq!((out.status, header(&out, "Retry-After")), (503, Some("1")));
        // It read nothing.
        let after = app
            .delphi_topic_report_db
            .as_ref()
            .unwrap()
            .evidence
            .snapshot();
        assert_eq!(before, after);
        drop(held);
        assert_eq!(served(&ask(&app, TARGET, &[]).await), report());
        // A request that waits too long is answered, and lets its place go.
        let maker = state.0.maker.clone().lock_owned().await;
        stores(&app, take_apart(&later(&report())));
        let asked = Instant::now();
        assert_eq!(ask(&app, TARGET, &[]).await.status, 503);
        assert!(asked.elapsed() >= DEADLINE);
        assert_eq!(state.0.places.available_permits(), MAX_IN_FLIGHT);
        assert_eq!(state.0.making.available_permits(), MAX_MAKING);
        drop(maker);
        // A login that may not read what it needs is a 500 that names nothing.
        let config = db.config.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = config.connect(postgres::NoTls).unwrap();
            c.batch_execute("ALTER TABLE comments RENAME TO comments_gone")
                .unwrap();
        })
        .await
        .unwrap();
        let out = ask(&app, TARGET, &[]).await;
        assert_eq!(out.status, 500);
        assert!(!String::from_utf8_lossy(&bytes(&out)).contains("comments"));
        tokio::task::spawn_blocking(move || drop((app, db)))
            .await
            .unwrap();
    }
}
