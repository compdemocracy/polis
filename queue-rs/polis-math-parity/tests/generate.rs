//! The generated cases: the same seed makes the same bytes, every case passes
//! its own sign self-check and refuses a flipped declaration, each shape is
//! the shape it names, and the two long shapes are parameters only (never
//! generated here).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use polis_math_parity::case::{Case, CaseError, MODERATION, Tier};
use polis_math_parity::generate::{
    BASE_MS, DEFAULT_SEED, GENERATOR, GENERATOR_VERSION, GenerateError, PPM, SHORT_CELLS_MAX,
    SHORT_FILE_BYTES_MAX, Shape, Spec, catalogue, regenerate,
};
use polis_math_parity::sha256_hex;
use polis_math_parity::votes::{
    SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE, StorageConvention, VoteChoice,
};

use VoteChoice::{Agree, Disagree, Pass};

fn short() -> Vec<Spec> {
    catalogue(DEFAULT_SEED)
        .into_iter()
        .filter(|spec| spec.tier() == Tier::Short)
        .collect()
}

fn case_of(shape: Shape) -> Case {
    Spec::new(shape, DEFAULT_SEED).generate().unwrap()
}

/// Every (pid, tid) a case's rows name, with every choice made there, in
/// file order.
fn cells(case: &Case) -> BTreeMap<(i32, i32), Vec<VoteChoice>> {
    let mut out: BTreeMap<(i32, i32), Vec<VoteChoice>> = BTreeMap::new();
    for v in &case.votes {
        out.entry((v.pid, v.tid)).or_default().push(v.choice);
    }
    out
}

#[test]
fn the_same_seed_gives_the_same_sha256_twice() {
    for spec in short() {
        let first = spec.generate().unwrap().to_json().unwrap();
        let second = spec.generate().unwrap().to_json().unwrap();
        assert_eq!(
            sha256_hex(first.as_bytes()),
            sha256_hex(second.as_bytes()),
            "{}",
            spec.id()
        );
        assert_eq!(first, second, "{}", spec.id());
    }
}

#[test]
fn another_seed_gives_other_rows_for_the_modelled_shapes() {
    for spec in short().into_iter().filter(|s| s.shape.modelled()) {
        let other = Spec {
            seed: DEFAULT_SEED + 1,
            ..spec
        };
        let (a, b) = (spec.generate().unwrap(), other.generate().unwrap());
        assert_ne!(a.id, b.id);
        assert_eq!(b.id, format!("{}-s{}", spec.id(), DEFAULT_SEED + 1));
        assert_ne!(a.votes, b.votes, "{}", spec.id());
    }
}

#[test]
fn every_short_case_reads_back_through_its_declared_sign_and_passes_its_self_check() {
    for spec in short() {
        let case = spec.generate().unwrap();
        let text = case.to_json().unwrap();
        // The file declares storage's sign, and its numbers are storage's.
        let file: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(file["source_agree"], SOURCE_AGREE_WIRE, "{}", spec.id());
        for (row, vote) in file["votes"].as_array().unwrap().iter().zip(&case.votes) {
            let number = row[3].as_i64().unwrap();
            assert_eq!(
                number,
                i64::from(StorageConvention::CURRENT.encode(vote.choice)),
                "{}",
                spec.id()
            );
        }
        let loaded = Case::from_json(text.as_bytes()).unwrap();
        assert_eq!(loaded.case, case, "{}", spec.id());
        assert_eq!(loaded.sha256, sha256_hex(text.as_bytes()));
        assert_eq!(loaded.case.to_json().unwrap(), text, "{}", spec.id());
        assert_eq!(regenerate(&loaded.case).unwrap(), case, "{}", spec.id());
    }
}

