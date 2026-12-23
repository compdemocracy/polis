//! Test databases and roles have generated, identifier-safe names.
//! Try both drops. Report cleanup failures even during another panic.
use postgres::Client;
use std::{borrow::BorrowMut, io::Write};

pub fn database(
    admin: Result<impl BorrowMut<Client>, postgres::Error>,
    database: &str,
    role: Option<&str>,
) {
    let mut errors = Vec::new();
    match admin {
        Err(error) => errors.push(format!("connect for {database}: {error}")),
        Ok(mut admin) => {
            let admin = admin.borrow_mut();
            let mut drop_object = |sql: String| {
                if let Err(error) = admin.batch_execute(&sql) {
                    errors.push(format!("{sql}: {error} ({:?})", error.code()));
                }
            };
            drop_object(format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"));
            if let Some(role) = role {
                drop_object(format!("DROP ROLE IF EXISTS {role}"));
            }
        }
    }
    if !errors.is_empty() {
        failed(&errors.join(", "));
    }
}

pub fn failed(detail: &str) {
    let message = format!("fixture teardown failed: {detail}");
    if std::thread::panicking() {
        let _ = writeln!(std::io::stderr(), "{message}");
    } else {
        panic!("{message}");
    }
}
