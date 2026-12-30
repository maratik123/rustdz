use super::emit::{LdmStoreInput, ldm_store_for};
use super::opt::{RunOptCtx, run_opt};
use crate::common::RepHistory;
use crate::compress::consts::HASH_READ_SIZE;
use crate::compress::ldm::LdmOverrides;
use crate::compress::ldm::{LdState, LdmParams, RawSeqStore, fill_dict_hash_table, window_update};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch::{MinMatch3, MinMatch6};
use crate::compress::strategy::btopt_finder::BtOptFinder;
use crate::compress::strategy::btopt_price::{OptPriceState, PriceTable};
use crate::error::Error;
use crate::workspace::MatchFinderScratch;

/// Frame-persistent `BtOpt` state, mirrored from the C reference's frame-level
/// `matchState` (finder tables, nextToUpdate, entropy stats, rep codes, LDM
/// hash state). Only per-block stores/tables are rebuilt.
pub(crate) struct BtOptShared {
    pub(crate) finder: BtOptFinder,
    pub(crate) attach: bool,
    pub(crate) state: OptPriceState,
    pub(crate) rep: RepHistory,
    pub(crate) ldm_state: LdState,
    /// Job-init seeding done (prefix tree fill + rep invalidation).
    pub(crate) seeded: bool,
    /// Dictionary prefix length (C `window.dictLimit` in data-index terms);
    /// the first content block starts at this index.
    pub(crate) prefix_len: usize,
    /// Prefix is a real dictionary (not a contiguous MT overlap prefix):
    /// C's `dictLimit` then points at the first content position, so
    /// `run_opt` skips it (`ip += (ip == prefixStart)`).
    pub(crate) dict_prefix: bool,
    /// Window low limit (C referential: content index + 2), monotonically raised
    /// per block (C `window->lowLimit`, `ZSTD_window_enforceMaxDist`).
    pub(crate) window_low_limit: u32,
    /// LDM overrides used to load the dictionary prefix into the LDM hash table.
    pub(crate) ldm_overrides: LdmOverrides,
}

impl BtOptShared {
    pub(crate) fn new(
        params: &CParams,
        ldm_overrides: &LdmOverrides,
        attach: bool,
        dict_params: Option<CParams>,
    ) -> Self {
        let mut finder = BtOptFinder::new(params);
        finder.dict_finder = dict_params.map(|p: CParams| Box::new(BtOptFinder::new(&p)));
        Self {
            finder,
            attach,
            state: OptPriceState::new(true),
            rep: RepHistory::new(),
            // Window base = frame_start - ZSTD_WINDOW_START_INDEX; the frame slice
            // starts at frame_start, so base is -2 (window-relative offsets = raw + 2).
            ldm_state: LdState::new(-2, &LdmParams::with_overrides(params, ldm_overrides)),
            seeded: false,
            prefix_len: 0,
            dict_prefix: false,
            window_low_limit: 2,
            ldm_overrides: *ldm_overrides,
        }
    }

    /// Enforces `ZSTD_window_enforceMaxDist`: if the window exceeds `maxDist`,
    /// raises `window_low_limit` (C referential: content index + 2). Also applies
    /// the frame-loop clamp `next_to_update = max(next_to_update, low_limit)`
    /// (`ZSTD_compress_frameChunk`).
    pub(crate) fn enforce_window_low_limit(
        &mut self,
        params: &CParams,
        block_start: usize,
    ) -> Result<(), Error> {
        let block_start_c = u32::try_from(block_start + 2).map_err(|_| Error::InvalidBlock)?;
        let max_dist = 1u32 << params.window_log.get();
        if block_start_c > max_dist {
            let new_low = block_start_c - max_dist;
            if self.window_low_limit < new_low {
                self.window_low_limit = new_low;
            }
        }
        if self.finder.next_to_update() < self.window_low_limit {
            let low = self.window_low_limit;
            self.finder.set_next_to_update_c_referential(low);
        }
        self.finder.set_window_low_limit(self.window_low_limit);
        Ok(())
    }

