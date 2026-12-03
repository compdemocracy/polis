//! The numbers of the topic report, worked out from counts: no database, no
//! clock, no model, and the same answer every time.
//!
//! - **Group-informed consensus** of a comment is the mean over the opinion
//!   groups of `(agree + 1) / (agree + disagree + 2)`: the number the report's
//!   topic pages use (`client-report/src/util/normalizeConsensus.js`), bit for
//!   bit. Every group counts the same, whatever its size, and a pass does not
//!   count in it. With every group agreeing it is near 1, with every group
//!   disagreeing near 0.
//! - **Enough consensus to include**: that number at [`Rule::consensus`] or
//!   more, or the same number for disagreeing, with votes (passes included)
//!   from at least [`Rule::group_share`] of every group. The report's topic
//!   pages take agreeing only, and count each agree and disagree twice in the
//!   share of a group that voted (`consensusThreshold.js` adds `A + D + S`,
//!   where `S` is everyone who voted); here a voter is counted once.
//!   With three groups or more the number can come out one bit under the
//!   threshold where by hand it is exactly on it, as it does on those pages.
//! - **Importance** is the plain share of votes that said important.
//! - **Distance** between the groups on a comment is the highest group's share
//!   of agree less the lowest's, from the same shares as consensus.
//! - **A group's side** on a comment is what its votes can say at a 90%
//!   interval ([`side`]).
use super::invalid;
use super::{
    AlsoNamed, Answer, Chosen, Comment, CommentInput, Group, Inclusion, Inputs, Invalid, Order,
    Report, Rule, Side, Topic, TopicInput, Totals, Votes,
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Group labels are one letter.
pub const MAX_GROUPS: usize = 26;

/// The mean over groups of the smoothed share that chose `side`.
fn mean_share(groups: &[Votes], side: impl Fn(&Votes) -> u32) -> Option<f64> {
    if groups.is_empty() {
        return None;
    }
    let mut sum = 0.0;
    for g in groups {
        let both = f64::from(g.agree) + f64::from(g.disagree);
        sum += (f64::from(side(g)) + 1.0) / (both + 2.0);
    }
    Some(sum / groups.len() as f64)
}

/// Group-informed consensus (module docs): 0 to 1; none with no group.
pub fn consensus(groups: &[Votes]) -> Option<f64> {
    mean_share(groups, |g| g.agree)
}

/// The larger of group-informed consensus and the same number for
/// disagreeing. Swapping agree and disagree in every group leaves it as it is.
pub fn consensus_either_way(groups: &[Votes]) -> Option<f64> {
    match (consensus(groups), mean_share(groups, |g| g.disagree)) {
        (Some(agree), Some(disagree)) => Some(agree.max(disagree)),
        _ => None,
    }
}

/// Whether a comment can be included, from each group's votes and the
/// groups' members in the same order.
pub fn inclusion(votes: &[Votes], members: &[u32], rule: &Rule) -> Inclusion {
    let (Some(agree), Some(disagree)) = (consensus(votes), mean_share(votes, |g| g.disagree))
    else {
        return Inclusion::TooFewVotes;
    };
    let enough_votes = votes.len() == members.len()
        && votes
            .iter()
            .zip(members)
            .all(|(v, n)| *n > 0 && v.voters() as f64 / f64::from(*n) >= rule.group_share);
    if !enough_votes {
        Inclusion::TooFewVotes
    } else if agree >= rule.consensus {
        Inclusion::Agree
    } else if disagree >= rule.consensus {
        Inclusion::Disagree
    } else {
        Inclusion::NotEnough
    }
}

/// Whether every group leans the same way, of two groups or more: an even one
/// leans no way.
pub fn same_side(groups: &[Votes]) -> bool {
    groups.len() > 1
        && (groups.iter().all(|g| g.agree > g.disagree)
            || groups.iter().all(|g| g.agree < g.disagree))
}

/// How far apart the groups are (module docs).
pub fn distance(groups: &[Votes]) -> Option<f64> {
    let shares = groups.iter().filter_map(|g| consensus(&[*g]));
    let (low, high) = shares.fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), s| {
        (low.min(s), high.max(s))
    });
    (!groups.is_empty()).then_some(high - low)
}

