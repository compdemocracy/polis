use crate::fit::{Fit, MAX_ROWS};
use anyhow::{Result, ensure};
use polis_learning_draw::{Expected, Snapshot, Variant};
use sha2::{Digest, Sha256};

/// Encode PLSDRW02. Only comment rows with observed votes are represented.
/// Flags = shadow only. No calibration coefficients are inferred from the
/// fit sample. The reader uses the raw residual predictor for both tasks.
/// The output digest is computed after packing and is not part of the header.
pub fn encode(fit: &Fit, id: &Expected) -> Result<Vec<u8>> {
    encode_calibrated(fit, id, [None, None])
}

/// Optional corrections from strictly earlier votes and held-out respondents.
/// Missing coefficients retain the raw predictor for just that task.
pub fn encode_calibrated(fit: &Fit, id: &Expected, coef: [Option<[f64; 5]>; 2]) -> Result<Vec<u8>> {
    ensure!(
        id.variant == Variant::Votes && (1..=MAX_ROWS).contains(&fit.rows.len()),
        "factor_shape"
    );
    let mut out = Vec::with_capacity(340 + 148 * fit.rows.len());
    out.extend_from_slice(b"PLSDRW02");
    let flags = 4 | u8::from(coef[0].is_some()) | (u8::from(coef[1].is_some()) << 1);
    out.extend([8, 5, Variant::Votes as u8, flags]);
    out.extend(id.zid.to_be_bytes());
    out.extend(id.tick.to_be_bytes());
    out.extend(id.last_vote_ms.to_be_bytes());
    out.extend(id.chain);
    out.extend(id.capture);
    out.extend(id.code);
    out.extend((fit.rows.len() as u32).to_be_bytes());
    for task in coef {
        for x in task.unwrap_or([0.; 5]) {
            out.extend(x.to_be_bytes());
        }
    }
    for tid in fit.probes {
        let Ok(i) = fit.rows.binary_search_by_key(&tid, |row| row.tid) else {
            anyhow::bail!("factor_probe")
        };
        out.extend((i as u32).to_be_bytes());
    }
    for row in &fit.rows {
        out.extend(row.tid.to_be_bytes());
        for number in row
            .rates
            .into_iter()
            .chain(row.vectors.into_iter().flatten())
        {
            out.extend(number.to_be_bytes());
        }
    }
    let bound = Expected {
        output_sha256: Sha256::digest(&out).into(),
        ..*id
    };
    // Test the wire form at its own cutoff. A consumer must check actual age.
    ensure!(
        Snapshot::load(&out, bound, id.last_vote_ms).is_some(),
        "factor_readback"
    );
    Ok(out)
}
