//! `polis-routing-jobs`: runs the routing weights jobs (the comment scores) of
//! the Postgres queue, class `math_compute`, kind `routing_weights`, on the
//! math worker's loop. Exits 0 immediately, reading and opening nothing,
//! unless `POLIS_JOBS_ROUTING_WORKER=1`. Exit 2: invalid configuration. Exit
//! 3: the database lacks the math tables. Exit 4: a step ran past its maximum.
//! `polis-routing-jobs --version` prints the name and the crate version and
//! exits 0 without reading the environment.

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("polis-routing-jobs {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    std::process::exit(polis_math_routing::program::run(|k| std::env::var(k).ok()));
}
