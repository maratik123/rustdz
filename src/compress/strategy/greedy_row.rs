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

use super::common::row_layout;
use crate::common::{RepStartType, read_le32};
use crate::common::{count_match, offset_to_offbase, read_ne32};
use crate::compress::match_common::{
    OFFSET_BASE_CANDIDATE, drain_repcodes, emit_sequence, repcode_first_match,
};
use crate::compress::params::MinMatch;
use crate::compress::params::MinMatch::{MinMatch4, MinMatch6};
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::greedy::{backtrack_offset_match, write_back};
use crate::error::Error;

pub(crate) const HASH_READ_SIZE: usize = 8;
pub(crate) const ROW_HASH_CACHE_SIZE: usize = 8;
pub(crate) const ROW_HASH_TAG_BITS: u8 = 8;
pub(crate) const ROW_HASH_CACHE_MASK: usize = ROW_HASH_CACHE_SIZE - 1;
pub(crate) const K_SEARCH_STRENGTH: usize = 8;
pub(crate) const K_LAZY_SKIPPING_STEP: usize = 8;
pub(crate) const K_SKIP_THRESHOLD: usize = 384;
pub(crate) const K_MAX_START_POSITIONS_TO_UPDATE: usize = 96;
pub(crate) const K_MAX_END_POSITIONS_TO_UPDATE: usize = 32;
pub(crate) const REPCODE1_TO_OFFBASE: u32 = 1;

// ---- hash salt (C ZSTD_bitmix / ZSTD_advanceHashSalt) ----------

/// `ZSTD_bitmix` (`zstd_compress.c:2021-2027`).
pub(crate) const fn bitmix(val: u64, len: u64) -> u64 {
    let mut val = val ^ val.rotate_right(49) ^ val.rotate_right(24);
    val = val.wrapping_mul(0x9FB2_1C65_1E98_DF25);
    val ^= (val >> 35).wrapping_add(len);
    val = val.wrapping_mul(0x9FB2_1C65_1E98_DF25);
    val ^ (val >> 28)
}

/// `ZSTD_advanceHashSalt` (`zstd_compress.c:2030-2031`): mixes the current
/// salt and the accumulated search entropy into the next salt.
pub(crate) const fn advance_hash_salt(hash_salt: u64, hash_salt_entropy: u32) -> u64 {
    bitmix(hash_salt, 8) ^ bitmix(hash_salt_entropy as u64, 4)
}

/// First salt for a fresh `CCtx`: the `CCtx` struct starts zeroed, and the
/// `CCtx` reset advances it once (`zstd_compress.c:2087-2089`). A `CDict`
/// reset instead sets `hashSalt = 0` (`:2094`); this path has no `CDict`
/// row seeding, so the `CCtx` salt is used here.
pub(crate) const FIRST_HASH_SALT: u64 = advance_hash_salt(0, 0);

// ---- salted hash (C ZSTD_hashPtrSalted, mls ∈ 4..6) ----------

pub(crate) fn hash_ptr_salted(
    data: &[u8],
    pos: usize,
    h_bits: u8,
    mls: MinMatch,
    salt: u64,
) -> u32 {
    let bits = u32::from(h_bits).min(32);
    let value: u64 = match mls {
        MinMatch4 => {
            let u = read_le32(data, pos);
            u64::from(
                (u.wrapping_mul(2_654_435_761) ^ u32::try_from(salt).unwrap_or(u32::MAX))
                    >> (32 - bits),
            )
        }
        MinMatch::MinMatch5 => {
            let u = crate::common::read_le64(data, pos);
            let v = (u << (64 - 40)).wrapping_mul(889_523_592_379) ^ salt;
            (v >> (64 - bits)) & 0xFFFF_FFFF
        }
        MinMatch6 => {
            let u = crate::common::read_le64(data, pos);
            let v = (u << (64 - 48)).wrapping_mul(227_718_039_650_203) ^ salt;
            (v >> (64 - bits)) & 0xFFFF_FFFF
        }
        _ => {
            let u = crate::common::read_le64(data, pos);
            let v = u.wrapping_mul(0xCF1B_BCDC_B7A5_6463) ^ salt;
            (v >> (64 - bits)) & 0xFFFF_FFFF
        }
    };
    u32::try_from(value).unwrap_or(0)
}

// ---- SWAR getMatchMask ----------

pub(crate) const fn rotate_right_u16(value: u16, count: usize) -> u16 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    value.rotate_right((count & 0x0F) as u32)
}