/// Whether a share with the distribution Beta(more + 1, fewer + 1) is past one
/// half but for less than `tail` of it. The part below one half is the chance
/// of `more + 1` heads or more in `more + fewer + 1` fair throws, so it needs
/// only multiplication and division, and comes out the same on every machine.
fn clear(more: u32, fewer: u32, tail: f64) -> bool {
    if more <= fewer {
        return false;
    }
    let throws = u64::from(more) + u64::from(fewer) + 1;
    // The chance of exactly more + 1 heads, halved as it grows so that it
    // neither overflows nor vanishes on the way.
    let mut halvings = throws;
    let mut exactly = 1.0;
    for i in 1..=u64::from(fewer) {
        exactly *= (u64::from(more) + 1 + i) as f64 / i as f64;
        while exactly >= 1.0 && halvings > 0 {
            exactly *= 0.5;
            halvings -= 1;
        }
    }
    while halvings > 0 && exactly > 0.0 {
        exactly *= 0.5;
        halvings -= 1;
    }
    let (mut sum, mut term) = (exactly, exactly);
    for heads in u64::from(more) + 1..throws {
        term *= (throws - heads) as f64 / (heads + 1) as f64;
        sum += term;
    }
    sum < tail
}

/// What a group did with a comment ([`Side`]).
pub fn side(votes: &Votes, rule: &Rule) -> Side {
    let (agree, disagree) = (votes.agree, votes.disagree);
    let both = agree.saturating_add(disagree);
    if clear(agree, disagree, rule.side_tail) {
        Side::Agrees
    } else if clear(disagree, agree, rule.side_tail) {
        if agree == 0 {
            Side::NobodyAgreed
        } else {
            Side::Disagrees
        }
    } else if !clear(both, 0, rule.side_tail) {
        Side::TooFewVotes
    } else if f64::from(agree.abs_diff(disagree)) / (2.0 * f64::from(both)) <= rule.split_within {
        Side::Split
    } else {
        Side::Neither
    }
}

/// The comments the groups are furthest apart on ([`Report::apart`]).
fn apart(comments: &[Comment], rule: &Rule) -> Vec<i32> {
    let together = |c: &Comment| {
        c.sides.iter().all(|s| *s == Side::Agrees)
            || c.sides.iter().all(|s| s.bears_out(Side::Disagrees))
            || (c.same_side && !c.sides.iter().any(|s| s.is_clear()))
    };
    let mut apart: Vec<&Comment> = comments
        .iter()
        .filter(|c| c.sides.len() > 1 && c.inclusion == Inclusion::NotEnough && !together(c))
        .collect();
    apart.sort_by(|a, b| {
        compare(b.distance, a.distance)
            .then(b.votes.voters().cmp(&a.votes.voters()))
            .then(a.id.cmp(&b.id))
    });
    apart.truncate(rule.apart_most as usize);
    apart.iter().map(|c| c.id).collect()
}

/// Two shares `(part, whole)` compared exactly; one with no whole is the
/// smallest.
fn compare_shares(a: (u64, u64), b: (u64, u64)) -> Ordering {
    match (a.1, b.1) {
        (0, 0) => Ordering::Equal,
        (0, _) => Ordering::Less,
        (_, 0) => Ordering::Greater,
        _ => (u128::from(a.0) * u128::from(b.1)).cmp(&(u128::from(b.0) * u128::from(a.1))),
    }
}

/// Compares two numbers of the same kind; none is the smallest.
fn compare(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (a, b) => a.is_some().cmp(&b.is_some()),
    }
}

fn mean(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let (mut sum, mut n) = (0.0, 0u32);
    for value in values {
        sum += value?;
        n += 1;
    }
    (n > 0).then(|| sum / f64::from(n))
}

pub(super) fn topic_id(level: u32, cluster: u32) -> String {
    format!("{level}_{cluster}")
}

pub(super) fn parse_topic_id(id: &str) -> Option<(u32, u32)> {
    let (level, cluster) = id.split_once('_')?;
    let (level, cluster) = (level.parse().ok()?, cluster.parse().ok()?);
    (topic_id(level, cluster) == id).then_some((level, cluster))
}

/// `important / votes`, when the report is ordered by importance.
fn share(important: u64, votes: u64, order: Order) -> Option<f64> {
    (order == Order::Importance && votes > 0).then(|| important as f64 / votes as f64)
}

