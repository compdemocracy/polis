//! `polis-api`: one Rust process serving `GET /api/v3/math/pca2` with the
//! bytes, headers and statuses the Node server produces for it. Everything
//! else stays on Node; nginx sends this one path here only when
//! `RUST_API_ROUTES` names it (see README).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod admin_page;
mod all_conversations;
mod bid_to_pid;
mod clock;
mod collective_statement;
mod comments;
mod compress;
mod config;
mod connection;
mod contexts;
mod conversation_pages;
mod conversation_preload;
mod conversation_stats;
mod cors;
mod database;
mod db;
mod db_connect;
mod perf_stats;
mod version;
// The Delphi run-record contract (delphi-run/1) and the modules it is built
// on, compiled from the contracts crate as the route contracts are. The
// run-record route uses only part of them. rustfmt leaves them to their own
// crate's (2021) style.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/delphi_job_result.rs"]
mod delphi_job_result;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/delphi_run.rs"]
mod delphi_run;
mod delphi_blocs;
mod delphi_entitlements;
mod delphi_logs;
mod delphi_narrative_keys;
mod delphi_narratives;
mod delphi_read;
mod delphi_reports;
mod delphi_result_read;
mod delphi_run_read;
mod delphi_topic_map;
mod delphi_topic_report;
mod delphi_topics;
mod delphi_visualizations;
mod domain_whitelist;
mod einvites_read;
mod http;
mod hybrid_read;
mod identity_observability;
mod integrate_page;
mod js;
mod legacy_conversations;
mod lru;
mod metadata_answers;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/votes.rs"]
mod votes;
mod math_bundle;
mod math_membership;
mod metadata_choices;
mod metadata_query;
mod metadata_questions;
mod metadata_read;
mod moderation_comments;
mod my_invites_csv;
mod negotiate;
mod next_comment;
mod next_priorities;
mod ops_catchall;
mod ops_page;
mod ops_whoami;
mod owner;
mod params;
mod participant_comments;
mod participants_read;
mod participation_read;
mod pca;
mod post_comments;
// The comment contract, compiled into this crate by path as the vote contract
// is below. It targets edition 2021, where let chains are unavailable.
#[allow(dead_code, clippy::collapsible_if)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/post_comments.rs"]
mod post_comments_contract;
mod first_contact_claim;
mod post_comments_decision;
mod post_comments_text;
mod post_treevite_waves;
mod post_votes;
mod report_comments;
mod treevite_write;
#[path = "../../polis-contracts/src/treevite_write.rs"]
mod treevite_write_contract;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/auth_envelope.rs"]
mod auth_envelope;
#[allow(dead_code, clippy::collapsible_if)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/post_votes.rs"]
mod post_votes_contract;
mod ptptois;
mod recent_activity;
mod recent_started;
mod report_export;
mod reports_read;
mod robots;
mod route;
mod routing_weights;
mod shadow;
mod shutdown;
mod startup_routes;
mod votes_famous;
mod votes_read;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/schema.rs"]
mod schema;
mod revocation;
mod statement_importance;
mod topic_prioritize;
mod topic_selection_writes;
mod topic_selections;
mod topic_stats;
mod treevite_codes;
mod treevite_csv;
mod treevite_invites;
mod treevite_me;
mod treevite_my_invites;
mod treevite_read;
mod treevite_waves;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/wire.rs"]
mod wire;
mod xid_report;

use anyhow::{Context, Result};
use http::{Body, Outgoing, Request};
use std::sync::{Arc, atomic::Ordering};

/// Not a Node route: liveness for the container and the operator.
async fn health(app: &route::App) -> Outgoing {
    health_observed(app, &polis_auth::observability::PROCESS).await
}

async fn health_observed(
    app: &route::App,
    counters: &polis_auth::observability::Counters,
) -> Outgoing {
    let reachable = app.db.ping().await;
    health_response(
        app,
        counters,
        reachable,
        std::env::var("RUST_API_ROUTES").unwrap_or_default(),
        std::env::vars(),
    )
}