pub(crate) const fn rotate_right_u32(value: u32, count: usize) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    value.rotate_right((count & 0x1F) as u32)
}

pub(crate) const fn rotate_right_u64(value: u64, count: usize) -> u64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    value.rotate_right((count & 0x3F) as u32)
}

/// `ZSTD_row_getMatchMask` (SWAR / little-endian path, group width 1).
pub(crate) fn row_get_match_mask(
    tag_row: &[u8],
    tag: u8,
    head_grouped: usize,
    row_entries: usize,
) -> u64 {
    let chunk_size = 8usize;
    let shift_amount = chunk_size * 8 - chunk_size;
    let x_ff = u64::MAX;
    let x_01 = x_ff / 0xFF;
    let x_80 = x_01 << 7;
    let splat_char = u64::from(tag) * x_01;
    let extract_magic = (x_ff / 0x7F) >> chunk_size;
    let mut matches: u64 = 0;
    let mut i = row_entries - chunk_size;
    loop {
        let chunk = u64::from_le_bytes(tag_row[i..i + chunk_size].try_into().unwrap_or([0u8; 8]));
        let mut chunk = chunk ^ splat_char;
        chunk = ((chunk | x_80).wrapping_sub(x_01) | chunk) & x_80;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "row positions/tags are bounded by the fixed table dimensions"
        )]
        {
            matches = matches.wrapping_shl(chunk_size as u32);
        }
        matches |= (chunk.wrapping_mul(extract_magic)) >> shift_amount;
        if i == 0 {
            break;
        }
        i -= chunk_size;
    }
    matches = !matches;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    match row_entries {
        16 => u64::from(rotate_right_u16(matches as u16, head_grouped)),
        32 => u64::from(rotate_right_u32(matches as u32, head_grouped)),
        _ => rotate_right_u64(matches, head_grouped),
    }
}

// ---- circular head ----------

/// `ZSTD_row_nextIndex` — returns the next circular row position (index 0 is
/// skipped, mirroring C).
pub(crate) const fn row_next_index(tag_row: &mut [u8], row_mask: usize) -> usize {
    let mut next = (tag_row[0] as usize).wrapping_sub(1) & row_mask;
    if next == 0 {
        next = row_mask;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    {
        tag_row[0] = next as u8;
    }
    next
}

// ---- row-match context (tables + layout + search state) ----

/// Shared tables/layout/search state for the row-based matchfinders, mirroring
/// the C row match state. Owns the borrowed tables and current insert cursor.
pub(crate) struct RowCtx<'a> {
    pub data: &'a [u8],
    pub hash_table: &'a mut Vec<u32>,
    pub tag_table: &'a mut [u8],
    pub hash_cache: &'a mut [u32; ROW_HASH_CACHE_SIZE],
    pub mls: MinMatch,
    pub search_log: u8,
    pub window_log: u8,
    pub row_log: u8,
    pub row_hash_log_plus: u8,
    pub row_mask: usize,
    pub next_to_update: usize,
    pub hash_salt: u64,
    pub hash_salt_entropy: u32,
}

