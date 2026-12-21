use super::*;
use sha2::{Digest, Sha256};
pub fn fixture(variant: Variant) -> (Expected, Vec<u8>) {
    let mut bytes = b"PLSDRW02".to_vec();
    bytes.extend([8, 5, variant as u8, 7]);
    bytes.extend(1i32.to_be_bytes());
    bytes.extend(3i64.to_be_bytes());
    bytes.extend(900i64.to_be_bytes());
    bytes.extend([1u8; 32]);
    bytes.extend([2u8; 32]);
    bytes.extend([3u8; 32]);
    bytes.extend(72u32.to_be_bytes());
    for v in [0.1_f64, 0.8, 0.1, 0.25, 0.4].repeat(2) {
        bytes.extend(v.to_be_bytes());
    }
    for i in 0..32u32 {
        bytes.extend((i + 5).to_be_bytes());
    }
    for i in 0..72i32 {
        bytes.extend(i.to_be_bytes());
        let j = if i == 6 { 5 } else { i };
        bytes.extend(0.33_f64.to_be_bytes());
        bytes.extend((0.15 + 0.1 * (j % 7) as f64).to_be_bytes());
        for k in 0..16 {
            let v = ((((j + 1) * (k + 3)) % 11) as f64 - 5.) / 4.;
            bytes.extend(v.to_be_bytes());
        }
    }
    let id = Expected {
        zid: 1,
        tick: 3,
        last_vote_ms: 900,
        chain: [1; 32],
        capture: [2; 32],
        code: [3; 32],
        variant,
        output_sha256: Sha256::digest(&bytes).into(),
    };
    (id, bytes)
}

pub fn history() -> [Response; HISTORY] {
    core::array::from_fn(|i| Response {
        tid: i as i32,
        answer: [Answer::Pass, Answer::Disagree, Answer::Agree][i % 3],
    })
}
pub fn candidates<const N: usize>() -> [Candidate; N] {
    core::array::from_fn(|i| Candidate {
        tid: 5 + i as i32,
        base_weight: 1. + ((i * 7) % 11) as f64,
        protected: false,
    })
}