#[test]
fn every_short_case_with_agrees_or_disagrees_refuses_the_other_declaration() {
    let mut refused = 0;
    for spec in short() {
        let case = spec.generate().unwrap();
        let Some(check) = case.self_check else {
            assert!(
                case.votes.iter().all(|v| v.choice == Pass),
                "{}: rows that agree or disagree need a self-check",
                spec.id()
            );
            continue;
        };
        assert_ne!(check.agrees, check.disagrees, "{}", spec.id());
        // The same numbers declared the other way round read flipped.
        let text = case.to_json().unwrap().replacen(
            &format!("\"source_agree\":\"{SOURCE_AGREE_WIRE}\""),
            &format!("\"source_agree\":\"{SOURCE_AGREE_EXPORT}\""),
            1,
        );
        assert_eq!(
            Case::from_json(text.as_bytes()),
            Err(CaseError::SignFlipped {
                tid: check.tid,
                agrees: check.agrees,
                disagrees: check.disagrees,
            }),
            "{}",
            spec.id()
        );
        refused += 1;
    }
    assert!(refused >= 15, "{refused}");
}

#[test]
fn the_catalogue_is_the_designs_list_and_short_cases_are_small() {
    let names: Vec<&str> = catalogue(DEFAULT_SEED)
        .iter()
        .map(|s| s.shape.name())
        .collect();
    assert_eq!(names.len(), Shape::ALL.len());
    assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), names.len());
    for spec in catalogue(DEFAULT_SEED) {
        assert_eq!(Shape::parse(spec.shape.name()), Ok(spec.shape));
        assert_eq!(Shape::parse(&spec.id()), Ok(spec.shape));
        assert_eq!(spec.id(), format!("generated-{}", spec.shape.name()));
    }
    assert_eq!(short().len(), Shape::ALL.len() - 2);
    for spec in short() {
        assert!(spec.cells() <= SHORT_CELLS_MAX, "{}", spec.id());
        let case = spec.generate().unwrap();
        assert_eq!(case.tier, Tier::Short);
        let bytes = case.to_json().unwrap().len();
        assert!(bytes < SHORT_FILE_BYTES_MAX, "{}: {bytes} bytes", spec.id());
        let polis_math_parity::case::Source::Generated {
            generator,
            version,
            seed,
            params,
        } = &case.source
        else {
            panic!("{}: not a generated source", spec.id());
        };
        assert_eq!(
            (generator.as_str(), version.as_str(), *seed),
            (GENERATOR, GENERATOR_VERSION, DEFAULT_SEED)
        );
        assert_eq!(
            params,
            &serde_json::json!({
                "comments": spec.comments,
                "density_ppm": spec.density_ppm,
                "participants": spec.participants,
                "shape": spec.shape.name(),
            })
        );
        // Every row is on a listed comment, and times start at the base.
        let listed: BTreeSet<i32> = case.comments.iter().map(|c| c.tid).collect();
        assert!(
            case.votes.iter().all(|v| listed.contains(&v.tid)),
            "{}",
            spec.id()
        );
        assert!(
            case.votes.iter().all(|v| v.created_ms >= BASE_MS),
            "{}",
            spec.id()
        );
        assert_eq!(case.schedule.last().unwrap().votes, case.votes.len() as u64);
    }
}

#[test]
fn the_two_long_shapes_are_parameters_only() {
    let largest = Spec::new(Shape::LargestRealShape, DEFAULT_SEED);
    assert_eq!(
        (largest.participants, largest.comments, largest.density_ppm),
        (18_416, 9_030, 2_300)
    );
    assert_eq!(largest.tier(), Tier::Long);
    assert_eq!(largest.id(), "generated-largest-real-shape");
    let bg2050 = Spec::new(Shape::Bg2050Shape, DEFAULT_SEED);
    assert_eq!(
        (bg2050.participants, bg2050.comments, bg2050.density_ppm),
        (7_973, 7_730, 16_800)
    );
    assert_eq!(bg2050.tier(), Tier::Long);
    // Not generated here: they are the long tier's, made by command.
    let long: Vec<Shape> = catalogue(DEFAULT_SEED)
        .into_iter()
        .filter(|s| s.tier() == Tier::Long)
        .map(|s| s.shape)
        .collect();
    assert_eq!(long, vec![Shape::LargestRealShape, Shape::Bg2050Shape]);
}

