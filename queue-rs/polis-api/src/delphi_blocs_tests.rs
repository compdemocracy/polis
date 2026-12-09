use super::*;
use serde_json::{Value, json};

pub(super) fn fixture() -> Value {
    let source = json!({"run":"00000000-0000-4000-8000-000000000001","selection":"participant_visible/1","artifact_sha256":"a".repeat(64),"embedding_sha256":"b".repeat(64),"input_sha256":"c".repeat(64),"capture_ms":1000,"math_tick":7});
    let rule = json!({"version":"blocs-rules/1","minimum_observed":50,"minimum_variance":0.4,"minimum_neighbours":4,"maximum_set":10,"near_copy_cosine":0.93,"minimum_core":3,"minimum_signed_correlation":0.15,"minimum_pair_people":20,"minimum_display_people":100,"minimum_excess":0.08,"half_splits":8,"null_worlds":30,"folds":5,"cv_repeats":3,"component_grid":[3,4,6,8,12,16,24,40],"pca_iterations":64,"pca_seed":42,"orientation_sweeps":32,"split_seed":21,"cv_seed":100,"null_seed":900,"descriptive_null_seed":10900,"drawing_seed":3,"tie_order":"ascending","pair_denominator":"two votes","display_denominator":"three votes"});
    json!({"schema":"polis-blocs/1","code_sha256":"d".repeat(64),"rule":rule,"source":source,"counts":{"conversation_people":0,"captured_people":0,"analysis_people":0,"grouped_people":0,"ungrouped_people":0,"latest_pairs":0,"submitted_statements":0,"visible_statements":0,"analysis_statements":0,"geometric_seeds":0,"completely_validated_seeds":0,"drawn_people":0},"evidence":"insufficient_evidence","reason":"no eligible people","method":"Measured on held-out people","cosine_cutoff":null,"groups":[],"statements":[],"topic_sets":[],"sets":[],"introductory_statements":[null,null],"geometry":"undrawable","drawing_statements":[],"drawing":[]})
}
fn stored(value: &Value) -> Stored {
    Stored {
        documents: vec![serde_json::to_vec(value).unwrap()],
        ..Stored::default()
    }
}
#[test]
fn empty_document_is_success_not_missing() {
    let read = Read {
        stored: stored(&fixture()),
        shown: vec![],
        version: None,
        activity: None,
    };
    let form = make(&read, read.stored.digest());
    let body = form.body.unwrap();
    let v: Value = serde_json::from_slice(&body.plain).unwrap();
    assert_eq!(v["sets"], json!([]));
    assert_eq!(v["freshness"]["status"], "unknown");
    assert_eq!(
        miniz_oxide::inflate::decompress_to_vec(&body.gzip[10..body.gzip.len() - 8]).unwrap(),
        body.plain
    );
}
#[test]
fn unknown_version_never_substitutes_latest() {
    let read = Read {
        stored: stored(&fixture()),
        shown: vec![],
        version: Some("f".repeat(64)),
        activity: None,
    };
    assert!(matches!(
        make(&read, read.stored.digest()).body,
        Err(Refused::UnknownVersion)
    ));
}
#[test]
fn invalid_counts_and_shapes_refuse() {
    let mut f = fixture();
    f["counts"]["drawn_people"] = json!(1);
    assert!(document::decode(&serde_json::to_vec(&f).unwrap()).is_err());
    f = fixture();
    f["source"]["input_sha256"] = json!("invalid");
    assert!(document::decode(&serde_json::to_vec(&f).unwrap()).is_err());
    assert!(matches!(
        document::decode(&vec![b' '; 1024 * 1024 + 1]),
        Err(Refused::TooLarge)
    ));
}
#[test]
fn freshness_counts_regression_and_failure() {
    let f = fixture();
    let mut s = stored(&f);
    let d = document::decode(&s.documents[0]).unwrap();
    let capture = Capture::new(
        &"c".repeat(64),
        1000,
        Some(polis_topic_map::blocs_storage::capture::CaptureFreshness {
            vote_count: 5,
            comment_count: 3,
        }),
        polis_topic_map::blocs_storage::capture::CaptureMath {
            env: "test".into(),
            tick: 7,
        },
        "00000000-0000-4000-8000-000000000001",
        None,
    )
    .unwrap();
    s.captures
        .insert(d.digest.clone(), capture.encode().unwrap().into_bytes());
    for (v, c, time, status) in [
        (Some(5), Some(3), 1001, "fresh"),
        (Some(6), Some(3), 1001, "stale"),
        (Some(4), Some(3), 1001, "unknown"),
        (Some(5), Some(2), 1001, "unknown"),
        (Some(5), Some(3), 999, "unknown"),
        (None, None, 1001, "unknown"),
    ] {
        let value = serde_json::to_value(
            freshness(
                &d,
                &s,
                Some(&Activity {
                    votes: v,
                    comments: c,
                    checked_at_ms: time,
                }),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(value["status"], status);
        if status == "unknown" {
            assert!(value.get("new_votes").is_none());
        }
    }
}
#[test]
fn resources_are_bounded_and_assembly_is_shared() {
    assert_eq!(pool_limits().size, 2);
    assert_eq!(MAX_IN_FLIGHT, 4);
    let state = State::default();
    let places: Vec<_> = (0..4).map(|_| state.admit().unwrap()).collect();
    assert!(state.admit().is_none());
    drop(places);
    assert!(state.admit().is_some());
    let report = crate::delphi_topic_report::State::default();
    let blocs = State::with_budget(report.assembly_budget());
    assert!(Arc::ptr_eq(&blocs.0.maker, &report.assembly_budget()));
}

pub(super) fn positive() -> Value {
    serde_json::from_str(include_str!(
        "../../../client-topic-report/test/blocs.fixture.json"
    ))
    .unwrap()
}
#[test]
fn hidden_core_removes_set_classes_examples_and_votes() {
    let d = document::decode(&serde_json::to_vec(&positive()).unwrap()).unwrap();
    let filtered = d.for_reader(&BTreeSet::from([1]));
    assert_eq!(filtered.withheld_sets, 1);
    assert!(filtered.sets.is_empty());
    assert_eq!(filtered.introductory_statements, [None, None]);
    assert!(filtered.statements.iter().all(|s| s.id != 1));
    assert_eq!(filtered.drawing_statements, vec![0, 2, 3]);
    assert!(
        filtered
            .drawing
            .iter()
            .all(|p| p.classes.is_empty() && p.votes.len() == 3)
    );
    assert_eq!(filtered.counts.analysis_people, 300);
    let neighbour = d.for_reader(&BTreeSet::from([3]));
    assert_eq!(neighbour.sets.len(), 1);
    assert!(neighbour.sets[0].excluded_neighbours.is_empty());
    assert!(!neighbour.sets[0].selector.ids.contains(&3));
    assert!(neighbour.sets[0].validation.is_empty());
}
#[test]
fn visibility_and_observation_are_cache_identity() {
    let d = positive();
    let read = Read {
        stored: stored(&d),
        shown: vec![0, 1, 2, 3],
        version: None,
        activity: Some(Activity {
            votes: Some(1),
            comments: Some(4),
            checked_at_ms: 1001,
        }),
    };
    let digest = read.stored.digest();
    let state = State::default();
    state.keep(Arc::new(make(&read, digest)));
    assert!(
        state
            .kept(&digest, &read.shown, None, read.activity.as_ref())
            .is_some()
    );
    assert!(
        state
            .kept(&digest, &[0, 2, 3], None, read.activity.as_ref())
            .is_none()
    );
    assert!(
        state
            .kept(&digest, &read.shown, None, Some(&Activity::unavailable()))
            .is_none()
    );
}

#[test]
fn disabled_and_nonmatching_requests_fall_back() {
    use crate::delphi_topic_map::tests::{app, get};
    let mut app = app();
    let request = get("/api/v3/delphi/blocs?report_id=r2fixture");
    assert!(parse(&app, &request).is_none());
    // Parsing only: the dummy pool is never asked for a connection.
    app.delphi_blocs_db = Some(app.db.clone());
    assert!(parse(&app, &request).is_some());
    for path in [
        "/api/v3/delphi/blocsx?report_id=r2fixture",
        "/api/v3/delphi/blocs?report_id=a&report_id=b",
        "/api/v3/delphi/blocs?report_id=a&unknown=1",
        "/api/v3/delphi/blocs?report_id=a&version=bad",
    ] {
        assert!(parse(&app, &get(path)).is_none());
    }
    let mut request = request;
    request.method = "POST".into();
    assert!(parse(&app, &request).is_none());
    request.method = "HEAD".into();
    assert!(parse(&app, &request).is_some());
    request.body = vec![b'x'];
    assert!(parse(&app, &request).is_none());
    assert!(Arc::ptr_eq(
        &app.delphi_blocs.0.maker,
        &app.delphi_topic_report.assembly_budget()
    ));
}
#[tokio::test]
async fn cold_blocs_assembly_waits_for_the_report_budget() {
    let app = crate::delphi_topic_map::tests::app();
    let maker = app.delphi_topic_report.assembly_budget().lock_owned().await;
    let state = app.delphi_blocs.clone();
    let place = state.admit().unwrap();
    let work = state.clone();
    let task = tokio::spawn(async move {
        let read = Read {
            stored: stored(&positive()),
            shown: vec![0, 1, 2, 3],
            version: None,
            activity: None,
        };
        work.form(read, place).await
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while state.0.making.available_permits() == MAX_MAKING {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!task.is_finished());
    assert_eq!(state.0.places.available_permits(), MAX_IN_FLIGHT - 1);
    drop(maker);
    assert!(task.await.unwrap().unwrap().body.is_ok());
    assert_eq!(state.0.places.available_permits(), MAX_IN_FLIGHT);
}