impl RowCtx<'_> {
    pub(crate) fn compute_hash(&self, pos: usize) -> u32 {
        hash_ptr_salted(
            self.data,
            pos,
            self.row_hash_log_plus,
            self.mls,
            self.hash_salt,
        )
    }

    /// `ZSTD_row_fillHashCache` — fills `hash_cache` positions [`idx`, `lim`).
    pub(crate) fn fill_hash_cache(&mut self, idx: usize, i_limit: usize) {
        let max_elems = if idx > i_limit { 0 } else { i_limit - idx + 1 };
        let lim = idx + max_elems.min(ROW_HASH_CACHE_SIZE);
        let mut i = idx;
        while i < lim {
            self.hash_cache[i & ROW_HASH_CACHE_MASK] = self.compute_hash(i);
            i += 1;
        }
    }

    /// `ZSTD_row_nextCachedHash` — returns the hash for position `idx`, replacing
    /// the cached entry with the hash for `idx + 8`.
    pub(crate) fn cached_hash(&mut self, idx: usize) -> u32 {
        let new_hash = hash_ptr_salted(
            self.data,
            idx + ROW_HASH_CACHE_SIZE,
            self.row_hash_log_plus,
            self.mls,
            self.hash_salt,
        );
        let hash = self.hash_cache[idx & ROW_HASH_CACHE_MASK];
        self.hash_cache[idx & ROW_HASH_CACHE_MASK] = new_hash;
        hash
    }

    /// `ZSTD_row_update_internalImpl` — inserts [`idx`, `target`).
    pub(crate) fn row_update_impl(&mut self, idx: usize, target: usize, use_cache: bool) {
        let mut i = idx;
        while i < target {
            let hash = if use_cache {
                self.cached_hash(i)
            } else {
                self.compute_hash(i)
            };
            let rel_row = ((hash >> ROW_HASH_TAG_BITS) as usize) << self.row_log as usize;
            let idx_i = i;
            let rel_row_pos = rel_row;
            row_insert(
                self.hash_table,
                self.tag_table,
                hash,
                rel_row_pos,
                idx_i,
                self.row_mask,
            );
            i += 1;
        }
    }

    /// `ZSTD_row_update_internal` — inserts [`next_to_update`, `target`).
    pub(crate) fn row_update_internal(&mut self, target: usize, use_cache: bool) {
        let mut idx = self.next_to_update;
        if use_cache && target - idx > K_SKIP_THRESHOLD {
            let bound = idx + K_MAX_START_POSITIONS_TO_UPDATE;
            self.row_update_impl(idx, bound, use_cache);
            idx = target - K_MAX_END_POSITIONS_TO_UPDATE;
            self.fill_hash_cache(idx, target + 1);
        }
        self.row_update_impl(idx, target, use_cache);
        self.next_to_update = target;
    }

    /// `ZSTD_RowFindBestMatch` (noDict, SWAR row path). Returns `(ml, offbase)`;
    /// `offbase == u32::MAX` when nothing improved the baseline.
    pub(crate) fn find_best_match(
        &mut self,
        ip: usize,
        i_limit: usize,
        lazy_skipping: bool,
    ) -> (usize, u32) {
        let row_entries = 1usize << self.row_log;
        let row_mask = row_entries - 1;
        let capped_search_log = self.search_log.min(self.row_log);
        let mut nb_attempts = 1usize << capped_search_log;
        let curr = ip;
        let max_distance = 1usize << self.window_log;
        let low_limit = curr.saturating_sub(max_distance);
        let mut ml = 3usize; // 4 - 1
        let mut offbase_found = OFFSET_BASE_CANDIDATE;

        let hash;
        if lazy_skipping {
            hash = self.compute_hash(ip);
            self.next_to_update = curr;
        } else {
            self.row_update_internal(curr, true);
            hash = self.cached_hash(curr);
        }
        // C (zstd_lazy.c:1259): collect entropy for the next salt advance.
        self.hash_salt_entropy = self.hash_salt_entropy.wrapping_add(hash);

        let rel_row = ((hash >> ROW_HASH_TAG_BITS) as usize) << self.row_log as usize;
        let tag = (hash & 0xFF) as u8;
        let row = &mut self.hash_table[rel_row..rel_row + row_entries];
        let tag_row = &mut self.tag_table[rel_row..rel_row + row_entries];
        let head_grouped = tag_row[0] as usize & row_mask; // SWAR group width = 1
        let mut matches = row_get_match_mask(tag_row, tag, head_grouped, row_entries);

        let mut num_matches = 0usize;
        let mut match_buffer: [u32; 64] = [0; 64];
        while matches > 0 && nb_attempts > 0 {
            let match_pos = (head_grouped + matches.trailing_zeros() as usize) & row_mask;
            let match_index = row[match_pos] as usize;
            if match_pos == 0 {
                matches &= matches - 1;
                continue;
            }
            if match_index < low_limit {
                break;
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "row positions/tags are bounded by the fixed table dimensions"
            )]
            {
                match_buffer[num_matches] = match_index as u32;
            }
            num_matches += 1;
            nb_attempts -= 1;
            matches &= matches - 1;
        }

        // Speed opt: insert the current position.
        {
            let pos = row_next_index(tag_row, row_mask);
            tag_row[pos] = tag;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "row positions/tags are bounded by the fixed table dimensions"
            )]
            {
                row[pos] = self.next_to_update as u32;
            }
            self.next_to_update += 1;
        }

        let mut curr_match = 0usize;
        while curr_match < num_matches {
            let match_index = match_buffer[curr_match] as usize;
            let current_ml = if match_index + ml - 3 < self.data.len()
                && ip + ml - 3 < self.data.len()
                && read_ne32(self.data, match_index + ml - 3) == read_ne32(self.data, ip + ml - 3)
            {
                count_match(self.data, ip, match_index, i_limit)
            } else {
                0usize
            };
            if current_ml > ml {
                ml = current_ml;
                offbase_found = offset_to_offbase(u32::try_from(curr - match_index).unwrap_or(0));
                if ip + current_ml == i_limit {
                    break; // best possible, avoids read overflow
                }
            }
            curr_match += 1;
        }

        (ml, offbase_found)
    }
}