/// The document of these inputs, without texts. Refused when the inputs do
/// not hold together: a group with more votes than members or than everyone,
/// more people who said important than voted, more comments than were
/// submitted, a topic with a comment that is not there, ids out of order or
/// twice, votes that say the opposite of the math's own reading of them
/// ([`check_sign`]).
pub fn work_out(inputs: &Inputs, rule: &Rule) -> Result<Report, Invalid> {
    check_rule(rule)?;
    check_inputs(inputs)?;
    let members: Vec<u32> = inputs.groups.iter().map(|g| g.members).collect();
    let important = inputs.comments.iter().map(|c| u64::from(c.important)).sum();
    let order = if important >= u64::from(rule.importance_least) {
        Order::Importance
    } else {
        Order::Consensus
    };
    let comments: Vec<Comment> = inputs
        .comments
        .iter()
        .map(|c| Comment {
            id: c.id,
            text: c.text.clone(),
            votes: c.votes,
            important: c.important,
            importance: share(u64::from(c.important), c.votes.voters(), order),
            groups: c.groups.clone(),
            consensus: consensus(&c.groups),
            consensus_either_way: consensus_either_way(&c.groups),
            inclusion: inclusion(&c.groups, &members, rule),
            same_side: same_side(&c.groups),
            distance: distance(&c.groups),
            sides: c.groups.iter().map(|g| side(g, rule)).collect(),
        })
        .collect();
    let by_id: BTreeMap<i32, &Comment> = comments.iter().map(|c| (c.id, c)).collect();

    let mut topics = merge(&inputs.topics)
        .into_iter()
        .map(|(topic, also)| {
            let own: Vec<&Comment> = topic
                .comments
                .iter()
                .filter_map(|id| by_id.get(id).copied())
                .collect();
            let votes = own.iter().map(|c| c.votes.voters()).sum();
            let important = own.iter().map(|c| u64::from(c.important)).sum();
            Topic {
                id: topic_id(topic.level, topic.cluster),
                level: topic.level,
                cluster: topic.cluster,
                name: topic.name.clone(),
                also,
                inside: None,
                comments: topic.comments.clone(),
                votes,
                important,
                importance: share(important, votes, order),
                consensus: mean(own.iter().map(|c| c.consensus)),
                consensus_either_way: mean(own.iter().map(|c| c.consensus_either_way)),
                included: included(&own, order),
                chosen: Chosen::default(),
                narrative: None,
                statement: None,
            }
        })
        .collect::<Vec<_>>();
    place(&mut topics);
    topics.sort_by(|a, b| {
        by_importance(order, (a.important, a.votes), (b.important, b.votes))
            .then(compare(b.consensus_either_way, a.consensus_either_way))
            .then(b.votes.cmp(&a.votes))
            .then((a.level, a.cluster).cmp(&(b.level, b.cluster)))
    });
    let narratives = rule.narratives(topics.len());
    for (i, topic) in topics.iter_mut().enumerate() {
        let narrative = i < narratives;
        topic.chosen = Chosen {
            narrative,
            statement: narrative && topic.included.len() >= rule.statement_least as usize,
        };
    }

    let votes = comments.iter().map(|c| c.votes.voters()).sum();
    Ok(Report {
        schema: super::SCHEMA.to_owned(),
        run: inputs.run.clone(),
        read_at_ms: inputs.read_at_ms,
        math: inputs.math.clone(),
        conversation: inputs.conversation.clone(),
        rule: *rule,
        groups: inputs
            .groups
            .iter()
            .zip('A'..='Z')
            .map(|(g, label)| Group {
                id: g.id,
                label: label.to_string(),
                members: g.members,
                representative: g.representative.clone(),
            })
            .collect(),
        apart: apart(&comments, rule),
        how_groups_differ: None,
        order,
        totals: Totals {
            votes,
            important,
            importance: share(important, votes, order),
            consensus: mean(comments.iter().map(|c| c.consensus)),
            consensus_either_way: mean(comments.iter().map(|c| c.consensus_either_way)),
        },
        topics,
        held_back: 0,
        comments,
    })
}

/// The larger share of important first, when the report is ordered by it.
fn by_importance(order: Order, a: (u64, u64), b: (u64, u64)) -> Ordering {
    match order {
        Order::Importance => compare_shares(b, a),
        Order::Consensus => Ordering::Equal,
    }
}

/// The comments with enough consensus, the one to include first first.
fn included(own: &[&Comment], order: Order) -> Vec<i32> {
    let mut included: Vec<&Comment> = own
        .iter()
        .copied()
        .filter(|c| c.inclusion.included())
        .collect();
    included.sort_by(|a, b| {
        by_importance(
            order,
            (u64::from(a.important), a.votes.voters()),
            (u64::from(b.important), b.votes.voters()),
        )
        .then(compare(b.consensus_either_way, a.consensus_either_way))
        .then(b.votes.voters().cmp(&a.votes.voters()))
        .then(a.id.cmp(&b.id))
    });
    included.iter().map(|c| c.id).collect()
}