#[test]
fn a_size_is_checked() {
    assert!(matches!(
        Spec::sized(Shape::TiesEverywhere, DEFAULT_SEED, 12, 6, PPM),
        Err(GenerateError::Size(_))
    ));
    assert!(matches!(
        Spec::sized(Shape::VeryDense, DEFAULT_SEED, 10, 10, PPM + 1),
        Err(GenerateError::Size(_))
    ));
    let small = Spec::sized(Shape::VerySparse, DEFAULT_SEED, 200, 100, 50_000).unwrap();
    assert_eq!(small.id(), "generated-very-sparse-200x100-50000ppm");
    let case = small.generate().unwrap();
    assert_eq!(regenerate(&case).unwrap(), case);
    assert!(matches!(
        Shape::parse("no-such-shape"),
        Err(GenerateError::UnknownShape(_))
    ));
}

#[test]
fn zero_votes_one_participant_one_comment() {
    let empty = case_of(Shape::ZeroVotes);
    assert!(empty.votes.is_empty());
    assert_eq!(empty.self_check, None);
    assert_eq!(empty.schedule.len(), 1);
    assert_eq!(empty.schedule[0].votes, 0);
    assert_eq!(empty.comments.len(), 5);

    let one = case_of(Shape::OneParticipant);
    assert!(one.votes.iter().all(|v| v.pid == 0));
    assert_eq!(cells(&one).len(), 8);

    let column = case_of(Shape::OneComment);
    assert!(column.votes.iter().all(|v| v.tid == 0));
    assert_eq!(column.comments.len(), 1);
    assert_eq!(cells(&column).len(), 20);

    let single = case_of(Shape::OneParticipantOneComment);
    assert_eq!(single.votes.len(), 1);
    assert_eq!(
        (
            single.votes[0].pid,
            single.votes[0].tid,
            single.votes[0].choice
        ),
        (0, 0, Agree)
    );
}

#[test]
fn all_passes_and_a_constant_column() {
    let passes = case_of(Shape::AllPasses);
    assert!(!passes.votes.is_empty());
    assert!(passes.votes.iter().all(|v| v.choice == Pass));
    assert_eq!(passes.self_check, None);

    let constant = case_of(Shape::ConstantColumn);
    let on_first: Vec<_> = constant.votes.iter().filter(|v| v.tid == 0).collect();
    assert_eq!(on_first.len(), 30);
    assert!(on_first.iter().all(|v| v.choice == Agree));
}

#[test]
fn a_participant_who_voted_on_everything_and_everyone_who_did() {
    let one = case_of(Shape::VotedOnEverything);
    let tids: BTreeSet<i32> = one
        .votes
        .iter()
        .filter(|v| v.pid == 0)
        .map(|v| v.tid)
        .collect();
    assert_eq!(tids.len(), 30);
    let others = one.votes.iter().filter(|v| v.pid != 0).count();
    assert!(others < 39 * 30 / 2, "{others}");

    let all = case_of(Shape::EveryoneOnEverything);
    assert_eq!(cells(&all).len(), 30 * 20);
    assert_eq!(all.votes.len(), 30 * 20);
}

#[test]
fn ties_everywhere() {
    let case = case_of(Shape::TiesEverywhere);
    let c = cells(&case);
    // Every participant voted on every comment once.
    assert_eq!(c.len(), 11 * 6);
    assert!(c.values().all(|v| v.len() == 1));
    let row = |pid: i32| -> Vec<VoteChoice> { (0..6).map(|tid| c[&(pid, tid)][0]).collect() };
    // Identical participants: three runs of identical rows.
    for pid in 0..5 {
        assert_eq!(row(pid), vec![Agree; 6]);
    }
    for pid in 5..9 {
        assert_eq!(row(pid), vec![Disagree; 6]);
    }
    for pid in 9..11 {
        assert_eq!(row(pid), vec![Pass; 6]);
    }
    // Identical comments: every column is the same, so every comment ranks
    // the same; the passing participants sit exactly between the other two
    // (in the math's matrix agree and disagree are opposite numbers, and
    // the pass is their midpoint).
    let column = |tid: i32| -> Vec<VoteChoice> { (0..11).map(|pid| c[&(pid, tid)][0]).collect() };
    for tid in 1..6 {
        assert_eq!(column(tid), column(0));
    }
    assert_eq!(
        (Agree.semantic_value() + Disagree.semantic_value()) / 2.0,
        Pass.semantic_value()
    );
    let check = case.self_check.unwrap();
    assert_eq!((check.tid, check.agrees, check.disagrees), (0, 5, 4));
}

