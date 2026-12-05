//! Partition route configuration before creating any runtime or database pool.
use anyhow::{Result, bail};

pub const UPSTREAM: &str = "polis-api-participation:5103";
pub const ROUTES: &[&str] = &[
    "comments",
    "nextComment",
    "votesRead",
    "postVotes",
    "postComments",
];
const SWITCHES: &[&str] = &[
    "POLIS_API_COMMENT_READS",
    "POLIS_API_NEXT_COMMENT_READS",
    "POLIS_API_VOTES_READS",
    "POLIS_API_POST_VOTES",
    "POLIS_API_POST_COMMENTS",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lane {
    All,
    General,
    Participation,
}

impl Lane {
    pub fn parse(role: &str, upstream: &str) -> Result<Self> {
        if !upstream.is_empty() && upstream != UPSTREAM {
            bail!("invalid RUST_API_PARTICIPATION_UPSTREAM");
        }
        match role {
            "participation" => Ok(Self::Participation),
            "" | "all" if upstream.is_empty() => Ok(Self::All),
            "" | "all" => Ok(Self::General),
            _ => bail!("invalid POLIS_API_SERVICE_LANE"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::General => "general",
            Self::Participation => "participation",
        }
    }

    pub fn routes(self, routes: &str) -> String {
        if self == Self::All {
            return routes.into();
        }
        routes
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|r| !r.is_empty())
            .filter(|r| ROUTES.contains(r) == (self == Self::Participation))
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn removes(self, name: &str) -> bool {
        if self == Self::All {
            return false;
        }
        if self == Self::General {
            return SWITCHES.contains(&name);
        }
        // Deny future route switches by default, including ones not yet in
        // the startup route inventory. Token verification remains shared by
        // the participating handlers; it is not a slower route.
        let route_switch = name.starts_with("POLIS_API_")
            && (name.ends_with("_READS")
                || name.ends_with("_WRITES")
                || matches!(
                    name,
                    "POLIS_API_POST_VOTES"
                        | "POLIS_API_POST_COMMENTS"
                        | "POLIS_API_POST_TREEVITE_WAVES"
                )
                || name == "POLIS_API_OWNER_LIST"
                || name == "POLIS_API_TREEVITE_WRITE");
        route_switch && !SWITCHES.contains(&name) && name != "POLIS_API_PARTICIPANT_READS"
    }
}

pub fn allows_path(path: &str) -> bool {
    matches!(
        path,
        "/api/v3/comments"
            | "/api/v3/nextComment"
            | "/api/v3/votes"
            | "/api/v3/votes/me"
            | "/health"
    )
}

/// Called only by main, before any runtime or thread exists. Pool constructors
/// and health see the same partitioned configuration. Shadow processes retain
/// their independent configuration and are never partitioned here.
pub fn prepare() -> Result<()> {
    if std::env::var("POLIS_API_ROLE").ok().as_deref() == Some("shadow") {
        return Ok(());
    }
    let lane = Lane::parse(
        &std::env::var("POLIS_API_SERVICE_LANE").unwrap_or_default(),
        &std::env::var("RUST_API_PARTICIPATION_UPSTREAM").unwrap_or_default(),
    )?;
    let names: Vec<_> = std::env::vars_os().map(|(k, _)| k).collect();
    let routes = lane.routes(&std::env::var("RUST_API_ROUTES").unwrap_or_default());
    // SAFETY: main calls this before starting any threads. Do not call from
    // startup(), which tests may invoke inside a running multithreaded runtime.
    unsafe {
        for name in names {
            if name.to_str().is_some_and(|n| lane.removes(n)) {
                std::env::remove_var(name);
            }
        }
        std::env::set_var("POLIS_API_SERVICE_LANE", lane.name());
        std::env::set_var("RUST_API_ROUTES", routes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_partition_without_enabling_any_handler() {
        let routes =
            "pca2,comments nextComment,votesRead,postVotes,postComments,reportComments,votesShadow";
        assert_eq!(Lane::All.routes(routes), routes);
        assert_eq!(Lane::Participation.routes(routes), ROUTES.join(","));
        assert_eq!(
            Lane::General.routes(routes),
            "pca2,reportComments,votesShadow"
        );
        for name in crate::startup_routes::switch_names() {
            assert_eq!(Lane::Participation.removes(name), !SWITCHES.contains(&name));
            assert_eq!(Lane::General.removes(name), SWITCHES.contains(&name));
            assert!(!Lane::All.removes(name));
        }
        assert!(Lane::Participation.removes("POLIS_API_FUTURE_REPORT_READS"));
        for name in [
            "POLIS_API_PARTICIPANT_READS",
            "JWT_PRIVATE_KEY",
            "DATABASE_URL",
            "POLIS_API_POST_VOTES_IDENTITY",
        ] {
            assert!(!Lane::Participation.removes(name));
        }
    }

    #[test]
    fn explicit_selector_and_closed_dispatch() {
        assert_eq!(Lane::parse("", "").unwrap(), Lane::All);
        assert_eq!(Lane::parse("", UPSTREAM).unwrap(), Lane::General);
        assert_eq!(
            Lane::parse("participation", UPSTREAM).unwrap(),
            Lane::Participation
        );
        assert!(Lane::parse("", "polis-api:5100").is_err());
        assert!(Lane::parse("typo", "").is_err());
        for path in [
            "/api/v3/comments",
            "/api/v3/nextComment",
            "/api/v3/votes",
            "/api/v3/votes/me",
            "/health",
        ] {
            assert!(allows_path(path));
        }
        for path in [
            "/api/v3/math/pca2",
            "/api/v3/comments/report",
            "/api/v3/delphi/topicMap",
            "/api/v3/votes/famous",
        ] {
            assert!(!allows_path(path));
        }
    }
}