    /// Job-level prefix seeding for non-first MT jobs: mirrors the C reference
    /// `ZSTD_loadDictionaryContent` dict-fill path. Invalidates repcodes
    /// (`rep=[0,0]`) and fills the binary tree with the prefix positions
    /// (`ZSTD_updateTree(ms, iend-HASH_READ_SIZE, iend)`), `dictMode=noDict`
    /// (forceMaxWindow: loadedDictEnd = 0). The prefix is not emitted as content.
    /// Also loads the prefix into the LDM hash table (`ZSTD_ldm_fillHashTable`)
    /// so `ldm_store_for` can match the first content block against it.
    pub(crate) fn seed_prefix(
        &mut self,
        frame: &[u8],
        prefix_len: usize,
        params: &CParams,
        dict_prefix: bool,
        fill_ldm_dict: bool,
    ) -> Result<(), Error> {
        self.seeded = true;
        self.prefix_len = prefix_len;
        self.dict_prefix = dict_prefix;
        let ldm_params = LdmParams::with_overrides(params, &self.ldm_overrides);
        window_update(&mut self.ldm_state, 0, prefix_len, false, true)?;
        if fill_ldm_dict {
            fill_dict_hash_table(&mut self.ldm_state, &frame[..prefix_len], &ldm_params)?;
        }
        let prefix_i64 = i64::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?;
        self.ldm_state.loaded_dict_end =
            u32::try_from(prefix_i64 - self.ldm_state.base).map_err(|_| Error::InvalidBlock)?;
        let prefix_len_u32 = u32::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?;
        if self.attach {
            // AttachDict: main finder starts at the first content position
            // (window.dictLimit), dict finder holds the dictionary only.
            self.rep = RepHistory::new();
            self.finder
                .set_next_to_update_c_referential(prefix_len_u32 + 2);
            self.finder.set_window_low_limit(prefix_len_u32 + 2);
            if let Some(dict_finder) = self.finder.dict_finder.as_mut() {
                if prefix_len > HASH_READ_SIZE {
                    let mls = dict_finder.min_match_clamp();
                    dict_finder.update_tree(
                        frame,
                        prefix_len_u32.saturating_sub(
                            u32::try_from(HASH_READ_SIZE).map_err(|_| Error::InvalidBlock)?,
                        ),
                        prefix_len,
                        mls,
                    )?;
                }
                dict_finder.set_next_to_update_c_referential(prefix_len_u32 + 2);
            }
            return Ok(());
        }
        self.rep = RepHistory::zero();
        if prefix_len <= HASH_READ_SIZE {
            return Ok(());
        }
        let fill_end = prefix_len_u32
            .saturating_sub(u32::try_from(HASH_READ_SIZE).map_err(|_| Error::InvalidBlock)?);
        let mls = params.min_match.clamp(MinMatch3, MinMatch6);
        self.finder.update_tree(frame, fill_end, prefix_len, mls)?;
        // Dict-load path: after `ZSTD_updateTree`, nextToUpdate is reset to (iend - base).
        self.finder
            .set_next_to_update_c_referential(prefix_len_u32 + 2);
        Ok(())
    }
}

/// noDict BtOpt/BtUltra sequences over a block. Mirrors the noDict branch of
/// `ZSTD_compressBlock_opt_generic` (single block, noDict). `opt_level` is
/// 0 for `BtOpt` and 2 for `BtUltra` (`ZSTD_compressBlock_btultra` →
/// `ZSTD_compressBlock_opt2`).
#[cfg(test)]
pub(crate) fn btopt_sequences(
    data: &[u8],
    params: &CParams,
    opt_level: i32,
    shared: &mut BtOptShared,
    scratch: &mut MatchFinderScratch,
) -> Result<(), Error> {
    btopt_sequences_frame(BtoptFrameInput {
        data,
        block_start: 0,
        block_end: data.len(),
        params,
        opt_level,
        shared,
        scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
}

/// Shared segment inputs for a `BtOpt`/`BtUltra2` frame pass: frame slice,
/// block window bounds and per-job scratch (finder state, price state, rep
/// history, LDM assets, external seq store).
pub(crate) struct BtoptFrameInput<'a> {
    pub data: &'a [u8],
    pub block_start: usize,
    pub block_end: usize,
    pub params: &'a CParams,
    pub opt_level: i32,
    pub shared: &'a mut BtOptShared,
    pub scratch: &'a mut MatchFinderScratch,
    pub enable_ldm: Option<bool>,
    pub external_seqs: Option<&'a mut RawSeqStore>,
    pub ldm_overrides: LdmOverrides,
}

/// Shared segment inputs for a `BtUltra2` frame pass (no `opt_level` — the
/// stats-seeding contract is fixed at 2).
pub(crate) struct BtUltra2FrameInput<'a> {
    pub data: &'a [u8],
    pub block_start: usize,
    pub block_end: usize,
    pub params: &'a CParams,
    pub shared: &'a mut BtOptShared,
    pub scratch: &'a mut MatchFinderScratch,
    pub enable_ldm: Option<bool>,
    pub external_seqs: Option<&'a mut RawSeqStore>,
    pub ldm_overrides: LdmOverrides,
}

