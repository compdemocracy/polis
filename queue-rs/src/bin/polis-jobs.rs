//! `polis-jobs`: runs jobs of one worker class (`POLIS_JOBS_WORKER_CLASS`:
//! `delphi`, the Delphi stages, `large`, the math rebuild, or `math_compute`,
//! the math worker, which needs `POLIS_JOBS_MATH_WORKER=1`) from the
//! Postgres queue. Exits 0 immediately unless `POLIS_JOBS_ENABLED=1`. Exit 2:
//! invalid configuration or an unwritable journal. Exit 3: the database lacks
//! a contract the class may run on (`polis-queue/2` or `/3` for `delphi`,
//! `/3` for `large`). `polis-jobs --version` prints the name and the crate
//! version and exits 0 without reading the environment.
use polis_queue_adapter::jobs::{claim, config, math};

fn main() {
    if std::env::args().nth(1).as_deref() == Some("graph-admit") {
        if polis_queue_adapter::jobs::admission::command().is_err() {
            eprintln!("graph admission refused or outcome unknown");
            std::process::exit(2);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("graph-registry") {
        match polis_queue_adapter::job_graph_contract::registry() {
            Ok(rows) => println!("{}", serde_json::json!(rows)),
            Err(_) => std::process::exit(2),
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("polis-jobs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    match config::load(|k| std::env::var(k).ok()) {
        Ok(config::Load::Disabled) => std::process::exit(0),
        Ok(config::Load::Ready(cfg)) if cfg.worker_class == config::WorkerClass::MathCompute => {
            std::process::exit(math::run(*cfg, math::Steps::built))
        }
        Ok(config::Load::Ready(cfg)) => std::process::exit(claim::run(*cfg)),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(claim::EXIT_CONFIG);
        }
    }
}
