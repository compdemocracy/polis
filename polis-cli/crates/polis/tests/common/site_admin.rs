//! The kept answer "this sign-in is a site administrator's", written as
//! `polis auth status` keeps it for a token from the environment.
use sha2::Digest;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

pub fn credentials(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("credentials")
}

/// The file that holds a scope's record.
pub fn record_path(dir: &std::path::Path, site: &str, scope: &str) -> std::path::PathBuf {
    let key = serde_json::to_vec(&(site, scope)).unwrap();
    credentials(dir).join(format!(
        "{}.json",
        uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, &key)
    ))
}

pub fn mark(dir: &std::path::Path, site: &str, origin: &str, token: &str) {
    use std::io::Write;
    let parent = credentials(dir);
    if !parent.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
    }
    let scope = format!("{origin}#token-override");
    let record = serde_json::json!({"site":site,"origin":scope,"token":null,"site_admin":true,
        "token_sha256":format!("{:x}", sha2::Sha256::digest(token.as_bytes()))});
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(record_path(dir, site, &scope))
        .unwrap()
        .write_all(record.to_string().as_bytes())
        .unwrap();
}
