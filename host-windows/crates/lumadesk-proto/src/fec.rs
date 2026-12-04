//! GF(2^8) Cauchy Reed-Solomon erasure coding.
//! Primitive polynomial: 0x11D (x^8 + x^4 + x^3 + x^2 + 1), generator = 2.
//! Deterministic across Rust (Windows host) and Swift (iPadOS client).

use anyhow::{anyhow, Result};

const GF_POLY: u16 = 0x11D;

struct GfTables {
    exp: [u8; 512],
    log: [u8; 256],
}

const fn build_gf_tables() -> GfTables {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= GF_POLY;
        }
        i += 1;
    }
    exp[510] = exp[0];
    exp[511] = exp[1];
    GfTables { exp, log }
}

static GF: GfTables = build_gf_tables();

#[inline]
pub fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        GF.exp[(GF.log[a as usize] as usize) + (GF.log[b as usize] as usize)]
    }
}

#[inline]
pub fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    if a == 0 {
        0
    } else {
        GF.exp[255 - (GF.log[a as usize] as usize)]
    }
}

/// Cauchy entry C[p][d] = inv(p XOR (m + d)), where 0 <= p < m, 0 <= d < k, k + m <= 255.
#[inline]
pub fn cauchy_coeff(m: usize, p: usize, d: usize) -> u8 {
    let denom = (p as u8) ^ ((m + d) as u8);
    gf_inv(denom)
}

#[inline]
fn xor_mul_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    if coeff == 1 {
        for (d, s) in dst.iter_mut().zip(src.iter()) {
            *d ^= *s;
        }
        return;
    }
    let log_c = GF.log[coeff as usize] as usize;
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        if s != 0 {
            *d ^= GF.exp[(GF.log[s as usize] as usize) + log_c];
        }
    }
}

/// Generates `parity_count` equal-length parity shards from `data_shards`.
pub fn encode_parity(data_shards: &[&[u8]], parity_count: usize) -> Result<Vec<Vec<u8>>> {
    let k = data_shards.len();
    if k == 0 || parity_count == 0 {
        return Ok(Vec::new());
    }
    if k + parity_count > 255 {
        return Err(anyhow!("RS FEC supports k + m <= 255, got {} + {}", k, parity_count));
    }
    let shard_len = data_shards[0].len();
    for s in data_shards {
        if s.len() != shard_len {
            return Err(anyhow!("all data shards must have identical length"));
        }
    }

    let mut parity = vec![vec![0u8; shard_len]; parity_count];
    for (p, parity_buf) in parity.iter_mut().enumerate() {
        for (d, data_buf) in data_shards.iter().enumerate() {
            let c = cauchy_coeff(parity_count, p, d);
            xor_mul_slice(parity_buf, data_buf, c);
        }
    }
    Ok(parity)
}