#[test]
fn moderation_and_meta() {
    let [out, none, inn] = MODERATION;
    let some = case_of(Shape::ModeratedOut);
    let flags: BTreeSet<i8> = some.comments.iter().map(|c| c.moderated).collect();
    assert_eq!(flags, BTreeSet::from([out, none, inn]));
    // Votes on a moderated-out comment are still rows.
    let out_tids: BTreeSet<i32> = some
        .comments
        .iter()
        .filter(|c| c.moderated == out)
        .map(|c| c.tid)
        .collect();
    assert!(some.votes.iter().any(|v| out_tids.contains(&v.tid)));

    let all = case_of(Shape::AllModeratedOut);
    assert!(all.comments.iter().all(|c| c.moderated == out));

    let back = case_of(Shape::ModeratedOutAndBackIn);
    assert_eq!(back.schedule.len(), 3);
    let first = |update: usize| back.comments_at(update).unwrap()[0].moderated;
    assert_eq!((first(0), first(1), first(2)), (inn, out, inn));
    // Only comment 0 changes.
    for update in 0..3 {
        assert!(
            back.comments_at(update).unwrap()[1..]
                .iter()
                .all(|c| c.moderated == inn)
        );
    }
    assert!(back.schedule.windows(2).all(|w| w[0].votes < w[1].votes));

    let meta = case_of(Shape::MetaComments);
    let metas: Vec<i32> = meta
        .comments
        .iter()
        .filter(|c| c.is_meta)
        .map(|c| c.tid)
        .collect();
    assert_eq!(metas, vec![0, 5, 10]);
}

#[test]
fn revotes_equal_times_and_commits_out_of_order() {
    let revotes = case_of(Shape::Revotes);
    let twice: Vec<_> = cells(&revotes)
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .collect();
    assert!(twice.len() > 20, "{}", twice.len());
    // A revote is a later row with another choice, later in time too.
    for ((pid, tid), choices) in &twice {
        assert_ne!(choices[0], choices[1], "{pid},{tid}");
        let times: Vec<i64> = revotes
            .votes
            .iter()
            .filter(|v| (v.pid, v.tid) == (*pid, *tid))
            .map(|v| v.created_ms)
            .collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]), "{pid},{tid}");
    }
    assert!(
        revotes
            .votes
            .windows(2)
            .all(|w| w[0].created_ms < w[1].created_ms)
    );

    let equal = case_of(Shape::EqualTimeOppositeVotes);
    let pairs = equal
        .votes
        .windows(2)
        .filter(|w| {
            (w[0].pid, w[0].tid, w[0].created_ms) == (w[1].pid, w[1].tid, w[1].created_ms)
                && w[0].choice != Pass
                && w[1].choice != Pass
                && w[0].choice != w[1].choice
        })
        .count();
    assert!(pairs > 5, "{pairs}");

    let order = case_of(Shape::OutOfOrderCommits);
    let backwards = order
        .votes
        .windows(2)
        .filter(|w| w[1].created_ms < w[0].created_ms)
        .count();
    assert!(backwards > 10, "{backwards}");
    // Each row keeps a time of its own: the same times as in order.
    let mut times: Vec<i64> = order.votes.iter().map(|v| v.created_ms).collect();
    times.sort_unstable();
    assert!(times.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn few_comments_few_participants_very_sparse_and_very_dense() {
    let few = case_of(Shape::FewCommentsFewParticipants);
    let pids: BTreeSet<i32> = few.votes.iter().map(|v| v.pid).collect();
    assert!(few.comments.len() < 7);
    assert!(pids.len() < 15);

    // Density within a fifth of the asked share, counted in cells.
    for (shape, ppm) in [(Shape::VerySparse, 2_300_u64), (Shape::VeryDense, 600_000)] {
        let case = case_of(shape);
        let spec = Spec::new(shape, DEFAULT_SEED);
        let held = cells(&case).len() as u64 * u64::from(PPM) / spec.cells();
        assert!(held.abs_diff(ppm) * 5 < ppm, "{}: {held} ppm", spec.id());
    }
}