fn health_response(
    app: &route::App,
    counters: &polis_auth::observability::Counters,
    reachable: bool,
    configured_routes: String,
    environment: impl Iterator<Item = (String, String)>,
) -> Outgoing {
    let mut body = js::Obj::new();
    body.set("version", js::Js::Str(env!("POLIS_VERSION").into()));
    body.set("commit", js::Js::Str(env!("GIT_HASH").into()));
    let mut pools = js::Obj::new();
    pools.set("common", app.db.health(reachable));
    body.set("pools", js::Js::Obj(pools));
    let mut routing = js::Obj::new();
    routing.set("configuredRoutes", js::Js::Str(configured_routes));
    // These are explicit process switches, not the effective nginx map. The
    // deploy's health check compares configured routes with nginx's environment.
    let mut switches: Vec<_> = environment
        .filter_map(|(key, value)| {
            (key.starts_with("POLIS_API_")
                && value == "1"
                && (key.ends_with("_READS")
                    || key.ends_with("_WRITES")
                    || key == "POLIS_API_OWNER_LIST"
                    || key == "POLIS_API_POST_COMMENTS"
                    || key == "POLIS_API_POST_TREEVITE_WAVES"
                    || key == "POLIS_API_POST_VOTES"
                    || key == "POLIS_API_TREEVITE_WRITE"))
                .then_some(js::Js::Str(key))
        })
        .collect();
    switches.sort_by_key(js::stringify);
    routing.set("enabledSwitches", js::Js::Arr(switches));
    body.set("routing", js::Js::Obj(routing));
    body.set("pcaCache", app.pca.health());
    body.set("identity", identity_observability::snapshot(counters));
    body.set("postVotes", post_votes::health(app));
    body.set("postComments", post_comments::health(app));
    body.set("postTreeviteWaves", post_treevite_waves::health(app));
    body.set("treeviteWrite", treevite_write::health(app));
    body.set("treeviteRevocations", revocation::health(app));
    body.set(
        "treeviteCodeWrites",
        js::Js::Bool(app.treevite_codes.is_some()),
    );
    body.set(
        "participantKeysLoaded",
        js::Js::Bool(app.participant_keys.is_some()),
    );
    body.set(
        "participantPublicKeyFingerprint",
        app.participant_keys
            .as_ref()
            .map(|keys| js::Js::Str(keys.fingerprint().into()))
            .unwrap_or(js::Js::Null),
    );
    for (i, name) in ["conversationPage"].into_iter().enumerate() {
        body.set(
            &format!("{name}Served"),
            js::Js::Num(app.conversation_page_served[i].load(Ordering::Relaxed) as f64),
        );
        body.set(
            &format!("{name}Fallback"),
            js::Js::Num(app.conversation_page_fallback[i].load(Ordering::Relaxed) as f64),
        );
    }
    body.set(
        "status",
        js::Js::Str(if reachable { "ok" } else { "degraded" }.into()),
    );
    body.set(
        "participantServed",
        js::Js::Num(app.participant_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participantFallback",
        js::Js::Num(app.participant_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "connectionServed",
        js::Js::Num(app.connection_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "connectionFallback",
        js::Js::Num(app.connection_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportExportServed",
        js::Js::Num(app.report_export_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportExportFallback",
        js::Js::Num(app.report_export_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "perfStatsServed",
        js::Js::Num(app.perf_stats_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "perfStatsFallback",
        js::Js::Num(app.perf_stats_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "robotsServed",
        js::Js::Num(app.robots_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "robotsFallback",
        js::Js::Num(app.robots_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsCatchallServed",
        js::Js::Num(app.ops_catchall_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsCatchallFallback",
        js::Js::Num(app.ops_catchall_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsPageServed",
        js::Js::Num(app.ops_page_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsPageFallback",
        js::Js::Num(app.ops_page_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsWhoamiServed",
        js::Js::Num(app.ops_whoami_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "opsWhoamiFallback",
        js::Js::Num(app.ops_whoami_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiReportsServed",
        js::Js::Num(app.delphi_reports_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiReportsFallback",
        js::Js::Num(app.delphi_reports_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiVisualizationsServed",
        js::Js::Num(app.delphi_visualizations_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiVisualizationsFallback",
        js::Js::Num(app.delphi_visualizations_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicStatsServed",
        js::Js::Num(app.topic_stats_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicStatsFallback",
        js::Js::Num(app.topic_stats_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiLogsServed",
        js::Js::Num(app.delphi_logs_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiLogsFallback",
        js::Js::Num(app.delphi_logs_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiRunServed",
        js::Js::Num(app.delphi_run_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiRunFallback",
        js::Js::Num(app.delphi_run_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiResultServed",
        js::Js::Num(app.delphi_result_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiResultFallback",
        js::Js::Num(app.delphi_result_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiTopicMapServed",
        js::Js::Num(app.delphi_topic_map_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiTopicMapFallback",
        js::Js::Num(app.delphi_topic_map_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set("delphiTopicMap", app.delphi_topic_map.health());
    body.set(
        "delphiTopicReportServed",
        js::Js::Num(app.delphi_topic_report_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiTopicReportFallback",
        js::Js::Num(app.delphi_topic_report_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set("delphiTopicReport", app.delphi_topic_report.health());
    body.set("delphiBlocs", app.delphi_blocs.health());
    body.set(
        "collectiveStatementServed",
        js::Js::Num(app.collective_statement_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "collectiveStatementFallback",
        js::Js::Num(app.collective_statement_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiReadServed",
        js::Js::Num(app.delphi_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "delphiReadFallback",
        js::Js::Num(app.delphi_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "databaseServed",
        js::Js::Num(app.database_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "databaseFallback",
        js::Js::Num(app.database_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "contextsServed",
        js::Js::Num(app.contexts_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "contextsFallback",
        js::Js::Num(app.contexts_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "domainWhitelistServed",
        js::Js::Num(app.domain_whitelist_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "domainWhitelistFallback",
        js::Js::Num(app.domain_whitelist_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataQuestionsServed",
        js::Js::Num(app.metadata_questions_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataQuestionsFallback",
        js::Js::Num(app.metadata_questions_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataAnswersServed",
        js::Js::Num(app.metadata_answers_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataAnswersFallback",
        js::Js::Num(app.metadata_answers_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportCommentsServed",
        js::Js::Num(app.report_comments_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportCommentsFallback",
        js::Js::Num(app.report_comments_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "moderationCommentsServed",
        js::Js::Num(app.moderation_comments_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "moderationCommentsFallback",
        js::Js::Num(app.moderation_comments_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participantCommentsServed",
        js::Js::Num(app.participant_comments_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participantCommentsFallback",
        js::Js::Num(app.participant_comments_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participantsReadServed",
        js::Js::Num(app.participants_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participantsReadFallback",
        js::Js::Num(app.participants_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "ptptoisServed",
        js::Js::Num(app.ptptois_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "ptptoisFallback",
        js::Js::Num(app.ptptois_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "myInvitesCsvServed",
        js::Js::Num(app.my_invites_csv_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "myInvitesCsvFallback",
        js::Js::Num(app.my_invites_csv_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "bidServed",
        js::Js::Num(app.bid_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "bidFallback",
        js::Js::Num(app.bid_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "locationsServed",
        js::Js::Num(app.locations_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "locationsFallback",
        js::Js::Num(app.locations_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "votesReadServed",
        js::Js::Num(app.votes_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "votesReadFallback",
        js::Js::Num(app.votes_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "votesFamousServed",
        js::Js::Num(app.votes_famous_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "votesFamousFallback",
        js::Js::Num(app.votes_famous_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set("votesFamousHandbacks", app.votes_famous.handbacks());
    body.set(
        "metadataReadServed",
        js::Js::Num(app.metadata_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataReadFallback",
        js::Js::Num(app.metadata_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataQueryServed",
        js::Js::Num(app.metadata_query_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataQueryFallback",
        js::Js::Num(app.metadata_query_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataChoicesServed",
        js::Js::Num(app.metadata_choices_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "metadataChoicesFallback",
        js::Js::Num(app.metadata_choices_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "recentStartedServed",
        js::Js::Num(app.recent_started_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "recentStartedFallback",
        js::Js::Num(app.recent_started_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "recentActivityServed",
        js::Js::Num(app.recent_activity_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "recentActivityFallback",
        js::Js::Num(app.recent_activity_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteWavesServed",
        js::Js::Num(app.treevite_waves_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteWavesFallback",
        js::Js::Num(app.treevite_waves_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteInvitesServed",
        js::Js::Num(app.treevite_invites_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteInvitesFallback",
        js::Js::Num(app.treevite_invites_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteCsvServed",
        js::Js::Num(app.treevite_csv_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteCsvFallback",
        js::Js::Num(app.treevite_csv_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "conversationPreloadServed",
        js::Js::Num(app.conversation_preload_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "conversationPreloadFallback",
        js::Js::Num(app.conversation_preload_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participationReadServed",
        js::Js::Num(app.participation_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "participationReadFallback",
        js::Js::Num(app.participation_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "allConversationsServed",
        js::Js::Num(app.all_conversations_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "allConversationsFallback",
        js::Js::Num(app.all_conversations_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportsReadServed",
        js::Js::Num(app.reports_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "reportsReadFallback",
        js::Js::Num(app.reports_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "bidToPidServed",
        js::Js::Num(app.bid_to_pid_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "bidToPidFallback",
        js::Js::Num(app.bid_to_pid_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "conversationStatsServed",
        js::Js::Num(app.conversation_stats_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "conversationStatsFallback",
        js::Js::Num(app.conversation_stats_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "statementImportanceServed",
        js::Js::Num(app.statement_importance_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "statementImportanceFallback",
        js::Js::Num(app.statement_importance_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicSelectionsServed",
        js::Js::Num(app.topic_selections_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicSelectionsFallback",
        js::Js::Num(app.topic_selections_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteMyInvitesServed",
        js::Js::Num(app.treevite_my_invites_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteMyInvitesFallback",
        js::Js::Num(app.treevite_my_invites_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicPrioritizeServed",
        js::Js::Num(app.topic_prioritize_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "topicPrioritizeFallback",
        js::Js::Num(app.topic_prioritize_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "legacyConversationsServed",
        js::Js::Num(app.legacy_conversations_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "legacyConversationsFallback",
        js::Js::Num(app.legacy_conversations_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteMeServed",
        js::Js::Num(app.treevite_me_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "treeviteMeFallback",
        js::Js::Num(app.treevite_me_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "xidReportServed",
        js::Js::Num(app.xid_report_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "xidReportFallback",
        js::Js::Num(app.xid_report_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "einvitesReadServed",
        js::Js::Num(app.einvites_read_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "einvitesReadFallback",
        js::Js::Num(app.einvites_read_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "integratePageServed",
        js::Js::Num(app.integrate_page_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "integratePageFallback",
        js::Js::Num(app.integrate_page_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "adminPageServed",
        js::Js::Num(app.admin_page_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "adminPageFallback",
        js::Js::Num(app.admin_page_fallback.load(Ordering::Relaxed) as f64),
    );
    body.set("mathEnv", js::Js::Str(app.math_env.clone()));
    body.set(
        "served",
        js::Js::Num(app.served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "failed",
        js::Js::Num(app.failed.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "nextCommentServed",
        js::Js::Num(app.next_comment_served.load(Ordering::Relaxed) as f64),
    );
    body.set(
        "nextCommentFallback",
        js::Js::Num(app.next_comment_fallback.load(Ordering::Relaxed) as f64),
    );
    for (name, scores, counts) in [
        (
            "postVotesStoredWeights",
            &app.post_votes_stored_weights,
            &routing_weights::replies::POST,
        ),
        (
            "nextCommentStoredWeights",
            &app.next_comment_stored_weights,
            &routing_weights::replies::GET,
        ),
    ] {
        if let Some(scores) = scores
            && scores.pair_stats().is_some()
        {
            body.set(name, counts.health(scores));
        } else if let Some(section) = counts.refusal() {
            body.set(name, section);
        }
    }
    let bytes = js::stringify(&js::Js::Obj(body)).into_bytes();
    Outgoing {
        status: if reachable { 200 } else { 503 },
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Cache-Control".into(), "no-cache".into()),
            ("Content-Length".into(), bytes.len().to_string()),
        ],
        body: Body::Fixed(bytes),
        close: false,
    }
}

async fn dispatch(app: Arc<route::App>, owner: Option<Arc<owner::App>>, req: Request) -> Outgoing {
    #[cfg(feature = "fixture-clock")]
    {
        let fixture_clock = req.headers.get("x-polis-fixture-clock").map(str::to_owned);
        clock::for_request(fixture_clock.as_deref(), dispatch_at_clock(app, owner, req)).await
    }
    #[cfg(not(feature = "fixture-clock"))]
    dispatch_at_clock(app, owner, req).await
}

async fn dispatch_at_clock(
    app: Arc<route::App>,
    owner: Option<Arc<owner::App>>,
    req: Request,
) -> Outgoing {
    // Construct the shared route future once. Repeating it in each match
    // arm consumes the stack in debug builds of nested requests.
    let request = match req.path() {
        post_comments::classify::CHECK if app.post_comments.is_some() => {
            let Some(reader) = post_comments::classify::Reader::new(&app) else {
                return route::bad_gateway();
            };
            return reader.answer(req).await;
        }
        comments::PATH if req.method == "POST" && app.post_comments.is_some() => {
            // A retained proxy sending an ordinary POST cannot bypass the list.
            let Some(comment) = post_comments::classify::Reader::new(&app)
                .and_then(|reader| reader.for_write(&req))
            else {
                let mut out = route::bad_gateway();
                post_comments::mark_handback(&mut out);
                return out;
            };
            comment
        }
        post_votes::classify::CHECK if app.post_votes.is_some() => {
            let Some(reader) = post_votes::classify::Reader::new(&app) else {
                return route::bad_gateway();
            };
            return reader.answer(req).await;
        }
        votes_read::PATH if post_votes::classify::is_envelope(&req) => {
            let Some(vote) = post_votes::classify::Reader::new(&app)
                .filter(|reader| reader.matches_generation(&req))
                .and_then(|reader| reader.unpack(&req))
            else {
                // Nothing was dispatched: mark so nginx can hand the original
                // request to Node (for example, votes disabled, a different
                // build or process generation, or a list change between calls).
                let mut out = route::bad_gateway();
                post_votes::mark_handback(&mut out);
                return out;
            };
            // Re-run the ordinary route, including revocation and admission.
            vote
        }
        owner::PATH => {
            return match owner {
                Some(owner) => owner.handle(req).await,
                None => owner::error(503, "owner_list_unavailable"),
            };
        }
        route::PATH
        | comments::PATH
        | next_comment::PATH
        | version::PATH
        | connection::PATH
        | perf_stats::PATH
        | robots::PATH
        | ops_whoami::PATH
        | delphi_read::PATH
        | collective_statement::PATH
        | topic_stats::PATH
        | delphi_logs::PATH
        | delphi_run_read::PATH
        | delphi_visualizations::PATH
        | delphi_reports::PATH
        | database::PATH
        | contexts::PATH
        | conversation_preload::PATH
        | domain_whitelist::PATH
        | metadata_questions::PATH
        | treevite_codes::REVOKE_PATH
        | treevite_codes::REISSUE_PATH
        | treevite_waves::PATH
        | math_membership::BID_PATH
        | math_membership::LOCATIONS_PATH
        | report_comments::PATH
        | moderation_comments::PATH
        | participant_comments::PATH
        | participants_read::PATH
        | ptptois::PATH
        | my_invites_csv::PATH
        | participation_read::PATH
        | treevite_csv::PATH
        | treevite_invites::PATH
        | metadata_choices::PATH
        | recent_started::PATH
        | treevite_me::PATH
        | treevite_my_invites::PATH
        | legacy_conversations::PATH
        | einvites_read::PATH
        | topic_prioritize::PATH
        | statement_importance::PATH
        | topic_selections::PATH
        | conversation_stats::PATH
        | bid_to_pid::PATH
        | reports_read::PATH
        | all_conversations::PATH
        | recent_activity::PATH
        | metadata_read::PATH
        | metadata_query::PATH
        | votes_read::PATH
        | votes_read::ME_PATH
        | votes_famous::PATH
        | delphi_topic_map::PATH
        | delphi_topic_report::PATH
        | delphi_blocs::PATH
        | delphi_entitlements::PATH
        | delphi_narrative_keys::PATH
        | metadata_answers::PATH => req,
        path if treevite_write::matches(path) => req,
        path if conversation_pages::matches(path) => req,
        path if delphi_result_read::matches(path) => req,
        path if ops_page::matches(path) => req,
        path if ops_catchall::matches(path) => req,
        path if integrate_page::matches(path) => req,
        path if admin_page::matches(path) => req,
        path if report_export::matches(path) => req,
        path if xid_report::matches(path) => req,
        "/health" if req.method == "GET" => return health(&app).await,
        // Not a path this process serves: nginx gives the request to Node.
        _ => return route::bad_gateway(),
    };
    route::handle(app, request).await
}

struct Startup {
    cfg: config::Config,
    app: Arc<route::App>,
    owner: Option<Arc<owner::App>>,
    refresh_task: Option<tokio::task::JoinHandle<()>>,
}

/// The participant signing keys, as startup loads them. They are required
/// whenever a route that verifies participant tokens is selected; otherwise
/// their absence is reported on the health document rather than refusing to
/// boot (a box that routes nothing to this service must still start it).
fn participant_keys() -> Result<Option<polis_auth::keys::Keys>> {
    let participant_reads =
        std::env::var("POLIS_API_PARTICIPANT_READS").ok().as_deref() == Some("1");
    Ok(if participant_reads {
        Some(polis_auth::keys::Keys::from_env()?)
    } else {
        polis_auth::keys::Keys::from_env_optional()?
    })
}

/// The main role's live vote writer as startup builds it from the settings,
/// before any pool connects: None when it is off. The writer's participant key
/// falls back to `keys`. Startup and `--check-vote-writer` both build it here.
fn configured_vote_writer(
    keys: Option<&polis_auth::keys::Keys>,
    diagnostics: config::Diagnostics,
) -> Result<Option<post_votes::Writer>> {
    match post_votes::configure_with(shadow::Role::Main, keys, diagnostics)? {
        post_votes::Configured::Off => Ok(None),
        post_votes::Configured::Live(writer) => Ok(Some(writer)),
        post_votes::Configured::Observe(_) => {
            anyhow::bail!("observe mode is built only by the shadow role")
        }
    }
}

/// The live vote writer this process starts with, checked: it proves, before
/// anything is served, that each of its pools connects on its login, that a
/// pool that writes is on a database it can write, and that the login holds
/// what a vote needs, all within `deadline`, and refuses to start otherwise
/// (`post_votes::write_check`). It writes nothing. Off, nothing is checked and
/// nothing connects.
async fn vote_writer(
    keys: Option<&polis_auth::keys::Keys>,
    deadline: tokio::time::Instant,
    diagnostics: config::Diagnostics,
) -> Result<(Option<post_votes::Writer>, bool)> {
    let Some(writer) = configured_vote_writer(keys, diagnostics)? else {
        return Ok((None, false));
    };
    let can_read_vote_time = writer.check_can_write_until(deadline).await?;
    Ok((Some(writer), can_read_vote_time))
}

/// What `polis-api --check-vote-writer` found: its one line and exit status.
#[derive(Debug, PartialEq, Eq)]
enum VoteWriterCheck {
    /// The main role would build no live vote writer.
    Off,
    /// It would, and its startup check passed.
    Ok,
    /// It would refuse to start: a pool's name, a setting's name, a right, or
    /// `deadline`. Never a value.
    Refused(String),
}

impl VoteWriterCheck {
    fn line(&self) -> String {
        match self {
            Self::Off => "vote writer check: off".to_owned(),
            Self::Ok => "vote writer check: ok".to_owned(),
            Self::Refused(name) => format!("vote writer check: refused: {name}"),
        }
    }

    fn exit_code(&self) -> i32 {
        match self {
            Self::Off | Self::Ok => 0,
            Self::Refused(_) => 3,
        }
    }
}

struct CheckedWriter {
    keys: Option<polis_auth::keys::Keys>,
    writer: Option<post_votes::Writer>,
    can_read_vote_time: bool,
}

fn live_writer_selected() -> bool {
    std::env::var("POLIS_API_POST_VOTES").as_deref() == Ok("1")
}

// Load exactly the keys the service needs for a live writer. An off writer
// still validates its switches, but needs no key mount or database.
async fn check_writer(deadline: std::time::Instant) -> Result<CheckedWriter> {
    let keys = if live_writer_selected() {
        participant_keys()?
    } else {
        None
    };
    let (writer, can_read_vote_time) =
        vote_writer(keys.as_ref(), deadline.into(), config::Diagnostics::Writer).await?;
    Ok(CheckedWriter {
        keys,
        writer,
        can_read_vote_time,
    })
}

fn writer_config_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<post_votes::write_check::Refused>() {
        return error;
    }
    anyhow::anyhow!(
        "{}: {}",
        post_votes::write_check::REFUSED_PREFIX,
        post_votes::write_check::refusal_name(&error)
    )
}

fn deadline_error() -> anyhow::Error {
    post_votes::write_check::Refused(vec![post_votes::write_check::Refusal::Deadline]).into()
}

// The waiting thread owns neither a Tokio runtime nor a database client.
// It can return even if opening a file or closing a client never completes.
fn within_writer_deadline<T: Send + 'static>(
    until: std::time::Instant,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let result = work();
        if std::time::Instant::now() < until {
            let _ = send.send(result);
        }
    })?;
    recv.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
        .map_err(|_| deadline_error())?
}

fn writer_runtime(mut builder: tokio::runtime::Builder) -> Result<tokio::runtime::Runtime> {
    if let Some(value) = std::env::var_os("TOKIO_WORKER_THREADS") {
        let count = value
            .to_str()
            .and_then(|s| s.parse::<std::num::NonZeroUsize>().ok())
            .context(config::Setting("TOKIO_WORKER_THREADS"))?;
        builder.worker_threads(count.get());
    }
    Ok(builder.enable_all().build()?)
}

fn check_vote_writer_main(deadline: std::time::Instant) -> i32 {
    // The process only reports the public verdict, including when a
    // dependency panics in a worker before returning its error.
    std::panic::set_hook(Box::new(|_| {}));
    let result = within_writer_deadline(deadline, move || {
        // The check visits one pool at a time. A valid service worker count
        // needs no corresponding allocation in this short-lived process.
        let runtime = writer_runtime(tokio::runtime::Builder::new_current_thread())?;
        let verdict = match shadow::role().context(config::Setting("POLIS_API_ROLE"))? {
            shadow::Role::Shadow => Ok(VoteWriterCheck::Off),
            shadow::Role::Main => runtime.block_on(check_writer(deadline)).map(|checked| {
                if checked.writer.is_some() {
                    VoteWriterCheck::Ok
                } else {
                    VoteWriterCheck::Off
                }
            }),
        };
        runtime.shutdown_background();
        verdict
    });
    let verdict = result.unwrap_or_else(|error| {
        VoteWriterCheck::Refused(post_votes::write_check::refusal_name(&error))
    });
    println!("{}", verdict.line());
    verdict.exit_code()
}

// Dedicated 1-connection pool used strictly for routing code -> zid lookup at
// startup so stored-weights loaders never borrow `state.db` or request slots.
fn isolated_routing_lookup_pool() -> Result<Arc<db::Pool>> {
    let connector = match std::env::var("READ_ONLY_DATABASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        Some(dsn) => config::connector_for_dsn(&dsn, "polis-api-routing-lookup/1")?,
        None => config::db_connector()?,
    };
    Ok(db::Pool::new(
        connector,
        db::Limits {
            size: 1,
            acquire_timeout: std::time::Duration::from_secs(1),
            statement_timeout: std::time::Duration::from_secs(5),
            max_lifetime: std::time::Duration::from_secs(300),
        },
    ))
}

// Keep startup construction in one place so tests observe the same pools as main.
async fn startup(checked: Option<CheckedWriter>) -> Result<Startup> {
    let (participant_keys, checked_writer) = match checked {
        Some(checked) => (
            checked.keys,
            Some((checked.writer, checked.can_read_vote_time)),
        ),
        None => (participant_keys()?, None),
    };
    if participant_keys.is_none() {
        eprintln!(
            "participant signing keys not configured (JWT_PRIVATE_KEY or JWT_PRIVATE_KEY_PATH, JWT_PUBLIC_KEY or JWT_PUBLIC_KEY_PATH); participant token routes cannot be selected"
        );
    }
    let cfg = config::Config::from_env()?;
    let connector = config::db_connector()?;
    let pool = db::Pool::new(connector, cfg.pool.clone());
    let mut state = route::App::new(&cfg, pool);
    let mut routing_lookup_pool: Option<Arc<db::Pool>> = None;
    let mut shared_routing_loader: Option<(
        routing_weights::start::LoaderScopeKey,
        Arc<routing_weights::start::StoredScores>,
    )> = None;
    state.participant_keys = participant_keys;
    for (i, switch) in ["POLIS_API_CONVERSATION_PAGE_READS"]
        .into_iter()
        .enumerate()
    {
        if std::env::var(switch).ok().as_deref() == Some("1") {
            let dsn = std::env::var("POLIS_API_CONVERSATION_PAGES_DATABASE_URL")
                .context("POLIS_API_CONVERSATION_PAGES_DATABASE_URL required")?;
            let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or(dsn);
            state.conversation_page_dbs[i] = Some(db::Pool::new(
                config::connector_for_dsn(&read_dsn, "polis-api-conversation-page/1")?,
                conversation_pages::pool_limits(),
            ));
            state.conversation_pages[i] = conversation_pages::Client::from_env_for(switch).await?;
        }
    }
    // The live vote writer, checked before anything is served (`vote_writer`);
    // its participant key falls back to the keys loaded above.
    let (writer, can_read_vote_time) = if let Some(writer) = checked_writer {
        writer
    } else {
        vote_writer(
            state.participant_keys.as_ref(),
            tokio::time::Instant::now() + post_votes::write_check::DEADLINE,
            config::Diagnostics::Service,
        )
        .await?
    };
    state.post_votes = writer;
    // Health keeps the first refusal. Check GET before the shared settings,
    // which may include a different rule inherited from the writer.
    let next_comment_scores = routing_weights::deploy::allow_next_comment_reply(
        |key| std::env::var(key).ok(),
        &routing_weights::replies::GET,
        routing_weights::start::log(),
    );
    let live_scores = routing_weights::deploy::allow_live(
        |key| std::env::var(key).ok(),
        routing_weights::start::log(),
    );
    if live_scores
        && state.post_votes.is_some()
        && std::env::var("POLIS_API_POST_VOTES_STORED_WEIGHTS")
            .ok()
            .as_deref()
            == Some("1")
    {
        let codes = std::env::var("POLIS_API_POST_VOTES_STORED_WEIGHTS_CONVERSATIONS")
            .ok()
            .map(|raw| routing_weights::start::parse_conversation_codes(&raw))
            .unwrap_or_default();
        if !codes.is_empty()
            && let Some(start) = routing_weights::start::Start::from_settings_for_rule(
                |key| std::env::var(key).ok(),
                "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE",
                &state.math_env,
                routing_weights::start::log(),
            )
            && routing_weights::deploy::allow_vote_reply(
                &start.scores(),
                can_read_vote_time,
                &routing_weights::replies::POST,
                routing_weights::start::log(),
            )
        {
            let scope = start.scope_key(&codes);
            let scores = start.scores();
            let lookup_pool = match routing_lookup_pool.as_ref() {
                Some(p) => Arc::clone(p),
                None => {
                    let p = isolated_routing_lookup_pool()?;
                    routing_lookup_pool = Some(Arc::clone(&p));
                    p
                }
            };
            tokio::spawn(start.run(lookup_pool, codes));
            shared_routing_loader = Some((scope, Arc::clone(&scores)));
            state.post_votes_stored_weights = Some(scores);
        }
    }
    // The comment handler: off unless its own switch is set. Observe is the
    // shadow role's, and is refused here.
    state.post_comments =
        match post_comments::configure(shadow::Role::Main, state.participant_keys.as_ref())? {
            post_comments::Configured::Off => None,
            post_comments::Configured::Live(writer) => Some(*writer),
            post_comments::Configured::Observe(_) => {
                anyhow::bail!("observe mode is accepted only by the shadow role")
            }
        };
    state.post_treevite_waves = post_treevite_waves::Writer::from_env()?;
    if state.post_treevite_waves.is_some() {
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    state.treevite_write = treevite_write::Writer::from_env()?;
    if state.treevite_write.is_some() {
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_COMMENT_READS").ok().as_deref() == Some("1") {
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
        let dsn = std::env::var("POLIS_API_COMMENTS_DATABASE_URL")
            .context("POLIS_API_COMMENTS_DATABASE_URL is required for comment reads")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.comments_count_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-comment-count/1")?,
            comments::count_pool_limits(),
        ));
        state.comments_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-comments/1")?,
            comments::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_NEXT_COMMENT_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_NEXT_COMMENT_DATABASE_URL")
            .context("POLIS_API_NEXT_COMMENT_DATABASE_URL is required for next comment reads")?;
        state.next_comment_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-next-comment/1")?,
            next_comment::pool_limits(),
        ));
        // Must match Node. Fail closed unless the shared setting explicitly
        // disables topical routing; the initial-statement branch bypasses it.
        state.next_comment_plain =
            std::env::var("TOPICAL_COMMENT_RATIO").ok().as_deref() == Some("0");
        if live_scores && next_comment_scores {
            let codes = std::env::var("POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_CONVERSATIONS")
                .ok()
                .map(|raw| routing_weights::start::parse_conversation_codes(&raw))
                .unwrap_or_default();
            if !codes.is_empty()
                && let Some(start) = routing_weights::start::Start::from_settings_for_rule(
                    |key| std::env::var(key).ok(),
                    "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE",
                    &state.math_env,
                    routing_weights::start::log(),
                )
            {
                let scope = start.scope_key(&codes);
                let scores = match shared_routing_loader.as_ref() {
                    Some((existing_scope, existing_scores)) if existing_scope == &scope => {
                        Arc::clone(existing_scores)
                    }
                    _ => {
                        let scores = start.scores();
                        let lookup_pool = match routing_lookup_pool.take() {
                            Some(p) => p,
                            None => isolated_routing_lookup_pool()?,
                        };
                        tokio::spawn(start.run(lookup_pool, codes));
                        scores
                    }
                };
                state.next_comment_stored_weights = Some(scores);
            }
        }
    }
    state.topic_selection_writer = topic_selection_writes::Writer::from_env()?;
    if std::env::var("POLIS_API_PARTICIPANT_READS").ok().as_deref() == Some("1") {
        // Scope the participant verifier enabled by POLIS_API_PARTICIPANT_READS=1
        // exclusively to GET/HEAD /api/v3/comments (and its Treevite revocation
        // checks) so every other route stays byte-for-byte identical to off.
        state.comment_participant_verifier = Some(Arc::new(
            state
                .participant_keys
                .as_ref()
                .context("participant keys required")?
                .verifier(
                    &std::env::var("POLIS_JWT_ISSUER")?,
                    &std::env::var("POLIS_JWT_AUDIENCE")?,
                )
                .context("POLIS_JWT_ISSUER and POLIS_JWT_AUDIENCE must not be empty")?,
        ));
    }

    state.perf_stats_reads =
        std::env::var("POLIS_API_PERF_STATS_READS").ok().as_deref() == Some("1");
    if std::env::var("POLIS_API_REPORT_EXPORT_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_REPORT_EXPORT_DATABASE_URL")
            .context("POLIS_API_REPORT_EXPORT_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.report_export_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-report-export/1")?,
            report_export::pool_limits(),
        ));
        state.report_export_lookup_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-report-export-lookup/1")?,
            report_export::pool_limits(),
        ));
        state.report_export_utc = std::env::var("TZ").ok().as_deref() == Some("UTC");
    }
    version::initialize();
    state.version_reads = std::env::var("POLIS_API_VERSION_READS").ok().as_deref() == Some("1");
    state.connection_reads =
        std::env::var("POLIS_API_CONNECTION_READS").ok().as_deref() == Some("1");
    state.robots_reads = std::env::var("POLIS_API_ROBOTS_READS").ok().as_deref() == Some("1");
    state.ops_whoami_reads = ops_whoami::configured(
        std::env::var("POLIS_API_OPS_WHOAMI_READS").ok().as_deref(),
        std::env::var("OPS_ENABLED").ok().as_deref(),
    );

    state.ops_page_reads = ops_page::configured(
        std::env::var("POLIS_API_OPS_PAGE_READS").ok().as_deref(),
        std::env::var("OPS_ENABLED").ok().as_deref(),
    );

    state.ops_catchall_reads = ops_catchall::configured(
        std::env::var("POLIS_API_OPS_CATCHALL_READS")
            .ok()
            .as_deref(),
        std::env::var("OPS_ENABLED").ok().as_deref(),
    );
    if std::env::var("POLIS_API_DELPHI_REPORTS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_DELPHI_REPORTS_DATABASE_URL").context(
            "POLIS_API_DELPHI_REPORTS_DATABASE_URL is required for Delphi narrative report validation reads",
        )?;
        state.delphi_reports_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-reports/1")?,
            delphi_reports::pool_limits(),
        ));
        if std::env::var("DELPHI_RESULT_BACKEND").ok().as_deref() == Some("postgres") {
            let dsn = std::env::var("POLIS_API_DELPHI_NARRATIVES_DATABASE_URL").context(
                "POLIS_API_DELPHI_NARRATIVES_DATABASE_URL required for PostgreSQL narrative reads",
            )?;
            state.delphi_narratives_env =
                std::env::var("DELPHI_RESULT_ENV").context("DELPHI_RESULT_ENV required")?;
            anyhow::ensure!(
                !state.delphi_narratives_env.is_empty(),
                "DELPHI_RESULT_ENV cannot be empty"
            );
            state.delphi_narratives_scope = std::env::var("DELPHI_RESULT_SCOPE")
                .ok()
                .filter(|s| !s.is_empty());
            state.delphi_narratives_db = Some(db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-delphi-narratives/1")?,
                delphi_narratives::pool_limits(),
            ));
        }
    }
    if std::env::var("POLIS_API_DELPHI_VISUALIZATIONS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_DELPHI_VISUALIZATIONS_DATABASE_URL").context(
            "POLIS_API_DELPHI_VISUALIZATIONS_DATABASE_URL is required for Delphi visualization validation reads",
        )?;
        state.delphi_visualizations_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-visualizations/1")?,
            delphi_visualizations::pool_limits(),
        ));
        if std::env::var("DELPHI_RESULT_BACKEND").ok().as_deref() == Some("postgres") {
            state.delphi_visualizations_env = std::env::var("DELPHI_RESULT_ENV")
                .ok()
                .filter(|s| !s.is_empty())
                .context("DELPHI_RESULT_ENV is required for visualization jobs")?;
            state.delphi_visualizations_scope = std::env::var("DELPHI_RESULT_SCOPE")
                .ok()
                .filter(|s| !s.is_empty());
            let results = std::env::var("POLIS_API_DELPHI_VISUALIZATIONS_RESULTS_DATABASE_URL")
                .context("a primary result database is required for visualization jobs")?;
            state.delphi_visualizations_result_db = Some(db::Pool::new(
                config::connector_for_dsn(&results, "polis-api-delphi-visualizations-results/1")?,
                delphi_visualizations::result_pool_limits(),
            ));
        }
    }
    if std::env::var("POLIS_API_TOPIC_STATS_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_TOPIC_STATS_DATABASE_URL").context(
            "POLIS_API_TOPIC_STATS_DATABASE_URL is required for Topic statistics validation reads",
        )?;
        state.topic_stats_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-topic-stats/1")?,
            topic_stats::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_DELPHI_LOGS_READS").ok().as_deref() == Some("1") {
        anyhow::ensure!(
            std::env::var("DELPHI_RESULT_BACKEND").ok().as_deref() == Some("postgres"),
            "Delphi logs require the Postgres result backend"
        );
        state.delphi_logs_scope = std::env::var("DELPHI_RESULT_SCOPE")
            .ok()
            .filter(|s| !s.is_empty());
        // The record function's login: a member of polis_queue_executor.
        let dsn = std::env::var("POLIS_API_DELPHI_LOGS_DATABASE_URL")
            .context("POLIS_API_DELPHI_LOGS_DATABASE_URL is required for Delphi log reads")?;
        // Identity and the moderator rule read Node's tables with Node's read
        // login unless a dedicated one is given.
        let auth_dsn = [
            "POLIS_API_DELPHI_LOGS_AUTH_DATABASE_URL",
            "READ_ONLY_DATABASE_URL",
        ]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .context("a database for Delphi log identity reads is required")?;
        state.delphi_logs_env = std::env::var("DELPHI_RESULT_ENV")
            .ok()
            .filter(|s| !s.is_empty())
            .context("DELPHI_RESULT_ENV is required for Delphi log reads")?;
        state.delphi_logs_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-logs/1")?,
            delphi_logs::pool_limits(),
        ));
        state.delphi_logs_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&auth_dsn, "polis-api-delphi-logs-auth/1")?,
            delphi_logs::auth_pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_DELPHI_RUN_READS").ok().as_deref() == Some("1") {
        // The record function's login: a member of polis_queue_executor.
        let dsn = std::env::var("POLIS_API_DELPHI_RUN_DATABASE_URL")
            .context("POLIS_API_DELPHI_RUN_DATABASE_URL is required for Delphi run-record reads")?;
        // Identity and the moderator rule read Node's tables with Node's read
        // login unless a dedicated one is given.
        let auth_dsn = [
            "POLIS_API_DELPHI_RUN_AUTH_DATABASE_URL",
            "READ_ONLY_DATABASE_URL",
        ]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .context("a database for Delphi run-record identity reads is required")?;
        state.delphi_run_env = std::env::var("DELPHI_RESULT_ENV")
            .ok()
            .filter(|s| !s.is_empty())
            .context("DELPHI_RESULT_ENV is required for Delphi run-record reads")?;
        state.delphi_run_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-run/1")?,
            delphi_run_read::pool_limits(),
        ));
        state.delphi_run_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&auth_dsn, "polis-api-delphi-run-auth/1")?,
            delphi_run_read::auth_pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_DELPHI_RESULT_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        // The record function's login: a member of polis_queue_executor.
        let dsn = std::env::var("POLIS_API_DELPHI_RESULT_DATABASE_URL")
            .context("POLIS_API_DELPHI_RESULT_DATABASE_URL is required for Delphi result reads")?;
        // Identity and the moderator rule read Node's tables with Node's read
        // login unless a dedicated one is given.
        let auth_dsn = [
            "POLIS_API_DELPHI_RESULT_AUTH_DATABASE_URL",
            "READ_ONLY_DATABASE_URL",
        ]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .context("a database for Delphi result identity reads is required")?;
        state.delphi_result_env = std::env::var("DELPHI_RESULT_ENV")
            .ok()
            .filter(|s| !s.is_empty())
            .context("DELPHI_RESULT_ENV is required for Delphi result reads")?;
        state.delphi_result_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-result/1")?,
            delphi_result_read::pool_limits(),
        ));
        state.delphi_result_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&auth_dsn, "polis-api-delphi-result-auth/1")?,
            delphi_result_read::auth_pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_DELPHI_TOPIC_MAP_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        // The report topic map reads the PostgreSQL result store and nothing
        // else: the served Delphi's env when its results are there, and the
        // shadow's when one is named; at least one of the two.
        let var = |k: &str| std::env::var(k).ok();
        let envs = delphi_topic_map::Envs::from_settings(
            var("DELPHI_RESULT_BACKEND").as_deref(),
            var("DELPHI_RESULT_ENV").as_deref(),
            var("POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV").as_deref(),
        )?;
        // A login that reads `reports` and is a member of polis_queue_executor
        // (the result functions, `delphi_result_publications` and
        // `delphi_result_jobs`), as the narrative reads' login is.
        let dsn = std::env::var("POLIS_API_DELPHI_TOPIC_MAP_DATABASE_URL").context(
            "POLIS_API_DELPHI_TOPIC_MAP_DATABASE_URL is required for report topic map reads",
        )?;
        // Empty when the served Delphi's results are not in Postgres: its
        // side then has nothing stored and is never read.
        state.delphi_topic_map_env = envs.served.unwrap_or_default();
        state.delphi_topic_map_scope = std::env::var("DELPHI_RESULT_SCOPE")
            .ok()
            .filter(|s| !s.is_empty());
        // Off unless named: the shadow's runs (`source=shadow`, and a query
        // naming no source when the served env has nothing stored). Never a
        // served env.
        state.delphi_topic_map_shadow_env = envs.shadow;
        // Off unless named: a run without its own map is served the map a
        // derived job made from its stored results, found by the run's key
        // in the job address table (which this login must read; without the
        // read, a derived map is simply not found). Off, no derived lookup.
        state.delphi_topic_map_derived = delphi_topic_map::derived_reads_from_env();
        // Who is a moderator (sent the full map; everyone else is sent
        // moderated-out comments as bare points) reads Node's tables with
        // Node's read login unless a dedicated one is given.
        let auth_dsn = [
            "POLIS_API_DELPHI_TOPIC_MAP_AUTH_DATABASE_URL",
            "READ_ONLY_DATABASE_URL",
        ]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .context("a database for report topic map identity reads is required")?;
        state.delphi_topic_map_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-topic-map/1")?,
            delphi_topic_map::pool_limits(),
        ));
        state.delphi_topic_map_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&auth_dsn, "polis-api-delphi-topic-map-auth/1")?,
            delphi_topic_map::auth_pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_DELPHI_TOPIC_REPORT_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        // The topic report reads the same env's results as the topic map's
        // shadow side, on its own pool, and no identity.
        let (env, connector) = topic_report_reader()?;
        state.delphi_topic_report_env = env;
        state.delphi_topic_report_db =
            Some(db::Pool::new(connector, delphi_topic_report::pool_limits()));
    }
    if std::env::var("POLIS_API_DELPHI_BLOCS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let (env, connector) = blocs_reader()?;
        state.delphi_blocs_env = env;
        state.delphi_blocs_db = Some(db::Pool::new(connector, delphi_blocs::pool_limits()));
    }
    if std::env::var("POLIS_API_COLLECTIVE_STATEMENT_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_COLLECTIVE_STATEMENT_DATABASE_URL").context(
            "POLIS_API_COLLECTIVE_STATEMENT_DATABASE_URL is required for Collective statement validation reads",
        )?;
        state.collective_statement_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-collective-statement/1")?,
            collective_statement::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_DELPHI_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_DELPHI_DATABASE_URL").context(
            "POLIS_API_DELPHI_DATABASE_URL is required for Delphi report validation reads",
        )?;
        state.delphi_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-delphi-read/1")?,
            delphi_read::pool_limits(),
        ));
        if std::env::var("DELPHI_RESULT_BACKEND").ok().as_deref() == Some("postgres") {
            let dsn = std::env::var("POLIS_API_DELPHI_TOPICS_DATABASE_URL")
                .context("POLIS_API_DELPHI_TOPICS_DATABASE_URL required for PostgreSQL topics")?;
            state.delphi_topics_env = std::env::var("DELPHI_RESULT_ENV")
                .context("DELPHI_RESULT_ENV required for PostgreSQL topics")?;
            anyhow::ensure!(
                !state.delphi_topics_env.is_empty(),
                "DELPHI_RESULT_ENV cannot be empty"
            );
            state.delphi_topics_scope = std::env::var("DELPHI_RESULT_SCOPE")
                .ok()
                .filter(|s| !s.is_empty());
            state.delphi_topics_db = Some(db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-delphi-topics/1")?,
                delphi_topics::pool_limits(),
            ));
        }
    }
    if std::env::var("POLIS_API_DATABASE_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_DATABASE_PROBE_URL")
            .context("POLIS_API_DATABASE_PROBE_URL is required for database probe reads")?;
        state.database_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-database-probe/1")?,
            database::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_CONTEXTS_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_CONTEXTS_DATABASE_URL")
            .context("POLIS_API_CONTEXTS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.contexts_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-contexts/1")?,
            contexts::pool_limits(),
        ));
        state.contexts_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-contexts-auth/1")?,
            contexts::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_DOMAIN_WHITELIST_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_DOMAIN_WHITELIST_DATABASE_URL")
            .context("POLIS_API_DOMAIN_WHITELIST_DATABASE_URL required")?;
        state.domain_whitelist_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-domain-whitelist/1")?,
            domain_whitelist::pool_limits(),
        ));
        state.domain_whitelist_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-domain-whitelist-auth/1")?,
            domain_whitelist::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_METADATA_QUESTIONS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_METADATA_QUESTIONS_DATABASE_URL")
            .context("POLIS_API_METADATA_QUESTIONS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.metadata_questions_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-metadata-questions/1")?,
            metadata_questions::pool_limits(),
        ));
        state.metadata_questions_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-metadata-questions-auth/1")?,
            metadata_questions::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_METADATA_ANSWERS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_METADATA_ANSWERS_DATABASE_URL")
            .context("POLIS_API_METADATA_ANSWERS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.metadata_answers_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-metadata-answers/1")?,
            metadata_answers::pool_limits(),
        ));
        state.metadata_answers_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-metadata-answers-auth/1")?,
            metadata_answers::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_REPORT_COMMENTS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_REPORT_COMMENTS_DATABASE_URL")
            .context("POLIS_API_REPORT_COMMENTS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.report_comments_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-report-comments/1")?,
            report_comments::pool_limits(),
        ));
        state.report_comments_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-report-comments-auth/1")?,
            report_comments::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_MODERATION_COMMENTS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_MODERATION_COMMENTS_DATABASE_URL")
            .context("POLIS_API_MODERATION_COMMENTS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.moderation_comments_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-moderation-comments/1")?,
            moderation_comments::pool_limits(),
        ));
        state.moderation_comments_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-moderation-comments-auth/1")?,
            moderation_comments::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_PARTICIPANT_COMMENTS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_PARTICIPANT_COMMENTS_DATABASE_URL")
            .context("POLIS_API_PARTICIPANT_COMMENTS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.participant_comments_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-participant-comments/1")?,
            participant_comments::pool_limits(),
        ));
        state.participant_comments_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-participant-comments-auth/1")?,
            participant_comments::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_PARTICIPANTS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_PARTICIPANTS_DATABASE_URL")
            .context("POLIS_API_PARTICIPANTS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.participants_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-participants/1")?,
            participants_read::pool_limits(),
        ));
        state.participants_read_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-participants-auth/1")?,
            participants_read::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_PTPTOIS_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_PTPTOIS_DATABASE_URL")
            .context("POLIS_API_PTPTOIS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.ptptois_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-ptptois/1")?,
            ptptois::pool_limits(),
        ));
        state.ptptois_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-ptptois-auth/1")?,
            ptptois::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        state.legacy_admin_uids = recent_started::admin_uids(
            &std::env::var("ADMIN_UIDS").unwrap_or_else(|_| "[]".into()),
        )?;
    }
    if std::env::var("POLIS_API_MY_INVITES_CSV_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_MY_INVITES_CSV_DATABASE_URL")
            .context("POLIS_API_MY_INVITES_CSV_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.my_invites_csv_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-my-invites-csv/1")?,
            my_invites_csv::pool_limits(),
        ));
        state.my_invites_csv_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-my-invites-csv-auth/1")?,
            my_invites_csv::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_BID_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_BID_DATABASE_URL")
            .context("POLIS_API_BID_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.bid_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-bid/1")?,
            math_membership::pool_limits(),
        ));
        state.bid_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-bid-auth/1")?,
            math_membership::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_LOCATIONS_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_LOCATIONS_DATABASE_URL")
            .context("POLIS_API_LOCATIONS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.locations_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-locations/1")?,
            math_membership::pool_limits(),
        ));
        state.locations_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-locations-auth/1")?,
            math_membership::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_VOTES_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_VOTES_READ_DATABASE_URL")
            .context("POLIS_API_VOTES_READ_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.votes_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-votes-read/1")?,
            votes_read::pool_limits(),
        ));
        state.votes_read_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-votes-read-auth/1")?,
            votes_read::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_VOTES_FAMOUS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_VOTES_FAMOUS_DATABASE_URL")
            .context("POLIS_API_VOTES_FAMOUS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.votes_famous_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-votes-famous/1")?,
            votes_famous::pool_limits(),
        ));
        state.votes_famous_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-votes-famous-auth/1")?,
            votes_famous::auth_pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_METADATA_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_METADATA_DATABASE_URL")
            .context("POLIS_API_METADATA_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.metadata_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-metadata-read/1")?,
            metadata_read::pool_limits(),
        ));
        state.metadata_read_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-metadata-read-auth/1")?,
            metadata_read::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_METADATA_QUERY_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_METADATA_QUERY_DATABASE_URL")
            .context("POLIS_API_METADATA_QUERY_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.metadata_query_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-metadata-query/1")?,
            metadata_query::pool_limits(),
        ));
        state.metadata_query_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-metadata-query-auth/1")?,
            metadata_query::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_METADATA_CHOICES_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_METADATA_CHOICES_DATABASE_URL")
            .context("POLIS_API_METADATA_CHOICES_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.metadata_choices_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-metadata-choices/1")?,
            metadata_choices::pool_limits(),
        ));
        state.metadata_choices_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-metadata-choices-auth/1")?,
            metadata_choices::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_RECENT_STARTED_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_RECENT_STARTED_DATABASE_URL")
            .context("POLIS_API_RECENT_STARTED_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.recent_started_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-recent-started/1")?,
            recent_started::pool_limits(),
        ));
        state.recent_started_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-recent-started-auth/1")?,
            recent_started::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_RECENT_ACTIVITY_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_RECENT_ACTIVITY_DATABASE_URL")
            .context("POLIS_API_RECENT_ACTIVITY_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.recent_activity_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-recent-activity/1")?,
            recent_activity::pool_limits(),
        ));
        state.recent_activity_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-recent-activity-auth/1")?,
            recent_activity::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_TREEVITE_WAVES_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TREEVITE_WAVES_DATABASE_URL")
            .context("POLIS_API_TREEVITE_WAVES_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.treevite_waves_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-treevite-waves/1")?,
            treevite_waves::pool_limits(),
        ));
        state.treevite_waves_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-treevite-waves-auth/1")?,
            treevite_waves::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_TREEVITE_INVITES_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TREEVITE_INVITES_DATABASE_URL")
            .context("POLIS_API_TREEVITE_INVITES_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.treevite_invites_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-treevite-invites/1")?,
            treevite_invites::pool_limits(),
        ));
        state.treevite_invites_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-treevite-invites-auth/1")?,
            treevite_invites::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_TREEVITE_CSV_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TREEVITE_CSV_DATABASE_URL")
            .context("POLIS_API_TREEVITE_CSV_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.treevite_csv_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-treevite-csv/1")?,
            treevite_csv::pool_limits(),
        ));
        state.treevite_csv_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-treevite-csv-auth/1")?,
            treevite_csv::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_CONVERSATION_PRELOAD_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_CONVERSATION_PRELOAD_DATABASE_URL")
            .context("POLIS_API_CONVERSATION_PRELOAD_DATABASE_URL required")?;
        state.conversation_preload_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-conversation-preload/1")?,
            conversation_preload::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_PARTICIPATION_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_PARTICIPATION_DATABASE_URL")
            .context("POLIS_API_PARTICIPATION_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.participation_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-participation-read/1")?,
            participation_read::pool_limits(),
        ));
        state.participation_read_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-participation-read-auth/1")?,
            participation_read::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_ALL_CONVERSATIONS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_ALL_CONVERSATIONS_DATABASE_URL")
            .context("POLIS_API_ALL_CONVERSATIONS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.all_conversations_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-all-conversations/1")?,
            all_conversations::pool_limits(),
        ));
        state.all_conversations_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-all-conversations-auth/1")?,
            all_conversations::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_REPORTS_READ_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_REPORTS_READ_DATABASE_URL")
            .context("POLIS_API_REPORTS_READ_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.reports_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-reports-read/1")?,
            reports_read::pool_limits(),
        ));
        state.reports_read_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-reports-read-auth/1")?,
            reports_read::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_BID_TO_PID_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_BID_TO_PID_DATABASE_URL")
            .context("POLIS_API_BID_TO_PID_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.bid_to_pid_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-bid-to-pid/1")?,
            bid_to_pid::pool_limits(),
        ));
        state.bid_to_pid_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-bid-to-pid-auth/1")?,
            bid_to_pid::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
    }
    if std::env::var("POLIS_API_CONVERSATION_STATS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_CONVERSATION_STATS_DATABASE_URL")
            .context("POLIS_API_CONVERSATION_STATS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.conversation_stats_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-conversation-stats/1")?,
            conversation_stats::pool_limits(),
        ));
        state.conversation_stats_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-conversation-stats-auth/1")?,
            conversation_stats::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_STATEMENT_IMPORTANCE_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_STATEMENT_IMPORTANCE_DATABASE_URL")
            .context("POLIS_API_STATEMENT_IMPORTANCE_DATABASE_URL required")?;
        state.statement_importance_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-statement-importance/1")?,
            statement_importance::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_TOPIC_SELECTIONS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TOPIC_SELECTIONS_DATABASE_URL")
            .context("POLIS_API_TOPIC_SELECTIONS_DATABASE_URL required")?;
        state.topic_selections_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-topic-selections/1")?,
            topic_selections::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_TREEVITE_MY_INVITES_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TREEVITE_MY_INVITES_DATABASE_URL")
            .context("POLIS_API_TREEVITE_MY_INVITES_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.treevite_my_invites_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-treevite-my-invites/1")?,
            treevite_my_invites::pool_limits(),
        ));
        state.treevite_my_invites_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-treevite-my-invites-auth/1")?,
            treevite_my_invites::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_TOPIC_PRIORITIZE_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_TOPIC_PRIORITIZE_DATABASE_URL")
            .context("POLIS_API_TOPIC_PRIORITIZE_DATABASE_URL required")?;
        state.topic_prioritize_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-topic-prioritize/1")?,
            topic_prioritize::pool_limits(),
        ));
    }
    if std::env::var("POLIS_API_LEGACY_CONVERSATIONS_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_LEGACY_CONVERSATIONS_DATABASE_URL")
            .context("POLIS_API_LEGACY_CONVERSATIONS_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.legacy_conversations_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-legacy-conversations/1")?,
            legacy_conversations::pool_limits(),
        ));
        state.legacy_conversations_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-legacy-conversations-auth/1")?,
            legacy_conversations::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_TREEVITE_ME_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_TREEVITE_ME_DATABASE_URL")
            .context("POLIS_API_TREEVITE_ME_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.treevite_me_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-treevite-me/1")?,
            treevite_me::pool_limits(),
        ));
        state.treevite_me_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-treevite-me-auth/1")?,
            treevite_me::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_XID_REPORT_READS").ok().as_deref() == Some("1") {
        let dsn = std::env::var("POLIS_API_XID_REPORT_DATABASE_URL")
            .context("POLIS_API_XID_REPORT_DATABASE_URL required")?;
        let read_dsn = std::env::var("READ_ONLY_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dsn.clone());
        state.xid_report_db = Some(db::Pool::new(
            config::connector_for_dsn(&read_dsn, "polis-api-xid-report/1")?,
            xid_report::pool_limits(),
        ));
        state.xid_report_auth_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-xid-report-auth/1")?,
            xid_report::pool_limits(),
        ));
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    if std::env::var("POLIS_API_EINVITES_READ_READS")
        .ok()
        .as_deref()
        == Some("1")
    {
        let dsn = std::env::var("POLIS_API_EINVITES_READ_DATABASE_URL")
            .context("POLIS_API_EINVITES_READ_DATABASE_URL required")?;
        state.einvites_read_db = Some(db::Pool::new(
            config::connector_for_dsn(&dsn, "polis-api-einvites-read/1")?,
            einvites_read::pool_limits(),
        ));
    }
    state.integrate_page =
        admin_page::Client::from_env_for("POLIS_API_INTEGRATE_PAGE_READS").await?;
    state.admin_page = admin_page::Client::from_env().await?;
    state.treevite_codes = treevite_codes::Writer::from_env()?;
    state.delphi_entitlements = delphi_entitlements::Entitlements::from_env()?;
    if state.delphi_entitlements.is_some() {
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    // The narrative key routes, off unless POLIS_API_DELPHI_NARRATIVE_KEY_WRITES=1:
    // their own pool on their own login, which must act as their role, and an
    // identity pool of their own; never a participation pool.
    state.delphi_narrative_keys = delphi_narrative_keys::NarrativeKeys::from_env()?;
    if let Some(keys) = state.delphi_narrative_keys.as_ref() {
        keys.check_login().await?;
        state.read_oidc = hybrid_read::Oidc::from_env()?;
        anyhow::ensure!(
            state.read_oidc.is_some(),
            "{}=1 requires POLIS_API_READ_JWKS_FILE: the routes admit signed-in accounts only",
            delphi_narrative_keys::SWITCH
        );
        let admins = std::env::var("ADMIN_UIDS")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "[]".into());
        state.legacy_admin_uids = recent_started::admin_uids(&admins)?;
    }
    let refresh_task = revocation::configure(&mut state).await?;
    let app = Arc::new(state);
    let owner = owner::App::from_env()?;
    Ok(Startup {
        cfg,
        app,
        owner,
        refresh_task,
    })
}

fn topic_report_reader() -> Result<(String, polis_queue_adapter::jobs::transport::Connector)> {
    let dsn = std::env::var("POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL")
        .context("POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL is required for topic report reads")?;
    let env = delphi_topic_report::env_from_setting(
        std::env::var(delphi_topic_report::ENV).ok().as_deref(),
    )?;
    // The common pool can use a password file for a different login.
    let connector =
        config::connector_for_dsn_with_password(&dsn, "polis-api-delphi-topic-report/1", None)?;
    Ok((env, connector))
}

fn blocs_reader() -> Result<(String, polis_queue_adapter::jobs::transport::Connector)> {
    let dsn = std::env::var("POLIS_API_DELPHI_BLOCS_DATABASE_URL")
        .context("POLIS_API_DELPHI_BLOCS_DATABASE_URL is required for blocs reads")?;
    let env = delphi_blocs::env_from_setting(std::env::var(delphi_blocs::ENV).ok().as_deref())?;
    let connector =
        config::connector_for_dsn_with_password(&dsn, "polis-api-delphi-blocs/1", None)?;
    Ok((env, connector))
}

fn main() -> Result<()> {
    let deadline = std::time::Instant::now() + post_votes::write_check::DEADLINE;
    match std::env::args().nth(1).as_deref() {
        Some("check-topic-report-reader") => return topic_report_reader().map(|_| ()),
        Some("check-blocs-reader") => return blocs_reader().map(|_| ()),
        Some("--check-routing-settings") => {
            std::process::exit(routing_weights::deploy::check_main())
        }
        Some("--check-vote-writer") => std::process::exit(check_vote_writer_main(deadline)),
        _ => {}
    }
    let (runtime, checked) =
        if matches!(shadow::role(), Ok(shadow::Role::Main)) && live_writer_selected() {
            within_writer_deadline(deadline, move || {
                let runtime = writer_runtime(tokio::runtime::Builder::new_multi_thread())?;
                let checked = runtime.block_on(check_writer(deadline))?;
                Ok((runtime, Some(checked)))
            })
            .map_err(writer_config_error)?
        } else {
            (
                tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()?,
                None,
            )
        };
    let result = runtime.block_on(run(checked));
    // Tasks still running are dropped; blocking work still running (a write
    // the drain left) is not waited for past this bound (see `shutdown`).
    runtime.shutdown_timeout(shutdown::RUNTIME_BOUND);
    result
}

async fn run(checked: Option<CheckedWriter>) -> Result<()> {
    // The shadow role is its own process with its own listener; it shares
    // nothing below with the main role.
    if shadow::role()? == shadow::Role::Shadow {
        return shadow::run().await;
    }
    let mut signals = shutdown::Signals::install()?;
    let Startup {
        cfg,
        app,
        owner,
        refresh_task,
    } = startup(checked).await?;
    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .with_context(|| format!("bind {}", cfg.listen))?;
    eprintln!(
        "{}",
        startup_routes::line(listener.local_addr()?, &cfg.math_env, |name| std::env::var(
            name
        )
        .ok())
    );
    let pending = {
        let app = app.clone();
        move || shutdown::Pending {
            requests: http::in_progress(),
            dispatches: shutdown::dispatched(),
            background: post_votes::notifications_in_flight(&app)
                + post_comments::notifications_in_flight(&app),
        }
    };
    let handler = Arc::new(move |req: Request| dispatch(app.clone(), owner.clone(), req));
    let stop = async move {
        let signal = signals.recv().await;
        shutdown::stopping();
        eprintln!("{{\"event\":\"polis_api_stopping\",\"signal\":\"{signal}\"}}");
    };
    let result = http::serve_until(listener, handler, http::Listener::Main, stop).await;
    if result.is_ok() {
        shutdown::drain(shutdown::DRAIN_BOUND, pending).await;
    }
    if let Some(task) = refresh_task {
        task.abort();
        let _ = task.await;
    }
    result
}

#[cfg(test)]
mod health_tests {
    use super::*;
    use polis_queue_adapter::jobs::transport::Connector;
    use serde_json::{Value, json};
    use std::time::Duration;

    fn app() -> route::App {
        let cfg = config::Config {
            listen: String::new(),
            math_env: "python".into(),
            cache_size: 1,
            pca_cache_size: 1,
            pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
            dev_mode: false,
            use_network_host: false,
            production: true,
            pool: db::Limits {
                size: 8,
                acquire_timeout: Duration::from_millis(2000),
                statement_timeout: Duration::from_millis(3000),
                max_lifetime: Duration::from_millis(300000),
            },
        };
        let pg = "postgresql://u@127.0.0.1:1/d".parse().unwrap();
        let pool = db::Pool::new(Connector::Plain(Box::new(pg)), cfg.pool.clone());
        let mut app = route::App::new(&cfg, pool);
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let private = String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap();
        let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
        app.participant_keys = Some(
            polis_auth::keys::Keys::from_environment(|name| match name {
                "JWT_PRIVATE_KEY" => Some(private.clone().into()),
                "JWT_PUBLIC_KEY" => Some(public.clone().into()),
                _ => None,
            })
            .unwrap(),
        );
        app
    }

    fn json_body(response: Outgoing, status: u16) -> Value {
        assert_eq!(response.status, status);
        let Body::Fixed(bytes) = response.body else {
            panic!("health must be fixed JSON")
        };
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn next_comment_startup_keeps_ordinary_reads_and_reports_the_refusal() {
        // Isolate the environment and the process-wide startup reason.
        const CHILD: &str = "POLIS_NEXT_COMMENT_STARTUP_TEST";
        if std::env::var_os(CHILD).is_some() {
            let app = startup(None).await.unwrap().app;
            assert!(app.next_comment_db.is_some());
            assert!(app.next_comment_plain);
            assert!(app.next_comment_stored_weights.is_none());
            let health = json_body(
                health_response(
                    &app,
                    &polis_auth::observability::PROCESS,
                    true,
                    "nextComment".into(),
                    std::iter::empty(),
                ),
                200,
            );
            assert_eq!(
                health["nextCommentStoredWeights"],
                json!({"reason": "missing_next_comment_math_update_check"})
            );
            assert!(health.get("postVotesStoredWeights").is_none());
            return;
        }
        let dsn = "postgres://reader@127.0.0.1:9/test";
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "health_tests::next_comment_startup_keeps_ordinary_reads_and_reports_the_refusal",
                "--nocapture",
            ])
            .env_clear()
            .envs([
                (CHILD, "1"),
                ("MATH_ENV", "test"),
                ("TOPICAL_COMMENT_RATIO", "0"),
                ("POLIS_API_DB_TRANSPORT", "loopback"),
                ("POLIS_API_DATABASE_URL", dsn),
                ("POLIS_API_NEXT_COMMENT_READS", "1"),
                ("POLIS_API_NEXT_COMMENT_DATABASE_URL", dsn),
                ("POLIS_API_NEXT_COMMENT_STORED_WEIGHTS", "1"),
                (
                    "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_CONVERSATIONS",
                    "2example00",
                ),
                (routing_weights::load::ENV_DATABASE_URL, dsn),
                (routing_weights::start::ENV_QUEUE_ENV, "scores"),
            ])
            .output()
            .unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{stderr}");
        assert!(
            stderr.contains("missing_next_comment_math_update_check"),
            "{stderr}"
        );
    }

    #[test]
    fn health_reports_the_fields_used_by_deploy_validation() {
        let app = app();
        for reachable in [true, false] {
            let body = json_body(
                health_response(
                    &app,
                    &polis_auth::observability::PROCESS,
                    reachable,
                    String::new(),
                    std::iter::empty(),
                ),
                if reachable { 200 } else { 503 },
            );
            assert_eq!(body.as_object().unwrap().len(), 140);
            // The report topic map: its two counters, its places and its
            // readers' forms (made, at most at once, reused, kept and their
            // bytes), at zero. The deploy's validation reads none of these;
            // the exact set is pinned here so a change to it is seen.
            assert_eq!(body["delphiTopicMapServed"], 0);
            assert_eq!(body["delphiTopicMapFallback"], 0);
            assert_eq!(
                body["delphiTopicMap"],
                json!({"inFlight":0,"maxInFlight":0,"busy":0,"sent":0,"notModified":0,
                    "heldBytes":0,"maxHeldBytes":0,"checked":0,"rewrites":0,"maxRewriting":0,
                    "formsReused":0,"formsKept":0,"formBytesKept":0})
            );
            // The topic report: the same of its own.
            assert_eq!(body["delphiTopicReportServed"], 0);
            assert_eq!(body["delphiTopicReportFallback"], 0);
            assert_eq!(
                body["delphiTopicReport"],
                json!({"inFlight":0,"busy":0,"sent":0,"notModified":0,"made":0,
                    "madeOfOlder":0,"leftOut":0,"formsKept":0})
            );
            assert_eq!(
                body["delphiBlocs"],
                json!({"inFlight":0,"busy":0,"sent":0,"notModified":0,"made":0,
                    "formsKept":0})
            );
            // The featured-participants route: its two counters, and every
            // hand-back reason by name, at zero.
            assert_eq!(body["votesFamousServed"], 0);
            assert_eq!(body["votesFamousFallback"], 0);
            assert_eq!(
                body["votesFamousHandbacks"],
                json!({"off":0,"request":0,"identity":0,"conversation":0,"math_unreadable":0,
                    "math_incoherent":0,"math_shape":0,"ambiguous_rows":0,"oversize":0,
                    "database":0,"deadline":0})
            );
            // The comment handler is off unless its own switch is set.
            assert_eq!(body["postComments"]["enabled"], false);
            assert_eq!(body["postComments"]["mode"], "off");
            assert_eq!(body["postComments"]["handBackReasons"], json!({}));
            assert_eq!(
                body["pcaCache"],
                json!({"entries":0,"bytes":0,"maxEntries":1,"maxBytes":crate::pca::DEFAULT_CACHE_BYTES,"evictionsEntries":0,"evictionsBytes":0,"oversized":0})
            );
            assert_eq!(body["reportCommentsServed"], 0);
            assert_eq!(body["reportCommentsFallback"], 0);
            assert_eq!(body["participantKeysLoaded"], true);
            assert_eq!(
                body["participantPublicKeyFingerprint"],
                app.participant_keys.as_ref().unwrap().fingerprint()
            );
            assert_eq!(body["version"], env!("POLIS_VERSION"));
            assert_eq!(body["commit"], env!("GIT_HASH"));
            assert_eq!(body["status"], if reachable { "ok" } else { "degraded" });
            assert_eq!(body["mathEnv"], "python");
            assert_eq!(
                body["routing"],
                json!({"configuredRoutes": "", "enabledSwitches": []})
            );
            assert_eq!(
                body["pools"]["common"],
                json!({
                    "readOnly": true, "reachable": reachable, "limit": 8, "available": 8,
                    "acquireTimeoutMs": 2000, "statementTimeoutMs": 3000, "maxLifetimeMs": 300000
                })
            );
        }
    }

    #[test]
    fn health_reports_only_explicit_route_switches_in_sorted_order() {
        let environment = [
            ("POLIS_API_ROBOTS_READS", "1"),
            ("POLIS_API_POST_TREEVITE_WAVES", "1"),
            ("POLIS_API_POST_VOTES", "1"),
            ("POLIS_API_OWNER_LIST", "1"),
            ("POLIS_API_TOPIC_SELECTION_WRITES", "1"),
            ("POLIS_API_START", "1"),
            ("POLIS_API_USERS_READS", "true"),
            ("POLIS_API_VOTES_READS", "0"),
            ("OTHER_READS", "1"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let body = json_body(
            health_response(
                &app(),
                &polis_auth::observability::PROCESS,
                true,
                "pca2,robots".into(),
                environment,
            ),
            200,
        );
        assert_eq!(
            body["routing"],
            json!({
                "configuredRoutes": "pca2,robots",
                "enabledSwitches": ["POLIS_API_OWNER_LIST", "POLIS_API_POST_TREEVITE_WAVES", "POLIS_API_POST_VOTES", "POLIS_API_ROBOTS_READS", "POLIS_API_TOPIC_SELECTION_WRITES"]
            })
        );
    }
}

#[cfg(all(test, feature = "db-tests"))]
mod startup_wiring_tests;

#[cfg(all(test, feature = "db-tests"))]
mod older_database_shape_tests;

#[cfg(all(test, feature = "db-tests"))]
mod comment_list_participant_reads_tests;

#[cfg(test)]
mod writer_reply_bounds_tests;
