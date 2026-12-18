//! Compile with rustc --edition 2024 make_extremity.rs and save stdout.
//! Compare the two projected endpoints directly. Each test uses two
//! groups voting 9/1 and 1/9 with two passes each, and no marks.
fn main() {
    let rows = [
        [0.36, -0.48, 0.8, 0.0, 0.0],
        [0.48, -0.64, -0.6, 0.0, 0.0],
        [0.0, 0.0, 0.0, -1.0, 0.0],
    ];
    let columns = rows[0].len();
    let pass = 0.25 + 0.75 * 11.0 / 14.0;
    let later = pass * (0.5 + (10.0_f64 * 2.0).sqrt() / 14.0);
    println!("{{\"rows\":{rows:?},\"later\":{later},\"cases\":[");
    let mut comma = "";
    for n in 1..=rows.len() {
        let mut gaps = Vec::new();
        for j in 0..columns {
            let mut gap = 0.0_f64;
            for row in &rows[..n] {
                let agree = (columns as f64).sqrt() * row[j];
                let disagree = -agree;
                gap = gap.hypot(agree - disagree);
            }
            gaps.push(gap);
        }
        let nonzero = gaps.iter().filter(|&&gap| gap > 0.0).count();
        let rms = gaps.iter().copied().fold(0.0_f64, f64::hypot) / (nonzero as f64).sqrt();
        for r in [0.25, 0.5, 1.0, 2.0, 4.0] {
            let early: Vec<_> = gaps
                .iter()
                .map(|gap| {
                    let relative = gap / rms;
                    pass * (0.5 + relative / (relative + r))
                })
                .collect();
            println!("{comma}[{n},{r:?},{early:?}]");
            comma = ",";
        }
    }
    println!("]}}");
}