// ---- init: shared per-segment setup (prefix seeding + clamp + cache fill) ----

/// Initialized row-matchfinder state + loop locals, mirroring the C loadDictionaryContent
/// sequence. Constructed from the shared `RowSegmentInput`.
pub(crate) struct RowInit<'a> {
    pub frame: &'a [u8],
    pub rep: &'a mut RepStartType,
    pub next_to_update: &'a mut usize,
    pub hash_salt: &'a mut u64,
    pub hash_salt_entropy: &'a mut u32,
    pub iend: usize,
    pub ilimit: usize,
    pub anchor: usize,
    pub ip: usize,
    pub offset: [u32; 2],
    pub offset_saved1: u32,
    pub offset_saved2: u32,
    pub lazy_skipping: bool,
    pub state: RowCtx<'a>,
}

/// Shared row-matchfinder init: prefix seeding, noDict ip fixup, offset clamp,
/// initial hash-cache fill. The tables are caller-owned (persisted per job),
/// and the salt/entropy are the caller's job-level state: the salt is
/// carried unchanged (C advances it only on a `CCtx` reset) and the entropy
/// accumulated by previous segments is carried forward.
pub(crate) fn init_row_segment(input: super::RowSegmentInput<'_>) -> RowInit<'_> {
    let super::RowSegmentInput {
        frame,
        start,
        end,
        prefix_len,
        rep,
        next_to_update,
        params,
        hash_table,
        tag_table,
        hash_cache,
        hash_salt,
        hash_salt_entropy,
    } = input;
    let mls = params.min_match.clamp(MinMatch4, MinMatch6);
    let window_size = 1usize << params.window_log.get();
    let iend = end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE + ROW_HASH_CACHE_SIZE);
    let layout = row_layout(params);
    let row_log = layout.log;
    let row_hash_log_plus = layout.hash_log_plus;

    // Prefix seeding, once per job: mirrors C loadDictionaryContent's row
    // path (memset tagTable + ZSTD_row_update(fi_end)), useCache=0.
    // Tables persist across blocks (mirrors C `matchState`); only the
    // first-time (was_empty) allocation resizes them zeroed.
    let was_empty = hash_table.is_empty();
    if was_empty {
        hash_table.resize(1usize << layout.hash_log, 0);
    }
    if tag_table.is_empty() {
        tag_table.resize(1usize << layout.hash_log, 0);
    }

    let mut state = RowCtx {
        data: frame,
        hash_table: &mut *hash_table,
        tag_table: &mut tag_table[..],
        hash_cache: &mut *hash_cache,
        mls,
        search_log: 0,
        window_log: 0,
        row_log,
        row_hash_log_plus,
        row_mask: layout.mask,
        next_to_update: 0,
        hash_salt: *hash_salt,
        hash_salt_entropy: *hash_salt_entropy,
    };
    if was_empty && prefix_len > 0 {
        let fi_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        state.row_update_impl(0, fi_end, false);
        *next_to_update = prefix_len;
    }
    state.search_log = params.search_log.get();
    state.window_log = params.window_log.get();
    state.next_to_update = *next_to_update;

    // Initial noDict fixup (before the match loop). Mirrors C
    // `ip = istart + (dictAndPrefixLength == 0)`.
    let ip = if start == prefix_len {
        start + 1
    } else {
        start
    };
    let mut offset = [rep[0], rep[1]];

    // C init clamp (noDict): save pre-clamp offsets that fall outside the
    // window, then null them out.
    let mut offset_saved1 = 0u32;
    let mut offset_saved2 = 0u32;
    let window_low = ip.saturating_sub(window_size);
    let max_rep = ip - window_low;
    if offset[1] as usize > max_rep {
        offset_saved2 = offset[1];
        offset[1] = 0;
    }
    if offset[0] as usize > max_rep {
        offset_saved1 = offset[0];
        offset[0] = 0;
    }

    let anchor = start;
    let lazy_skipping = false;

    // Initial hash-cache fill (C: ZSTD_row_fillHashCache before the loop).
    state.fill_hash_cache(state.next_to_update, ilimit);

    RowInit {
        frame,
        rep,
        next_to_update,
        hash_salt,
        hash_salt_entropy,
        iend,
        ilimit,
        anchor,
        ip,
        offset,
        offset_saved1,
        offset_saved2,
        lazy_skipping,
        state,
    }
}

