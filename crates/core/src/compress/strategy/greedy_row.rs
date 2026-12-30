//! Row-based greedy matchfinder — faithful port of the C reference
//! `ZSTD_RowFindBestMatch` + `ZSTD_row_update_internal`/`ZSTD_row_update`
//! (`search_rowHash`) driven by `ZSTD_compressBlock_lazy_generic` (depth 0,
//! noDict) in `zstd_lazy.c`.
//!
//! Positions are absolute (`start`/`end` are frame indices); the hash/tag
//! tables live at absolute offsets relative to `base = 0`. The caller owns
//! the `hash_table` (persisted per job; resized only when empty) and the
//! `next_to_update`/`rep` write-back. Prefix seeding mirrors C
//! `ZSTD_loadDictionaryContent`'s row path (`ZSTD_row_update`, useCache=0).
//!
//! Tables persist per job: `hash_table` is caller-owned (resized only when
//! empty); the tag table and hash cache are caller-owned and persist per job
//! (mirrors C `matchState`).

use super::common::{
    K_LAZY_SKIPPING_STEP, K_SEARCH_STRENGTH, backtrack_offset_match, drain_repcodes, emit_sequence,
    repcode_first_match, write_back,
};
use super::row::{RowSegmentInput, init_row_segment};
use crate::compress::sequences::CompressSeq;
use crate::error::Error;

pub(crate) const REPCODE1_TO_OFFBASE: u32 = 1;

// ---- entry ----------

/// Row-greedy sequences — mirrors column `greedy_sequences` (absolute positions,
/// prefix seeding, wrapper-owned `rep`/`next_to_update` write-back).
/// Runs the row greedy matchfinder on `frame[start..end]`. The segment inputs
/// are grouped in `RowSegmentInput`; the out-parameters (literals, sequences)
/// are passed by reference.
pub(crate) fn greedy_row_sequences(
    input: RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let init = init_row_segment(input)?;
    let frame = init.frame;
    let rep = init.rep;
    let next_to_update = init.next_to_update;
    let hash_salt = init.hash_salt;
    let hash_salt_entropy = init.hash_salt_entropy;
    let iend = init.iend;
    let ilimit = init.ilimit;
    let mut anchor = init.anchor;
    let mut ip = init.ip;
    let mut offset = init.offset;
    let offset_saved1 = init.offset_saved1;
    let offset_saved2 = init.offset_saved2;
    let mut lazy_skipping = init.lazy_skipping;
    let mut state = init.state;

    while ip < ilimit {
        let mut start_ = ip + 1;
        let mut offbase = REPCODE1_TO_OFFBASE;

        // check repCode (noDict)
        let mut match_length = repcode_first_match(frame, ip, offset[0], iend);
        if match_length > 0 {
            anchor = emit_sequence(
                literals,
                sequences,
                frame,
                anchor,
                start_,
                REPCODE1_TO_OFFBASE,
                match_length,
            )?;
            ip = anchor;
            if lazy_skipping {
                lazy_skipping = false;
            }
            ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
            anchor = ip;
            continue;
        }

        // first search (depth 0)
        let (ml, offbase_found) = state.find_best_match(ip, iend, lazy_skipping)?;
        if ml > match_length {
            match_length = ml;
            start_ = ip;
            offbase = offbase_found;
        }

        if match_length < 4 {
            let step = ((ip - anchor) >> K_SEARCH_STRENGTH) + 1;
            ip += step;
            lazy_skipping = step > K_LAZY_SKIPPING_STEP;
            continue;
        }

        // catch up
        if offbase > REPCODE1_TO_OFFBASE {
            backtrack_offset_match(
                frame,
                anchor,
                &mut start_,
                offbase,
                &mut match_length,
                &mut offset,
            );
        }

        anchor = emit_sequence(
            literals,
            sequences,
            frame,
            anchor,
            start_,
            offbase,
            match_length,
        )?;
        ip = anchor;
        if lazy_skipping {
            // Refill the hash cache (C: ZSTD_row_fillHashCache).
            state.fill_hash_cache(
                state.next_to_update,
                u32::try_from(ilimit).map_err(|_| Error::InvalidBlock)?,
            );
            lazy_skipping = false;
        }

        // immediate repcode drain (noDict)
        ip = drain_repcodes(frame, ilimit, iend, ip, &mut offset, sequences)?;
        anchor = ip;
    }

    // Return the last literals size (pending run) — not stored in seqs.
    literals.extend_from_slice(&frame[anchor..iend]);

    write_back(
        rep,
        next_to_update,
        state.next_to_update as usize,
        offset,
        offset_saved1,
        offset_saved2,
    );
    // Carry the accumulated entropy (and the unchanged salt) to the next
    // segment/block of the job, mirroring C `matchState` persistence.
    *hash_salt = state.hash_salt;
    *hash_salt_entropy = state.hash_salt_entropy;
    Ok(())
}

#[cfg(test)]
mod greedy_row_unit_tests {
    use super::*;
    use crate::common::RepHistory;
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::compress::strategy::row::FIRST_HASH_SALT;
    use crate::parameters::Strategy;
    #[test]
    fn greedy_row_sequences_carries_entropy_across_segments() {
        // Entry-point write-back: a second segment sharing the job state
        // must start from the entropy accumulated by the first segment,
        // with the same salt (C advances the salt only on a CCtx reset).
        let frame: Vec<u8> = (0..512u32).map(|i| (i % 251) as u8).collect();
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = RepHistory::new();
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        greedy_row_sequences(
            RowSegmentInput {
                frame: &frame,
                start: 0,
                end: frame.len(),
                prefix_len: 0,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                tag_table: &mut tag_table,
                hash_cache: &mut hash_cache,
                hash_salt: &mut hash_salt,
                hash_salt_entropy: &mut hash_salt_entropy,
                dict_params: None,
                dict_hash_table: &mut Vec::new(),
                dict_tag_table: &mut Vec::new(),
            },
            &mut literals,
            &mut sequences,
        )
        .expect("greedy row should succeed");
        assert_eq!(hash_salt, FIRST_HASH_SALT);
        let first_entropy = hash_salt_entropy;
        assert_ne!(first_entropy, 0);
        literals.clear();
        sequences.clear();
        greedy_row_sequences(
            RowSegmentInput {
                frame: &frame,
                start: 256,
                end: frame.len(),
                prefix_len: 0,
                rep: &mut rep,
                next_to_update: &mut next_to_update,
                params: &params,
                hash_table: &mut hash_table,
                tag_table: &mut tag_table,
                hash_cache: &mut hash_cache,
                hash_salt: &mut hash_salt,
                hash_salt_entropy: &mut hash_salt_entropy,
                dict_params: None,
                dict_hash_table: &mut Vec::new(),
                dict_tag_table: &mut Vec::new(),
            },
            &mut literals,
            &mut sequences,
        )
        .expect("greedy row should succeed");
        assert_eq!(hash_salt, FIRST_HASH_SALT);
        assert!(hash_salt_entropy >= first_entropy);
    }
}