/// Frame-persistent BtOpt/BtUltra variant: the finder (hash/chain tables,
/// nextToUpdate), entropy stats and rep history persist across blocks of a
/// frame; only the per-block LDM store and price table are rebuilt. `data`
/// is the full window slice; `block_start`/`block_end` are window-relative.
pub(crate) fn btopt_sequences_frame(input: BtoptFrameInput<'_>) -> Result<(), Error> {
    let BtoptFrameInput {
        data,
        block_start,
        block_end,
        params,
        opt_level,
        shared,
        scratch,
        enable_ldm,
        external_seqs,
        ldm_overrides,
    } = input;
    scratch.literals_buf.clear();
    scratch.seqs.clear();
    scratch.matches.clear();
    let mut opt = PriceTable::new(&mut scratch.stretches);
    // C `ZSTD_buildSeqStore` (zstd_compress.c:3262-3266): limit table
    // updates to the last 384 positions before the block start.
    let curr = u32::try_from(block_start + 2).map_err(|_| Error::InvalidBlock)?
        + shared.finder.base_shift();
    let next = shared.finder.next_to_update();
    if curr > next + 384 {
        let skip = curr.saturating_sub(next + 384).min(192);
        shared.finder.set_next_to_update_c_referential(curr - skip);
    }
    let mut external_seqs = external_seqs;
    if external_seqs.is_none() {
        ldm_store_for(LdmStoreInput {
            data,
            block_start,
            block_end,
            params,
            ldm_state: &mut shared.ldm_state,
            store: &mut scratch.raw_seq_store,
            enable_ldm,
            overrides: &ldm_overrides,
        })?;
    }
    let external_opt = external_seqs.take();
    let prefix_len = shared.prefix_len;
    let dict_prefix = shared.dict_prefix;
    let mut run = RunOptCtx {
        data,
        block_start,
        block_end,
        prefix_len,
        dict_prefix,
        params,
        opt_level,
        opt: &mut opt,
        state: &mut shared.state,
        finder: &mut shared.finder,
        rep: &mut shared.rep,
        ldm_store: external_opt.unwrap_or(&mut scratch.raw_seq_store),
        matches: &mut scratch.matches,
        literals: &mut scratch.literals_buf,
        sequences: &mut scratch.seqs,
    };
    run_opt(&mut run)
}

/// `BtUltra2` (`ZSTD_compressBlock_btultra2`): same opt parser as `BtUltra`
/// (optLevel 2), preceded by a stats-seeding pass (`ZSTD_initStats_ultra`)
/// when the frame is fresh (stats empty, no ldm, no dictionary, start of
/// frame, srcSize > 8). The seeding pass keeps entropy stats in the shared
/// state and the finder history; the window referential is shifted
/// (`base -= srcSize`) so the real pass re-fills from the block start and
/// forgets the seed pass's stale entries (filtered by `windowLow`).
#[cfg(test)]
pub(crate) fn btultra2_sequences(
    data: &[u8],
    params: &CParams,
    shared: &mut BtOptShared,
    scratch: &mut MatchFinderScratch,
) -> Result<(), Error> {
    btultra2_sequences_frame(BtUltra2FrameInput {
        data,
        block_start: 0,
        block_end: data.len(),
        params,
        shared,
        scratch,
        enable_ldm: None,
        external_seqs: None,
        ldm_overrides: LdmOverrides::default(),
    })
}

