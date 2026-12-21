//! Independent small vectors for divisive-gic/1 at its spread test point.
//! Run with rustc --edition 2024 make_crosscheck_6.rs and save stdout.
//! Each row lists A, D, passes and diluted marks, then early and later
//! tickets with the neighbour set and again without it.
//! The last comment has no votes and is nearest to the first.
type Cell = (u32, u32, u32, f64);

fn main() {
    let cells: [[Cell; 5]; 5] = [
        [
            (9, 1, 0, 1.0),
            (1, 9, 0, 0.0),
            (0, 0, 0, 0.0),
            (4, 2, 2, 0.05),
            (1, 0, 3, 0.0),
        ],
        [
            (9, 1, 0, 0.0),
            (9, 1, 0, 0.0),
            (8, 0, 1, 0.0),
            (3, 0, 7, 0.0),
            (0, 2, 0, 0.0),
        ],
        [
            (1, 3, 1, 0.0),
            (0, 0, 0, 0.0),
            (0, 0, 0, 0.0),
            (0, 0, 0, 0.0),
            (0, 0, 0, 0.0),
        ],
        [
            (0, 0, 8, 0.0),
            (0, 0, 0, 0.0),
            (0, 0, 3, 0.0),
            (0, 0, 0, 0.0),
            (0, 0, 0, 0.0),
        ],
        [(0, 0, 0, 0.0); 5],
    ];
    let seen = |(a, d, p, _): Cell| f64::from(a + d + p);
    println!("[");
    let mut comma = "";
    for groups in [1, 2, 5] {
        let g = groups as f64;
        for (j, row) in cells.iter().enumerate() {
            let mut q = vec![];
            let (mut a, mut d, mut s, mut r) = (0.0, 0.0, 0.0, 0.0);
            let (mut yes, mut no, mut lift) = (1.0_f64, 1.0_f64, 1.0_f64);
            let mut own_lift = 1.0_f64;
            let mut input = vec![];
            for (i, &cell) in row.iter().take(groups).enumerate() {
                let (u, v, passes, m) = cell;
                input.push(format!("[{u},{v},{passes},{m}]"));
                let (x, y, n) = (f64::from(u), f64::from(v), seen(cell));
                a += x;
                d += y;
                s += n;
                r += if n > 0.0 {
                    (x + y + 1.0) / (n + 2.0)
                } else {
                    1.0
                };
                if x + y > 0.0 {
                    q.push((x + 1.0) / (x + y + 2.0));
                }
                yes *= (x + 1.0) / (n + 2.0);
                no *= (y + 1.0) / (n + 2.0);
                if groups < 2 {
                    continue;
                }
                let total: f64 = cells.iter().map(|c| seen(c[i])).sum();
                let marks: f64 = cells.iter().map(|c| c[i].3).sum();
                let edge = if j == 4 || j == 0 {
                    f64::from((-0.1_f64).exp() as f32)
                } else {
                    0.0
                };
                let other = cells[4 - j][i];
                let z = if marks > 0.0 {
                    let usual = marks / total;
                    (m + edge * other.3 + 20.0 * usual) / ((n + edge * seen(other) + 20.0) * usual)
                        - 1.0
                } else {
                    0.0
                };
                let own = 1.0 + 0.15 * (1.0 - (-2.0 * m).exp());
                own_lift *= own;
                lift *= own + 0.6 * (1.0 - (-z.max(0.0)).exp());
            }
            let pass = 0.25 + 0.75 * r / g;
            let division = if q.len() >= 2 {
                let n = q.len() as f64;
                let mean = q.iter().sum::<f64>() / n;
                2.0 * (q.iter().map(|p| (p - mean).powi(2)).sum::<f64>() / n).sqrt()
            } else if a + d > 0.0 {
                4.0 * a * d / (a + d).powi(2)
            } else {
                0.0
            };
            let agreement = if groups < 2 {
                0.5
            } else {
                yes.max(no).powf(1.0 / g)
            };
            let tickets = |x, product: f64| {
                (if s > 0.0 { pass * (0.5 + x) } else { 1.0 }) * product.powf(1.0 / g)
            };
            println!(
                "{comma}[{groups},{j},[{}],[{},{}],[{},{}]]",
                input.join(","),
                tickets(division, lift),
                tickets(agreement, lift),
                tickets(division, own_lift),
                tickets(agreement, own_lift)
            );
            comma = ",";
        }
    }
    println!("]");
}
