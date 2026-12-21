//! Version two of the shadow snapshot stores only comment data.
//! Training and admission are external.
use super::{Active, Answer, HISTORY, LIMIT, PROBES, Refusal, Response};
use sha2::{Digest, Sha256};

pub const MAX_AGE_MS: i64 = 900_000;
const RANK: usize = 8;
const MAGIC: [u8; 8] = *b"PLSDRW02";
const ROW: usize = 4 + 8 * (2 + RANK * 2);
const HEADER: usize = 8 + 4 + 4 + 8 + 8 + 96 + 4 + 80 + PROBES * 4;
pub const MAX_BYTES: usize = HEADER + 4096 * ROW;
const EPS: f64 = 1e-4;
type Digest32 = [u8; 32];
type Vector = [f64; RANK];
type Adjustment = [[f64; 5]; 2];

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Variant {
    Votes = 1,
    Text = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    pub zid: i32,
    pub tick: i64,
    pub last_vote_ms: i64,
    pub variant: Variant,
    pub chain: Digest32,
    pub capture: Digest32,
    pub code: Digest32,
    pub output_sha256: Digest32,
}

impl Expected {
    fn valid(&self, now: i64) -> bool {
        self.zid > 0
            && self.tick >= 0
            && self.last_vote_ms > 0
            && now >= self.last_vote_ms
            && now - self.last_vote_ms <= MAX_AGE_MS
            && ![self.chain, self.capture, self.code, self.output_sha256].contains(&[0; 32])
    }
}
struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (front, rest) = self.0.split_at_checked(N)?;
        self.0 = rest;
        front.try_into().ok()
    }
    fn scalar(&mut self, bound: f64) -> Option<f64> {
        let x = f64::from_be_bytes(self.bytes()?);
        (x.is_finite() && x.abs() <= bound).then_some(x)
    }
}

struct Row {
    tid: i32,
    rates: [f64; 2],
    v: [Vector; 2],
    // Precompute calibrated intercepts at depths five and six.
    offset: [[f64; 2]; 2],
}
pub struct Snapshot {
    id: Expected,
    rows: Vec<Row>,
    probes: [usize; PROBES],
    calib: u8,
    adjust: Adjustment,
}
impl Snapshot {
    /// Validate once, outside the hot path. Require the shadow bit and
    /// independent digest. Check canonical ordering, sizes and field ranges.
    pub fn load(body: &[u8], id: Expected, now: i64) -> Option<Self> {
        if !id.valid(now)
            || !(HEADER + ROW..=MAX_BYTES).contains(&body.len())
            || <Digest32>::from(Sha256::digest(body)) != id.output_sha256
        {
            return None;
        }
        let mut b = Reader(body);
        if b.bytes::<8>()? != MAGIC
            || b.bytes::<3>()? != [RANK as u8, HISTORY as u8, id.variant as u8]
        {
            return None;
        }
        let flags = b.bytes::<1>()?[0];
        if !(4..=7).contains(&flags)
            || i32::from_be_bytes(b.bytes()?) != id.zid
            || i64::from_be_bytes(b.bytes()?) != id.tick
            || i64::from_be_bytes(b.bytes()?) != id.last_vote_ms
            || b.bytes::<32>()? != id.chain
            || b.bytes::<32>()? != id.capture
            || b.bytes::<32>()? != id.code
        {
            return None;
        }
        let n = u32::from_be_bytes(b.bytes()?) as usize;
        if !(1..=4096).contains(&n) || body.len() != HEADER + n * ROW {
            return None;
        }
        let calib = flags & 3;
        let mut adjust = [[0.; 5]; 2];
        for (k, coef) in adjust.iter_mut().enumerate() {
            for a in coef.iter_mut() {
                *a = b.scalar(128.)?;
            }
            if calib & (1 << k) == 0 && *coef != [0.; 5] {
                return None;
            }
        }
        let mut probes = [0; PROBES];
        for j in &mut probes {
            *j = u32::from_be_bytes(b.bytes()?) as usize;
            if *j >= n {
                return None;
            }
        }
        let mut rows = Vec::with_capacity(n);
        let mut last = -1;
        for _ in 0..n {
            let tid = i32::from_be_bytes(b.bytes()?);
            if tid <= last {
                return None;
            }
            last = tid;
            let rates = [b.scalar(1.)?, b.scalar(1.)?];
            if rates.iter().any(|&r| r <= 0. || r >= 1.) {
                return None;
            }
            let mut v = [[0.; RANK]; 2];
            for axis in &mut v {
                for a in axis {
                    *a = b.scalar(64.)?;
                }
            }
            let mut offset = [[0.; 2]; 2];
            for (k, coef) in adjust.iter().enumerate() {
                let p = rates[k].clamp(EPS, 1. - EPS);
                let base = coef[0] + coef[1] * (p / (1. - p)).ln();
                for (a, bias) in offset[k].iter_mut().enumerate() {
                    *bias = base + coef[2] * ((HISTORY + a) as f64).ln_1p();
                }
            }
            rows.push(Row {
                tid,
                rates,
                v,
                offset,
            });
        }
        b.0.is_empty().then_some(Self {
            id,
            rows,
            probes,
            calib,
            adjust,
        })
    }
    fn row(&self, tid: i32) -> Result<&Row, Refusal> {
        self.rows
            .binary_search_by_key(&tid, |x| x.tid)
            .map(|i| &self.rows[i])
            .map_err(|_| Refusal::UnscopedStatement)
    }
    #[inline]
    fn probability(&self, x: &Row, k: usize, after: bool, habit: f64, effect: f64) -> f64 {
        let v = if self.calib & (1 << k) != 0 {
            let c = &self.adjust[k];
            let z = x.offset[k][usize::from(after)] + 4. * (c[3] * habit + c[4] * effect);
            1. / (1. + (-z).exp())
        } else {
            x.rates[k] + effect
        };
        v.clamp(EPS, 1. - EPS)
    }
}