/// The topics that hold a comment, finest first, each set of comments once:
/// a coarser topic with the same comments as a finer one is another name of
/// it.
fn merge(topics: &[TopicInput]) -> Vec<(&TopicInput, Vec<AlsoNamed>)> {
    let mut sorted: Vec<&TopicInput> = topics.iter().filter(|t| !t.comments.is_empty()).collect();
    sorted.sort_by_key(|t| (t.level, t.cluster));
    let mut at: BTreeMap<&[i32], usize> = BTreeMap::new();
    let mut out: Vec<(&TopicInput, Vec<AlsoNamed>)> = Vec::new();
    for topic in sorted {
        match at.get(topic.comments.as_slice()) {
            Some(&i) => out[i].1.push(AlsoNamed {
                id: topic_id(topic.level, topic.cluster),
                name: topic.name.clone(),
            }),
            None => {
                at.insert(&topic.comments, out.len());
                out.push((topic, Vec::new()));
            }
        }
    }
    out
}

/// Each topic's `inside`: the smallest topic that holds all its comments and
/// more; of two as small, the finer, then the lower cluster.
fn place(topics: &mut [Topic]) {
    let sets: Vec<BTreeSet<i32>> = topics
        .iter()
        .map(|t| t.comments.iter().copied().collect())
        .collect();
    let inside: Vec<Option<String>> = sets
        .iter()
        .map(|set| {
            topics
                .iter()
                .zip(&sets)
                .filter(|(_, other)| other.len() > set.len() && set.is_subset(other))
                .min_by_key(|(t, other)| (other.len(), t.level, t.cluster))
                .map(|(t, _)| t.id.clone())
        })
        .collect();
    for (topic, inside) in topics.iter_mut().zip(inside) {
        topic.inside = inside;
    }
}

fn check_rule(rule: &Rule) -> Result<(), Invalid> {
    // Above one half, so that a comment is never included both ways.
    if !(rule.consensus > 0.5 && rule.consensus <= 1.0)
        || !(0.0..=1.0).contains(&rule.group_share)
        || rule.importance_least == 0
        || rule.statement_least == 0
        || rule.statement_most < rule.statement_least
        || rule.narrative_one_in == 0
        || rule.narrative_most < rule.narrative_least
        || !(rule.side_tail > 0.0 && rule.side_tail < 0.5)
        || !(0.0..0.5).contains(&rule.split_within)
    {
        return invalid("the rule does not hold together");
    }
    Ok(())
}

fn ascending<T: PartialOrd>(mut ids: impl Iterator<Item = T>) -> bool {
    let Some(mut last) = ids.next() else {
        return true;
    };
    for id in ids {
        if id <= last {
            return false;
        }
        last = id;
    }
    true
}

fn check_inputs(inputs: &Inputs) -> Result<(), Invalid> {
    let c = &inputs.conversation;
    let times_hold = match (c.first_vote_ms, c.last_vote_ms) {
        (None, None) => inputs.comments.iter().all(|c| c.votes.voters() == 0),
        (Some(first), Some(last)) => first <= last && last <= inputs.read_at_ms,
        _ => false,
    };
    if inputs.run.job_id.trim().is_empty() || inputs.read_at_ms == 0 || !times_hold {
        return invalid("the run, the moment of the read or the times of the votes do not hold");
    }
    if inputs
        .math
        .as_ref()
        .is_some_and(|m| m.env.trim().is_empty())
    {
        return invalid("the math result has no environment");
    }
    if inputs.groups.len() > MAX_GROUPS || !ascending(inputs.groups.iter().map(|g| g.id)) {
        return invalid("the groups are too many or out of order");
    }
    let members: u64 = inputs.groups.iter().map(|g| u64::from(g.members)).sum();
    if members > u64::from(c.participants) {
        return invalid("the groups have more members than there are participants");
    }
    if !ascending(inputs.comments.iter().map(|c| c.id)) {
        return invalid("the comments are out of order");
    }
    let counted = inputs.comments.len() as u64
        + u64::from(c.comments.moderated_out)
        + u64::from(c.comments.waiting);
    if counted > u64::from(c.comments.submitted) {
        return invalid(
            "the comments, the moderated out and the waiting are more than were submitted",
        );
    }
    for comment in &inputs.comments {
        check_comment(comment, inputs)?;
    }
    let known: BTreeSet<i32> = inputs.comments.iter().map(|c| c.id).collect();
    for group in &inputs.groups {
        let mut seen = BTreeSet::new();
        for r in &group.representative {
            if !known.contains(&r.comment) || !seen.insert(r.comment) {
                return invalid(format!(
                    "group {}: comment {} is not in the inputs, or is there twice",
                    group.id, r.comment
                ));
            }
        }
    }
    check_sign(inputs)?;
    let mut seen = BTreeSet::new();
    for topic in &inputs.topics {
        let id = topic_id(topic.level, topic.cluster);
        if !seen.insert((topic.level, topic.cluster)) {
            return invalid(format!("topic {id} is there twice"));
        }
        if !ascending(topic.comments.iter()) {
            return invalid(format!("topic {id}: its comments are out of order"));
        }
        if let Some(missing) = topic.comments.iter().find(|c| !known.contains(c)) {
            return invalid(format!(
                "topic {id}: comment {missing} is not in the inputs"
            ));
        }
    }
    Ok(())
}

