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

/// The document and its texts as their jobs store them.
fn take_apart(report: &Report) -> Stored {
    Stored {
        documents: vec![json(&report.without_texts())],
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
        how_groups_differ: both(&newer.how_groups_differ, &older.how_groups_differ),
        narratives: both(&newer.narratives, &older.narratives),
        statements: both(&newer.statements, &older.statements),
    }
}

fn served(stored: &Stored) -> (Option<Report>, Vec<LeftOut>) {
    let (candidates, left_out) = assemble(stored);
    (choose(candidates), left_out)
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
fn a_comment_not_shown_now_takes_its_sentences_with_it() {
    let report = report();
    let all: Vec<i32> = report.comments.iter().map(|c| c.id).collect();
    let form = |shown: Vec<i32>| {
        let stored = take_apart(&report);
        let digest = stored.digest();
        let (form, left_out) = make(&Read { stored, shown }, digest);
        assert_eq!(left_out, []);
        form.unwrap()
    };
    // Comments newer than the report change nothing of it.
    let whole = form(all.iter().copied().chain([1000, 1001]).collect());
    assert_eq!(
        serde_json::from_slice::<Report>(&whole.plain).unwrap(),
        report
    );
    let without = form(all.iter().copied().filter(|id| *id != 2).collect());
    let reader: Report = serde_json::from_str(READER).unwrap();
    assert_eq!(
        serde_json::from_slice::<Report>(&without.plain).unwrap(),
        reader
    );
    assert_ne!(whole.tag, without.tag);
    // Nothing shown is nothing read, never everything.
    let none: Report = serde_json::from_slice(&form(vec![]).plain).unwrap();
    assert_eq!(none.comments, []);
    assert_eq!(none.held_back as usize, all.len());
    assert!(none.how_groups_differ.is_none());
}

#[test]
fn a_newer_document_is_served_when_as_much_of_it_is_written() {
    let old = report();
    let new = later(&old);
    assert_ne!(old.numbers_sha256(), new.numbers_sha256());
    let before = take_apart(&old);
    // Its numbers alone: the older one stays, whole.
    let numbers = take_apart(&new);
    assert_eq!(
        served(&with_older(&numbers, &before)),
        (Some(old.clone()), vec![])
    );
    // One text is missing: the older one stays, and takes none of the newer's.
    let mut nearly = rewritten(&old, &new);
    nearly.narratives.pop().unwrap();
    assert_eq!(
        served(&with_older(&nearly, &before)),
        (Some(old.clone()), vec![])
    );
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

/// The share of the texts a document is given counts, not how many: a newer
/// report that is given fewer is served once they are written.
#[test]
fn a_newer_document_with_fewer_texts_to_write_is_served_when_they_are() {
    let candidate = |written, given, at| {
        let mut report = report();
        report.read_at_ms = at;
        Candidate {
            report,
            written,
            given,
        }
    };
    let chosen = |list: &[(usize, usize)]| {
        let list = list
            .iter()
            .enumerate()
            .map(|(i, (w, g))| candidate(*w, *g, i as u64))
            .collect();
        choose(list).map(|r| r.read_at_ms)
    };
    assert_eq!(chosen(&[(3, 3), (11, 11)]), Some(0));
    assert_eq!(chosen(&[(2, 3), (11, 11)]), Some(1));
    assert_eq!(chosen(&[(2, 3), (6, 11)]), Some(0));
    assert_eq!(chosen(&[(0, 0), (1, 11)]), Some(1));
    assert_eq!(chosen(&[(0, 0), (0, 11)]), Some(0));
    assert_eq!(chosen(&[]), None);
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
    assert!(!format!("{left_out:?}").contains("secret"));
    // With no other text on the groups there is none, and the rest stays.
    stored.how_groups_differ.truncate(1);
    let mut without = report;
    without.how_groups_differ = None;
    assert_eq!(served(&stored).0, Some(without));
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
        let (form, _) = make(
            &Read {
                stored,
                shown: vec![],
            },
            digest,
        );
        assert_eq!(form.err(), Some(Refused::Unreadable));
    }
}

impl std::fmt::Debug for Form {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Form({})", self.tag)
    }
}

#[test]
fn the_env_is_a_shadows() {
    assert_eq!(env_from_setting(Some("shadow-a")).unwrap(), "shadow-a");
    for value in [None, Some(""), Some("prod")] {
        assert!(env_from_setting(value).is_err());
    }
}

fn read_of(stored: Stored, shown: &[i32]) -> Read {
    Read {
        stored,
        shown: shown.to_vec(),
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

/// Making forms is at most a tenth of one CPU over time: the next one waits.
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
fn the_forms_kept_are_bounded_and_the_least_used_goes_first() {
    let state = State::default();
    let form = |n: u8, bytes| {
        Arc::new(Form {
            stored: [n; 32],
            comments: vec![],
            held_back: BTreeSet::new(),
            plain: vec![0; bytes],
            gzip: vec![],
            tag: String::new(),
        })
    };
    for n in 0..FORMS_KEPT as u8 {
        state.keep(form(n, 1));
    }
    assert!(state.kept(&[0; 32], &[]).is_some());
    state.keep(form(200, 1));
    assert!(state.kept(&[0; 32], &[]).is_some());
    assert!(state.kept(&[1; 32], &[]).is_none());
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
        Arc::new(app)
    }

    async fn ask(app: &Arc<App>, target: &str, headers: &[(&str, &str)]) -> Outgoing {
        route::handle(app.clone(), request("GET", target, headers)).await
    }

    fn served(out: &Outgoing) -> Report {
        assert_eq!(out.status, 200, "{}", String::from_utf8_lossy(&bytes(out)));
        serde_json::from_slice(&bytes(out)).unwrap()
    }

    const TARGET: &str = "/api/v3/delphi/topicReport?report_id=r1";

    #[tokio::test]
    async fn the_request_is_answered_from_what_is_stored_and_shown_now() {
        let db = tokio::task::spawn_blocking(|| database("report_whole"))
            .await
            .unwrap();
        let app = app(&db);
        // Nothing is stored: the function that reads it finds nothing yet.
        let out = ask(&app, TARGET, &[]).await;
        assert_eq!(out.status, 200);
        assert_eq!(
            String::from_utf8(bytes(&out)).unwrap(),
            r#"{"status":"success","message":"No topic report is stored for this conversation","report_id":"r1","reason":"not_stored"}"#
        );
        *lock(&app.delphi_topic_report.0.fixture) = Some(take_apart(&report()));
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
            assert_eq!(served(&out), reader, "{gone}");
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
        assert_eq!(served(&ask(&app, TARGET, &[]).await), reader);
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
        *lock(&app.delphi_topic_report.0.fixture) = Some(much);
        assert_eq!(ask(&app, TARGET, &[]).await.status, 422);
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
        *lock(&app.delphi_topic_report.0.fixture) = Some(take_apart(&report()));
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
