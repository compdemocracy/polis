use super::*;
use VoteChoice::{Agree, Disagree, Pass};

fn v(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

fn pids(m: &Matrix) -> Vec<i32> {
    m.rows().iter().map(|p| p.0).collect()
}

fn tids(m: &Matrix) -> Vec<i32> {
    m.cols().iter().map(|t| t.0).collect()
}

fn none() -> BTreeSet<Tid> {
    BTreeSet::new()
}

#[test]
fn fold_rows_in_first_appearance_order() {
    // Participant 9 votes first, then 2, then 5; numeric order would differ.
    let votes = [
        v(9, 1, Agree, 10),
        v(2, 1, Pass, 11),
        v(9, 2, Disagree, 12),
        v(5, 2, Agree, 13),
        v(2, 3, Agree, 14),
    ];
    let m = fold(&Order::default(), &votes, &none());
    assert_eq!(pids(&m), vec![9, 2, 5]);
}

#[test]
fn fold_columns_in_first_vote_order() {
    // Comment 7 is voted on first, then 3, then 5.
    let votes = [
        v(1, 7, Agree, 10),
        v(1, 3, Agree, 11),
        v(2, 7, Pass, 12),
        v(2, 5, Disagree, 13),
        v(3, 3, Agree, 14),
    ];
    let m = fold(&Order::default(), &votes, &none());
    assert_eq!(tids(&m), vec![7, 3, 5]);
}

#[test]
fn fold_first_appearance_is_input_order_not_time_order() {
    // The order is the input's (Python's payload order), even where `created`
    // would order them otherwise.
    let votes = [v(4, 8, Agree, 50), v(3, 6, Agree, 10)];
    let m = fold(&Order::default(), &votes, &none());
    assert_eq!(pids(&m), vec![4, 3]);
    assert_eq!(tids(&m), vec![8, 6]);
}

#[test]
fn fold_latest_vote_per_participant_and_comment_wins() {
    let votes = [
        // A later vote by time wins even when it comes first in the input.
        v(1, 1, Agree, 30),
        v(1, 1, Disagree, 20),
        // Equal times: the later in the input wins.
        v(1, 2, Agree, 40),
        v(1, 2, Pass, 40),
        // A change of mind in time order.
        v(2, 1, Pass, 5),
        v(2, 1, Disagree, 6),
    ];
    let m = fold(&Order::default(), &votes, &none());
    assert_eq!(m.get(0, 0), Some(1.0));
    assert_eq!(m.get(0, 1).map(f64::to_bits), Some(0.0_f64.to_bits()));
    assert_eq!(m.get(1, 0), Some(-1.0));
    assert!(m.get(1, 1).is_some_and(f64::is_nan), "no vote is NaN");
}

#[test]
fn fold_zeroes_moderated_out_columns() {
    let votes = [
        v(1, 1, Agree, 1),
        v(1, 2, Disagree, 2),
        v(2, 2, Agree, 3),
        v(2, 3, Pass, 4),
    ];
    let out: BTreeSet<Tid> = [Tid(2), Tid(99)].into_iter().collect();
    let m = fold(&Order::default(), &votes, &out);
    // The column stays, in its place; every row is 0.0, voted or not.
    assert_eq!(tids(&m), vec![1, 2, 3]);
    for row in 0..m.n_rows() {
        assert_eq!(m.get(row, 1).map(f64::to_bits), Some(0.0_f64.to_bits()));
    }
    // Other columns are untouched, NaN included; 99 has no column: ignored.
    assert_eq!(m.get(0, 0), Some(1.0));
    assert!(m.get(1, 0).is_some_and(f64::is_nan));
    assert_eq!(m.n_cols(), 3);
    // Zeroing reaches a row with no vote at all on that comment.
    let m = fold(
        &Order::default(),
        &[v(1, 1, Agree, 1), v(2, 2, Agree, 2)],
        &[Tid(1)].into_iter().collect(),
    );
    assert_eq!(m.get(1, 0).map(f64::to_bits), Some(0.0_f64.to_bits()));
}

#[test]
fn fold_agree_is_plus_one_inside_the_matrix() {
    let votes = [v(1, 1, Agree, 1), v(1, 2, Disagree, 2), v(1, 3, Pass, 3)];
    let m = fold(&Order::default(), &votes, &none());
    assert_eq!(m.row(0), Some(&[1.0, -1.0, 0.0][..]));
    // The matrix's number is the contracts' one conversion, and it is not
    // the wire number the clients send.
    for (col, choice) in [Agree, Disagree, Pass].into_iter().enumerate() {
        assert_eq!(m.get(0, col), Some(choice.semantic_value()));
    }
    assert_ne!(m.get(0, 0), Some(f64::from(Agree.wire())));
}

#[test]
fn fold_keeps_the_previous_order_and_appends_new_rows() {
    let previous = Order {
        rows: vec![Pid(7), Pid(3)],
        cols: vec![Tid(1)],
    };
    // 3 votes before 7 here, and 5 and 1 are new; 7 and 3 keep their places.
    let votes = [
        v(5, 1, Agree, 1),
        v(3, 1, Agree, 2),
        v(1, 1, Pass, 3),
        v(7, 1, Disagree, 4),
    ];
    let m = fold(&previous, &votes, &none());
    assert_eq!(pids(&m), vec![7, 3, 5, 1]);
    // A previous participant with no vote in this input keeps its row.
    let m = fold(&previous, &[v(5, 1, Agree, 1)], &none());
    assert_eq!(pids(&m), vec![7, 3, 5]);
    assert!(m.get(0, 0).is_some_and(f64::is_nan));
    // The order handed on is the matrix's own.
    assert_eq!(m.order().rows, vec![Pid(7), Pid(3), Pid(5)]);
}

#[test]
fn fold_keeps_the_previous_order_and_appends_new_columns() {
    let previous = Order {
        rows: vec![Pid(1)],
        cols: vec![Tid(9), Tid(4)],
    };
    let votes = [
        v(1, 4, Agree, 1),
        v(1, 2, Agree, 2),
        v(1, 9, Pass, 3),
        v(1, 0, Disagree, 4),
    ];
    let m = fold(&previous, &votes, &none());
    assert_eq!(tids(&m), vec![9, 4, 2, 0]);
    assert_eq!(m.row(0), Some(&[0.0, 1.0, 1.0, -1.0][..]));
    // Folding again from the order it handed on changes nothing.
    let again = fold(m.order(), &votes, &none());
    assert_eq!(again.order(), m.order());
    assert_eq!(
        again
            .values()
            .iter()
            .map(|x| x.to_bits())
            .collect::<Vec<_>>(),
        m.values().iter().map(|x| x.to_bits()).collect::<Vec<_>>()
    );
}

#[test]
fn matrix_get_and_row_are_none_outside_the_matrix() {
    // Three participants carried with no comments: every row is empty, and a
    // row past the last is None, not an empty slice.
    let previous = Order {
        rows: vec![Pid(1), Pid(2), Pid(3)],
        cols: Vec::new(),
    };
    let m = fold(&previous, &[], &none());
    assert_eq!(m.row(2), Some(&[][..]));
    assert_eq!(m.row(3), None);
    assert_eq!(m.row(usize::MAX), None);
    assert_eq!(m.get(0, 0), None);

    let m = fold(
        &Order::default(),
        &[v(1, 1, Agree, 0), v(2, 1, Pass, 0)],
        &none(),
    );
    assert_eq!(m.get(1, 0), Some(0.0));
    assert_eq!(m.get(2, 0), None);
    assert_eq!(m.get(usize::MAX, 0), None);
    assert_eq!(m.get(0, 1), None);
    assert_eq!(m.row(2), None);
}
