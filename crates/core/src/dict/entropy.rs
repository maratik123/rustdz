//! Entropy tables for a trained dictionary: `write_entropy_tables` and
//! the `zdict_flat_lit` fallback distribution.

use super::state::invalid_dictionary;
use super::stats::{MAX_LL, MAX_ML, MAX_OFFCODE, TrainingStats};
use crate::common::RepHistory;
use crate::compress::fse::{normalize_count, write_ncount_body};
use crate::compress::huffman::{build_table, write_header};
use crate::error::Error;
use crate::workspace::EntropyScratch;

// --- Entropy tables (Phase 4.1.3.2) ---

// C `zdict.c`: HBUFFSIZE — the bound for the header buffer (entropy tables + rep values).
pub(crate) const HEADER_MAX_SIZE: usize = 256;
// C `OffFSELog` / `MLFSELog` / `LLFSELog`.
const OFFLOG_INIT: u8 = 8;
const MLLOG_INIT: u8 = 9;
const LLLOG_INIT: u8 = 9;

/// Writes the entropy tables (Huffman literals + FSE offcode/matchLength/litLength +
/// 12-byte repStartValue) into `out`, mirroring C `ZDICT_analyzeEntropy`.
///
/// `offcode_max` is the truncated offcode range (highbit32(dictBufferSize + 128KB)).
/// Returns the number of bytes written.
pub(crate) fn write_entropy_tables(
    stats: &TrainingStats,
    offcode_max: u8,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
    if usize::from(offcode_max) > MAX_OFFCODE {
        return Err(invalid_dictionary());
    }

    // --- Huffman literals (C: HUF_buildCTable_wksp + flatLit fallback) ---
    let mut count_lit = stats.count_lit;
    let mut table = build_table(&count_lit, 11)?;
    if table.max_bits() == 8 {
        // Not compressible — replace distribution with the fake mostly-flat one.
        count_lit = zdict_flat_lit();
        table = build_table(&count_lit, 11)?;
    }

    // --- FSE normalize ×3 (C: FSE_normalizeCount, useLowProbCount=1) ---
    let offcode_max = usize::from(offcode_max);
    let off_total: u32 = stats.offcode_count[..=offcode_max].iter().sum();
    let mut off_norm = vec![0i16; offcode_max + 1];
    normalize_count(
        &mut off_norm,
        &stats.offcode_count,
        offcode_max,
        off_total,
        OFFLOG_INIT,
        true,
    )?;
    let ml_total: u32 = stats.match_length_count.iter().sum();
    let mut ml_norm = vec![0i16; stats.match_length_count.len()];
    normalize_count(
        &mut ml_norm,
        &stats.match_length_count,
        MAX_ML,
        ml_total,
        MLLOG_INIT,
        true,
    )?;
    let ll_total: u32 = stats.lit_length_count.iter().sum();
    let mut ll_norm = vec![0i16; stats.lit_length_count.len()];
    normalize_count(
        &mut ll_norm,
        &stats.lit_length_count,
        MAX_LL,
        ll_total,
        LLLOG_INIT,
        true,
    )?;

    // --- Write (C: HUF_writeCTable_wksp + FSE_writeNCount ×3) ---
    let mut bytes = Vec::new();
    let mut entropy = EntropyScratch::default();
    write_header(&table, HEADER_MAX_SIZE, &mut entropy)?;
    bytes.extend_from_slice(&entropy.huf_header_buf);

    // Entries beyond offcode_max are absent from the normalized table (writeNCount
    // writes the full OFFCODE_MAX range, mirroring C's FSE_writeNCount).
    let mut off_write = vec![0i16; MAX_OFFCODE + 1];
    off_write[..=offcode_max].copy_from_slice(&off_norm);
    let mut off_bytes = Vec::new();
    write_ncount_body(&mut off_bytes, &off_write, MAX_OFFCODE, OFFLOG_INIT)?;
    bytes.extend_from_slice(&off_bytes);

    let mut ml_bytes = Vec::new();
    write_ncount_body(&mut ml_bytes, &ml_norm, MAX_ML, MLLOG_INIT)?;
    bytes.extend_from_slice(&ml_bytes);

    let mut ll_bytes = Vec::new();
    write_ncount_body(&mut ll_bytes, &ll_norm, MAX_LL, LLLOG_INIT)?;
    bytes.extend_from_slice(&ll_bytes);

    // --- Rep offsets: 12-byte repStartValue (C: repStartValue[0,1,2] = 1,4,8) ---
    for v in RepHistory::new().arr {
        bytes.extend_from_slice(&v.to_le_bytes());
    }

    if bytes.len() > HEADER_MAX_SIZE {
        return Err(invalid_dictionary());
    }
    out.clear();
    out.extend_from_slice(&bytes);
    Ok(bytes.len())
}

/// Fake CC table distribution per C `ZDICT_flatLit`: [4, 2...2], with 253/254 = 1.
const fn zdict_flat_lit() -> [u32; 256] {
    let mut count_lit = [2u32; 256];
    count_lit[0] = 4;
    count_lit[253] = 1;
    count_lit[254] = 1;
    count_lit
}
