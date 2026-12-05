//! `GET /api/v3/delphi/topicReport?report_id=<id>`: the topic report of the
//! report's conversation.
//!
//! - **200 with a report**: a `polis-topic-report/1` document
//!   ([`crate::topic_report`] in this crate), in the form a reader gets:
//!   the comments participants are not shown now are out of it, and every
//!   sentence that cites one. It has a `schema`; the other answers do not.
//! - **200 without one**: [`NoReport`]. Nothing is stored for the
//!   conversation.
//! - **A refusal**: [`Refusal`], with [`Refused`]'s status.
//!
//! The same answer for everyone who holds the report id: no sign-in changes it.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/api/v3/delphi/topicReport";

/// Route metadata is separate from the immutable numbers document and its digest.
#[derive(Debug, Serialize)]
pub struct ReportResponse<R> {
    #[serde(flatten)]
    pub report: R,
    /// Digest to use in `?version=` for this capture.
    pub version: String,
    /// Available dated captures, newest first; not a promise of all history.
    pub versions: Vec<Version>,
    pub freshness: Freshness,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub numbers_sha256: String,
    pub read_at_ms: u64,
}

/// Missing capture provenance is unknown, never evidence of no new activity.
/// Deltas compare raw stored vote rows and submitted comments with the capture.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Freshness {
    Fresh {
        captured_at_ms: u64,
        checked_at_ms: u64,
        new_votes: u64,
        new_comments: u64,
    },
    Stale {
        captured_at_ms: u64,
        checked_at_ms: u64,
        new_votes: u64,
        new_comments: u64,
    },
    Unknown {
        captured_at_ms: u64,
        checked_at_ms: u64,
        reason: UnknownReason,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    CaptureBoundaryUnavailable,
    ObservationUnavailable,
    ObservationIncomparable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Success {
    Success,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Error,
}

/// 200: the report id is known and its conversation has no topic report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NoReport {
    pub status: Success,
    pub message: String,
    pub report_id: String,
    pub reason: NoReportReason,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoReportReason {
    /// No report has been made, or it is not kept any more.
    NotStored,
}

impl NoReport {
    pub fn new(report_id: String) -> Self {
        Self {
            status: Success::Success,
            message: "No topic report is stored for this conversation".into(),
            report_id,
            reason: NoReportReason::NotStored,
        }
    }
}

/// The body of every refusal.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub status: Failure,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// 400: no `report_id`, or an empty one.
    MissingReport,
    /// 404: no report with this id, or one without a conversation.
    UnknownReport(String),
    /// 404: the requested saved numbers digest is not available.
    UnknownVersion,
    /// 422: the report is larger than this route sends. Never truncated.
    TooLarge,
    /// 500: what is stored is not a report, or the route's login may not read
    /// what it needs. The answer names nothing more.
    Unreadable,
    /// 503 with `Retry-After`: the route is full, or the database slower than
    /// its limits. Asking again later is safe.
    Busy,
}

pub const TOO_LARGE: &str = "polis_err_topic_report_too_large";
pub const UNREADABLE: &str = "polis_err_topic_report_unreadable";
pub const BUSY: &str = "polis_err_topic_report_busy";
/// The seconds a busy refusal asks the client to wait.
pub const RETRY_AFTER: &str = "1";

impl Refused {
    pub fn status(&self) -> u16 {
        match self {
            Self::MissingReport => 400,
            Self::UnknownReport(_) | Self::UnknownVersion => 404,
            Self::TooLarge => 422,
            Self::Unreadable => 500,
            Self::Busy => 503,
        }
    }

    pub fn body(&self) -> Refusal {
        let (message, report_id) = match self {
            Self::MissingReport => ("report_id is required", None),
            Self::UnknownReport(id) => (
                "Could not find conversation for report_id",
                Some(id.clone()),
            ),
            Self::UnknownVersion => ("polis_err_topic_report_version_not_found", None),
            Self::TooLarge => (TOO_LARGE, None),
            Self::Unreadable => (UNREADABLE, None),
            Self::Busy => (BUSY, None),
        };
        Refusal {
            status: Failure::Error,
            message: message.into(),
            report_id,
        }
    }
}