#[inline]
fn dot(a: &Vector, b: &Vector) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

struct Person {
    inv: [Vector; RANK],
    z: Vector,
    sum: f64,
    count: f64,
}
impl Person {
    fn new() -> Self {
        let mut inv = [[0.; RANK]; RANK];
        for (i, r) in inv.iter_mut().enumerate() {
            r[i] = 1. / 3.;
        }
        Self {
            inv,
            z: [0.; RANK],
            sum: 0.,
            count: 0.,
        }
    }
    fn update(&self, v: &Vector) -> Result<(Vector, f64), Refusal> {
        let w = self.inv.map(|r| dot(&r, v));
        let d = 1. + dot(v, &w);
        if d.is_finite() && d > 0. {
            Ok((w, d))
        } else {
            Err(Refusal::Numerics)
        }
    }
    fn add(&mut self, v: &Vector, residual: f64) -> Result<(), Refusal> {
        let (w, d) = self.update(v)?;
        let error = residual - dot(v, &self.z);
        for (i, row) in self.inv.iter_mut().enumerate() {
            let gain = w[i] / d;
            self.z[i] += gain * error;
            for (a, b) in row.iter_mut().zip(w) {
                *a -= gain * b;
            }
        }
        self.sum += residual;
        self.count += 1.;
        Ok(())
    }
    fn habit(&self) -> f64 {
        self.sum / (5. + self.count)
    }
    fn change(&self, model: &Snapshot, x: &Row, k: usize) -> Result<Change, Refusal> {
        let v = &x.v[k];
        let effect = dot(v, &self.z);
        let prior = model.probability(x, k, false, self.habit(), effect);
        let (w, d) = self.update(v)?;
        let residual = -x.rates[k];
        Ok(Change {
            prior,
            gain: w.map(|v| v / d),
            error: [residual - effect, residual + 1. - effect],
            habit: [
                (self.sum + residual) / (6. + self.count),
                (self.sum + residual + 1.) / (6. + self.count),
            ],
        })
    }
}
struct Change {
    prior: f64,
    gain: Vector,
    error: [f64; 2], // complements first, observed outcome second
    habit: [f64; 2],
}