/// Recovers missing data shards in-place.
/// `shards` has length `k + m`: indices `0..k` are data shards, `k..k+m` are parity shards.
pub fn decode_missing_data(
    shards: &mut [Option<Vec<u8>>],
    k: usize,
    m: usize,
) -> Result<()> {
    if shards.len() != k + m {
        return Err(anyhow!("shards slice length {} != k+m ({})", shards.len(), k + m));
    }
    if k == 0 {
        return Ok(());
    }

    let mut missing_data = Vec::new();
    let mut present_data = Vec::new();
    let mut shard_len = None;

    for d in 0..k {
        if let Some(ref buf) = shards[d] {
            shard_len = Some(buf.len());
            present_data.push(d);
        } else {
            missing_data.push(d);
        }
    }

    if missing_data.is_empty() {
        return Ok(());
    }

    let mut present_parity = Vec::new();
    for p in 0..m {
        if let Some(ref buf) = shards[k + p] {
            shard_len = Some(buf.len());
            present_parity.push(p);
        }
    }

    let r = missing_data.len();
    if present_parity.len() < r {
        return Err(anyhow!(
            "insufficient shards to recover: missing {} data shards, only {} parity shards available",
            r,
            present_parity.len()
        ));
    }
    let shard_len = shard_len.ok_or_else(|| anyhow!("no shards present"))?;

    // Use the first r available parity shards.
    let used_parity = &present_parity[..r];

    // Step 1: Adjust parity shards by removing contributions from present data shards.
    let mut rhs = vec![vec![0u8; shard_len]; r];
    for (row, &p) in used_parity.iter().enumerate() {
        let p_buf = shards[k + p].as_ref().unwrap();
        rhs[row].copy_from_slice(p_buf);
        for &d in &present_data {
            let d_buf = shards[d].as_ref().unwrap();
            let c = cauchy_coeff(m, p, d);
            xor_mul_slice(&mut rhs[row], d_buf, c);
        }
    }

    // Step 2: Build the r x r Cauchy submatrix B[row][col] = C[used_parity[row]][missing_data[col]]
    // and invert it using Gauss-Jordan elimination over GF(256).
    let mut mat = vec![vec![0u8; r]; r];
    let mut inv = vec![vec![0u8; r]; r];
    for row in 0..r {
        inv[row][row] = 1;
        for col in 0..r {
            mat[row][col] = cauchy_coeff(m, used_parity[row], missing_data[col]);
        }
    }

    for col in 0..r {
        // Find non-zero pivot
        let pivot_row = (col..r)
            .find(|&row| mat[row][col] != 0)
            .ok_or_else(|| anyhow!("singular FEC matrix"))?;
        if pivot_row != col {
            mat.swap(col, pivot_row);
            inv.swap(col, pivot_row);
        }

        let inv_pivot = gf_inv(mat[col][col]);
        if inv_pivot != 1 {
            for j in 0..r {
                mat[col][j] = gf_mul(mat[col][j], inv_pivot);
                inv[col][j] = gf_mul(inv[col][j], inv_pivot);
            }
        }

        for row in 0..r {
            if row != col && mat[row][col] != 0 {
                let factor = mat[row][col];
                for j in 0..r {
                    mat[row][j] ^= gf_mul(factor, mat[col][j]);
                    inv[row][j] ^= gf_mul(factor, inv[col][j]);
                }
            }
        }
    }

    // Step 3: Multiply inv * rhs to reconstruct each missing data shard.
    for (idx, &d) in missing_data.iter().enumerate() {
        let mut recovered = vec![0u8; shard_len];
        for row in 0..r {
            let c = inv[idx][row];
            xor_mul_slice(&mut recovered, &rhs[row], c);
        }
        shards[d] = Some(recovered);
    }

    Ok(())
}

/// Computes recommended parity shard count for a frame with `k` data shards.
pub fn recommended_parity(k: usize, is_keyframe: bool, loss_pct: f32) -> usize {
    if k == 0 || k > 245 {
        return 0;
    }
    let base_ratio = if is_keyframe {
        0.22
    } else if loss_pct > 3.0 {
        0.25
    } else if loss_pct > 0.5 {
        0.15
    } else {
        0.10
    };
    let m = ((k as f32 * base_ratio).ceil() as usize).clamp(1, 24);
    m.min(255 - k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rs_fec_recovers_arbitrary_erasures() {
        let k = 12;
        let m = 4;
        let shard_len = 1180;
        let orig: Vec<Vec<u8>> = (0..k)
            .map(|i| (0..shard_len).map(|j| ((i * 37 + j * 13 + 7) & 0xFF) as u8).collect())
            .collect();
        let refs: Vec<&[u8]> = orig.iter().map(|v| v.as_slice()).collect();
        let parity = encode_parity(&refs, m).unwrap();

        let mut shards: Vec<Option<Vec<u8>>> = orig.iter().cloned().map(Some).collect();
        shards.extend(parity.into_iter().map(Some));

        // Drop 4 data shards (maximum recoverable)
        shards[0] = None;
        shards[3] = None;
        shards[7] = None;
        shards[11] = None;

        decode_missing_data(&mut shards, k, m).unwrap();

        for d in 0..k {
            assert_eq!(shards[d].as_ref().unwrap(), &orig[d], "mismatch on shard {d}");
        }
    }

    #[test]
    fn rs_fec_recovers_mixed_data_and_parity_loss() {
        let k = 20;
        let m = 5;
        let shard_len = 512;
        let orig: Vec<Vec<u8>> = (0..k)
            .map(|i| (0..shard_len).map(|j| ((i * 71 + j * 3) & 0xFF) as u8).collect())
            .collect();
        let refs: Vec<&[u8]> = orig.iter().map(|v| v.as_slice()).collect();
        let parity = encode_parity(&refs, m).unwrap();

        let mut shards: Vec<Option<Vec<u8>>> = orig.iter().cloned().map(Some).collect();
        shards.extend(parity.into_iter().map(Some));

        // Lose 3 data shards AND 2 parity shards (still recoverable!)
        shards[1] = None;
        shards[9] = None;
        shards[18] = None;
        shards[k + 0] = None;
        shards[k + 3] = None;

        decode_missing_data(&mut shards, k, m).unwrap();
        for d in 0..k {
            assert_eq!(shards[d].as_ref().unwrap(), &orig[d]);
        }
    }
}