/// Frame-persistent `BtUltra2` variant. The stats-seeding pass runs only when
/// the frame is fresh (no data processed yet, no LDM) and the block is larger
/// than 8 bytes.
pub(crate) fn btultra2_sequences_frame(input: BtUltra2FrameInput<'_>) -> Result<(), Error> {
    const PREDEF_THRESHOLD: usize = 8;
    let BtUltra2FrameInput {
        data,
        block_start,
        block_end,
        params,
        shared,
        scratch,
        enable_ldm,
        external_seqs,
        ldm_overrides,
    } = input;
    let curr = u32::try_from(block_start + 2).map_err(|_| Error::InvalidBlock)?
        + shared.finder.base_shift();
    let next = shared.finder.next_to_update();
    if curr > next + 384 {
        let skip = curr.saturating_sub(next + 384).min(192);
        shared.finder.set_next_to_update_c_referential(curr - skip);
    }
    let mut external_seqs = external_seqs;
    let ldm_enabled = if let Some(store) = external_seqs.as_ref() {
        // External sequence store: consume it instead of generating internally.
        !store.seq.is_empty()
    } else {
        ldm_store_for(LdmStoreInput {
            data,
            block_start,
            block_end,
            params,
            ldm_state: &mut shared.ldm_state,
            store: &mut scratch.raw_seq_store,
            enable_ldm,
            overrides: &ldm_overrides,
        })?
    };
    // Mirror C ZSTD_compressBlock_btultra2: first block, no ldm, no dictionary,
    // start of frame (curr == window.dictLimit), and a srcSize large enough to
    // employ default stats. `curr == dictLimit` ⟺ block_start == 0 && base_shift == 0;
    // dictLimit == lowLimit ⟺ window_low_limit == 2 (no prefix/load yet).
    let frame_fresh = shared.state.is_fresh()
        && !ldm_enabled
        && block_start == 0
        && shared.finder.base_shift() == 0
        && shared.window_low_limit == 2;
    if frame_fresh && (block_end - block_start) > PREDEF_THRESHOLD {
        // mirror ZSTD_initStats_ultra: seed the entropy stats with a throwaway
        // pass, keeping the state and the finder, then apply the four window
        // mutations (base -= srcSize; dictLimit += srcSize; lowLimit =
        // dictLimit; nextToUpdate = dictLimit). The seed pass's own outputs are
        // discarded below (the buffers are cleared before the real pass runs).
        let mut tmp_rep = shared.rep;
        let src_size = block_end - block_start;
        let mut seed_opt = PriceTable::new(&mut scratch.stretches);
        scratch.literals_buf.clear();
        scratch.seqs.clear();
        let prefix_len = shared.prefix_len;
        let dict_prefix = shared.dict_prefix;
        let mut run = RunOptCtx {
            data,
            block_start,
            block_end,
            prefix_len,
            dict_prefix,
            params,
            opt_level: 2,
            opt: &mut seed_opt,
            state: &mut shared.state,
            finder: &mut shared.finder,
            rep: &mut tmp_rep,
            ldm_store: &mut scratch.raw_seq_store,
            matches: &mut scratch.matches,
            literals: &mut scratch.literals_buf,
            sequences: &mut scratch.seqs,
        };
        run_opt(&mut run)?;
        shared.finder.apply_init_stats_mutations(src_size)?;
        // window.lowLimit = window.dictLimit (C referential).
        shared.window_low_limit = shared.finder.base_shift() + 2;
        scratch.matches.clear();
    }
    scratch.literals_buf.clear();
    scratch.seqs.clear();
    scratch.matches.clear();
    let mut opt = PriceTable::new(&mut scratch.stretches);
    let external_opt = external_seqs.take();
    let prefix_len = shared.prefix_len;
    let dict_prefix = shared.dict_prefix;
    let mut run = RunOptCtx {
        data,
        block_start,
        block_end,
        prefix_len,
        dict_prefix,
        params,
        opt_level: 2,
        opt: &mut opt,
        state: &mut shared.state,
        finder: &mut shared.finder,
        rep: &mut shared.rep,
        ldm_store: external_opt.unwrap_or(&mut scratch.raw_seq_store),
        matches: &mut scratch.matches,
        literals: &mut scratch.literals_buf,
        sequences: &mut scratch.seqs,
    };
    run_opt(&mut run)
}