// ---- table insert ----------

pub(crate) fn row_insert(
    hash_table: &mut [u32],
    tag_table: &mut [u8],
    hash: u32,
    rel_row: usize,
    idx: usize,
    row_mask: usize,
) {
    let tag_row = &mut tag_table[rel_row..rel_row + (row_mask + 1)];
    let pos = row_next_index(tag_row, row_mask);
    tag_row[pos] = (hash & 0xFF) as u8;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "row positions/tags are bounded by the fixed table dimensions"
    )]
    {
        hash_table[rel_row + pos] = idx as u32;
    }
}

// ---- entry ----------

/// Row-greedy sequences — mirrors column `greedy_sequences` (absolute positions,
/// prefix seeding, wrapper-owned `rep`/`next_to_update` write-back).
/// Runs the row greedy matchfinder on `frame[start..end]`. The segment inputs
/// are grouped in `RowSegmentInput`; the out-parameters (literals, sequences)
/// are passed by reference.
pub(crate) fn greedy_row_sequences(
    input: super::RowSegmentInput<'_>,
    literals: &mut Vec<u8>,
    sequences: &mut Vec<CompressSeq>,
) -> Result<(), Error> {
    let init = init_row_segment(input);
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
        let (ml, offbase_found) = state.find_best_match(ip, iend, lazy_skipping);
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
            state.fill_hash_cache(state.next_to_update, ilimit);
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
        state.next_to_update,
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
    use crate::compress::params::CParams;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::parameters::Strategy;

    #[test]
    fn row_next_index_skips_zero() {
        let mut tag_row = [0u8; 8];
        tag_row[0] = 1;
        assert_eq!(row_next_index(&mut tag_row, 7), 7);
        tag_row[0] = 2;
        assert_eq!(row_next_index(&mut tag_row, 7), 1);
    }

    #[test]
    fn salted_hash_matches_c_reference_formula() {
        let data = [0u8; 16];
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mls = params.min_match.clamp(MinMatch4, MinMatch6);
        let h = hash_ptr_salted(&data, 0, 18, mls, 0u64);
        assert_eq!(h, 0u32);
    }

    #[test]
    fn advance_hash_salt_first_salt_is_c_constant() {
        // Fresh CCtx: hashSalt/hashSaltEntropy start at 0, then
        // ZSTD_advanceHashSalt (zstd_compress.c:2030-2031) gives the first salt.
        assert_eq!(bitmix(0, 8), 0xfd90_e327_2dc8_cba7);
        assert_eq!(bitmix(0, 4), 0x7ec8_7193_96e4_65d3);
        assert_eq!(advance_hash_salt(0, 0), 0x8358_92b4_bb2c_ae74);
        assert_eq!(advance_hash_salt(0, 0), FIRST_HASH_SALT);
        assert_ne!(advance_hash_salt(0, 1), advance_hash_salt(0, 0));
    }

    #[test]
    fn init_row_segment_uses_first_salt_not_zero() {
        let frame = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = [1u32, 4, 8];
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        let init = init_row_segment(crate::compress::strategy::RowSegmentInput {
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
        });
        assert_eq!(init.state.hash_salt, FIRST_HASH_SALT);
        assert_ne!(init.state.hash_salt, 0);
        assert_eq!(init.state.hash_salt_entropy, 0);
        // The salted hash for the first position must differ from the
        // salt-0 hash (the salt actually feeds the bucketing).
        let salted = init.state.compute_hash(0);
        let zero = hash_ptr_salted(&frame, 0, init.state.row_hash_log_plus, init.state.mls, 0);
        assert_ne!(salted, zero);
        assert_eq!(
            salted,
            hash_ptr_salted(
                &frame,
                0,
                init.state.row_hash_log_plus,
                init.state.mls,
                FIRST_HASH_SALT
            )
        );
    }

    #[test]
    fn init_row_segment_prefix_seeding_uses_job_salt_not_zero() {
        // Prefix seeding (the only Rust row path that runs with a dictionary
        // prefix, via the LDM `row_arm`) seeds the merged window with the
        // job's `hash_salt`, not the C `CDict` `hashSalt = 0`: Rust has no
        // CDict table-copy / `dictMatchState` path, so a prepared/raw
        // dictionary is only a `dict_prefix` window on the `CCtx` salt.
        let frame: Vec<u8> = (0..256u32).map(|i| (i % 251) as u8).collect();
        let prefix_len = 128usize;
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = [1u32, 4, 8];
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        let init = init_row_segment(crate::compress::strategy::RowSegmentInput {
            frame: &frame,
            start: prefix_len,
            end: frame.len(),
            prefix_len,
            rep: &mut rep,
            next_to_update: &mut next_to_update,
            params: &params,
            hash_table: &mut hash_table,
            tag_table: &mut tag_table,
            hash_cache: &mut hash_cache,
            hash_salt: &mut hash_salt,
            hash_salt_entropy: &mut hash_salt_entropy,
        });
        assert_eq!(init.state.hash_salt, FIRST_HASH_SALT);
        assert_ne!(init.state.hash_salt, 0);
        assert_eq!(*init.next_to_update, prefix_len);
        assert_eq!(
            init.state.compute_hash(0),
            hash_ptr_salted(
                &frame,
                0,
                init.state.row_hash_log_plus,
                init.state.mls,
                FIRST_HASH_SALT
            )
        );
        assert_ne!(
            init.state.compute_hash(0),
            hash_ptr_salted(&frame, 0, init.state.row_hash_log_plus, init.state.mls, 0)
        );
    }

    #[test]
    fn init_row_segment_carries_salt_and_entropy_across_segments() {
        // Two segments sharing one job state (mirrors C `matchState`):
        // the salt must stay constant and the entropy must be carried,
        // not reset to 0, for the second segment.
        let frame = [
            1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
        ];
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = [1u32, 4, 8];
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        // Write the accumulated state back, as the entry point does.
        let (carried_salt, carried_entropy, expected_entropy) = {
            let mut first = init_row_segment(crate::compress::strategy::RowSegmentInput {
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
            });
            assert_eq!(first.state.hash_salt, FIRST_HASH_SALT);
            assert_eq!(first.state.hash_salt_entropy, 0);
            let ip = first.ip;
            let expected_entropy = first.state.compute_hash(ip);
            assert_ne!(expected_entropy, 0);
            let _ = first.state.find_best_match(ip, first.iend, false);
            assert_eq!(first.state.hash_salt_entropy, expected_entropy);
            (
                first.state.hash_salt,
                first.state.hash_salt_entropy,
                expected_entropy,
            )
        };
        hash_salt = carried_salt;
        hash_salt_entropy = carried_entropy;
        let second = init_row_segment(crate::compress::strategy::RowSegmentInput {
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
        });
        // C advances the salt only on a CCtx reset, never per segment.
        assert_eq!(second.state.hash_salt, FIRST_HASH_SALT);
        // The entropy accumulated by the first segment must be carried,
        // not reset to 0.
        assert_eq!(second.state.hash_salt_entropy, expected_entropy);
    }

    #[test]
    fn greedy_row_sequences_carries_entropy_across_segments() {
        // Entry-point write-back: a second segment sharing the job state
        // must start from the entropy accumulated by the first segment,
        // with the same salt (C advances the salt only on a CCtx reset).
        let frame: Vec<u8> = (0..512u32).map(|i| (i % 251) as u8).collect();
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = [1u32, 4, 8];
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        let mut literals = Vec::new();
        let mut sequences = Vec::new();
        greedy_row_sequences(
            crate::compress::strategy::RowSegmentInput {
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
            crate::compress::strategy::RowSegmentInput {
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
            },
            &mut literals,
            &mut sequences,
        )
        .expect("greedy row should succeed");
        assert_eq!(hash_salt, FIRST_HASH_SALT);
        assert!(hash_salt_entropy >= first_entropy);
    }

    #[test]
    fn find_best_match_accumulates_hash_salt_entropy() {
        let frame = [
            1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
        ];
        let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);
        let mut rep = [1u32, 4, 8];
        let mut next_to_update = 0usize;
        let mut hash_table = Vec::new();
        let mut tag_table = Vec::new();
        let mut hash_cache = [0u32; 8];
        let mut hash_salt = FIRST_HASH_SALT;
        let mut hash_salt_entropy = 0u32;
        let mut init = init_row_segment(crate::compress::strategy::RowSegmentInput {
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
        });
        let ip = init.ip;
        let expected = init.state.compute_hash(ip);
        assert_ne!(expected, 0);
        let _ = init.state.find_best_match(ip, init.iend, false);
        // C (zstd_lazy.c:1259): hashSaltEntropy += hash for the search.
        assert_eq!(init.state.hash_salt_entropy, expected);
        assert_eq!(init.state.hash_salt, FIRST_HASH_SALT);
    }
}