/// Whether the votes were read with the right sign. The math read them by
/// itself, and says of each representative comment whether its group agrees
/// or disagrees more than the other groups do. Were these counts flipped, they
/// would say the opposite of most. Most and not all, because the math may be a
/// little older than the votes. One whose votes say neither does not count. It
/// can say nothing with fewer than two groups, or with no representative
/// comment that counts.
fn check_sign(inputs: &Inputs) -> Result<(), Invalid> {
    if inputs.groups.len() < 2 {
        return Ok(());
    }
    let by_id: BTreeMap<i32, &CommentInput> = inputs.comments.iter().map(|c| (c.id, c)).collect();
    let (mut all, mut against) = (0usize, 0usize);
    for (at, group) in inputs.groups.iter().enumerate() {
        for r in &group.representative {
            let Some(comment) = by_id.get(&r.comment) else {
                continue;
            };
            let more = agrees_more(&comment.groups, at);
            all += usize::from(more != 0.0);
            against += usize::from(match r.by {
                Answer::Agree => more < 0.0,
                Answer::Disagree => more > 0.0,
            });
        }
    }
    if against * 2 > all {
        return invalid(format!(
            "{against} of {all} representative comments have votes that say the opposite of the \
             math: were they read with a flipped sign?"
        ));
    }
    Ok(())
}

/// Over zero when the group at `at` stands out from the other groups more by
/// agreeing than by disagreeing, under zero the other way, and zero when
/// neither. It is how the math chooses a representative comment's answer
/// (`delphi/polismath/pca_kmeans_rep/repness.py`: `rat` less `rdt`, each
/// `two_prop_test_vectorized`), so that the same votes give the same answer.
fn agrees_more(groups: &[Votes], at: usize) -> f64 {
    let (mut own, mut others) = ([0.0; 3], [0.0; 3]);
    for (i, g) in groups.iter().enumerate() {
        let to = if i == at { &mut own } else { &mut others };
        to[0] += f64::from(g.agree);
        to[1] += f64::from(g.disagree);
        to[2] += g.voters() as f64;
    }
    let test = |answer: usize| {
        let (x, n) = (own[answer] + 1.0, own[2] + 1.0);
        let (y, m) = (others[answer] + 1.0, others[2] + 1.0);
        let all = (x + y) / (n + m);
        let error = (all * (1.0 - all) * (1.0 / n + 1.0 / m)).sqrt();
        if error > 0.0 {
            (x / n - y / m) / error
        } else {
            0.0
        }
    };
    test(0) - test(1)
}

fn check_comment(comment: &CommentInput, inputs: &Inputs) -> Result<(), Invalid> {
    let at = format!("comment {}", comment.id);
    if comment.id < 0 || comment.text.trim().is_empty() {
        return invalid(format!("{at}: a negative id, or no text"));
    }
    if comment.votes.voters() > u64::from(inputs.conversation.participants) {
        return invalid(format!("{at}: more voters than participants"));
    }
    if u64::from(comment.important) > comment.votes.voters() {
        return invalid(format!("{at}: more said important than voted"));
    }
    if comment.groups.len() != inputs.groups.len() {
        return invalid(format!("{at}: not one count of votes for each group"));
    }
    let mut sum = [0u64; 3];
    for (votes, group) in comment.groups.iter().zip(&inputs.groups) {
        if votes.voters() > u64::from(group.members) {
            return invalid(format!(
                "{at}: more votes in group {} than members",
                group.id
            ));
        }
        for (total, n) in sum
            .iter_mut()
            .zip([votes.agree, votes.disagree, votes.pass])
        {
            *total += u64::from(n);
        }
    }
    // Shows the groups' votes read later than everyone's, or only one of the
    // two read with a flipped sign. Everyone's votes read later than the
    // groups' do not show in any count: whoever reads them must test that it
    // is one read. For both flipped, see `check_sign`.
    let all = [
        comment.votes.agree,
        comment.votes.disagree,
        comment.votes.pass,
    ];
    if sum
        .iter()
        .zip(all)
        .any(|(groups, n)| *groups > u64::from(n))
    {
        return invalid(format!("{at}: the groups' votes are more than everyone's"));
    }
    Ok(())
}