#[inline]
fn law(pass: f64, yes: f64) -> [f64; 3] {
    [pass, (1. - pass) * yes, (1. - pass) * (1. - yes)]
}
#[inline]
fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
}

impl Active<'_> {
    pub(super) fn utilities(
        &self,
        variant: Variant,
        history: &[Response],
        ids: &[i32],
    ) -> Result<[f64; LIMIT], Refusal> {
        self.weighted_utilities(variant, history, ids, None)
    }

    pub(super) fn weighted_utilities(
        &self,
        variant: Variant,
        history: &[Response],
        ids: &[i32],
        weights: Option<&[f64; PROBES]>,
    ) -> Result<[f64; LIMIT], Refusal> {
        let uniform = [1.; PROBES];
        let weights = weights.unwrap_or(&uniform);
        let norm = weights.iter().sum::<f64>();
        let m = self.snapshot;
        if self.expected != &m.id || !m.id.valid(self.now_ms) {
            return Err(Refusal::Generation);
        }
        if m.id.variant != variant {
            return Err(Refusal::Variant);
        }
        let mut pass = Person::new();
        let mut side = Person::new();
        for h in history {
            let row = m.row(h.tid)?;
            let passed = matches!(h.answer, Answer::Pass);
            pass.add(&row.v[0], f64::from(passed) - row.rates[0])?;
            if !passed {
                side.add(
                    &row.v[1],
                    f64::from(matches!(h.answer, Answer::Agree)) - row.rates[1],
                )?;
            }
        }
        // Cache the position on each probe. A pass leaves the conditional
        // preference unchanged but increments global depth in calibration.
        let probes = m.probes.map(|i| {
            let r = &m.rows[i];
            let e = dot(&side.z, &r.v[1]);
            let skipped = m.probability(r, 1, true, side.habit(), e);
            (r, dot(&pass.z, &r.v[0]), e, skipped)
        });
        let mut values = [0.; LIMIT];
        for (dst, &tid) in values.iter_mut().zip(ids) {
            let x = m.row(tid)?;
            let p = pass.change(m, x, 0)?;
            let s = side.change(m, x, 1)?;
            let [pp, pa, pd] = law(p.prior, s.prior);
            let mut value = 0.;
            for (&(r, e0, e1, skip), &weight) in probes.iter().zip(weights) {
                let g0 = dot(&p.gain, &r.v[0]);
                let g1 = dot(&s.gain, &r.v[1]);
                let pass_after = m.probability(r, 0, true, p.habit[1], e0 + p.error[1] * g0);
                let answer_after = m.probability(r, 0, true, p.habit[0], e0 + p.error[0] * g0);
                let agree_after = m.probability(r, 1, true, s.habit[1], e1 + s.error[1] * g1);
                let disagree_after = m.probability(r, 1, true, s.habit[0], e1 + s.error[0] * g1);
                let u = law(pass_after, skip);
                let a = law(answer_after, agree_after);
                let d = law(answer_after, disagree_after);
                // Pairwise expression for variance avoids subtracting nearly equal squares.
                value += weight
                    * (pp * pa * distance(u, a)
                        + pp * pd * distance(u, d)
                        + pa * pd * distance(a, d));
            }
            *dst = value / norm;
            if !dst.is_finite() || *dst < 0. || *dst > 1. {
                return Err(Refusal::Numerics);
            }
        }
        Ok(values)
    }
}

impl Snapshot {
    pub(super) fn checked_probes(
        &self,
        id: &Expected,
        counts: &[super::importance::Counts],
    ) -> Result<[usize; PROBES], Refusal> {
        if &self.id != id {
            return Err(Refusal::Generation);
        }
        if counts.len() != self.rows.len()
            || self.rows.iter().zip(counts).any(|(r, c)| r.tid != c.tid)
        {
            return Err(Refusal::UnscopedStatement);
        }
        Ok(self.probes)
    }
    /// Membership in this exact generation. This never grants eligibility.
    pub fn contains(&self, tid: i32) -> bool {
        self.row(tid).is_ok()
    }
}
