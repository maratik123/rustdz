//! BtOpt/BtUltra sequence builder (subtask 3.1.8.7c / 3.1.8.8) — faithful port
//! of the noDict branch of `ZSTD_compressBlock_opt_generic` (`zstd_opt.c`):
//! repcode history (`ZSTD_updateRep` / `ZSTD_newRep`), the forward pass over
//! the price table, the `_shortestPath` reverse pass that rewrites stretches
//! into sequences, and `ZSTD_updateStats` / `ZSTD_setBasePrices` after each
//! stored sequence.
//!
//! LDM helpers (`ZSTD_optLdm_*`) are intentionally omitted: for the noDict
//! path `ms->optLdmSeqStore` is NULL, so `optLdm.seqStore` is a null store and
//! every LDM call is a no-op. The `with1literal` match+1-literal improvement
//! is ported only for optLevel >= 1 (`BtUltra` uses optLevel 2); optLevel 0
//! (`BtOpt`) skips it, matching the C reference.
//!
//! Contract mirrors `btlazy2_sequences`: `(literals, sequences)` where
//! `literals` is the concatenation of every stored sequence's literal run
//! plus the final `data[anchor..iend]` run, and each `CompressSeq` carries
//! the raw C `offBase` (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::common::{REP_START, RepStartType};
use crate::compress::ldm::{
    LdState, LdmParams, OptLdm, RawSeqStore, fill_dict_hash_table, generate_sequences,
    opt_get_next_match_and_update_seq_store, opt_ldm_process_match_candidate,
    opt_ldm_skip_raw_seq_store_bytes, resolve_enable_ldm, window_update,
};
use crate::compress::params::MinMatch::{MinMatch3, MinMatch6};
use crate::compress::params::{CParams, LdmOverrides, MinMatch};
use crate::compress::sequences::{CompressSeq, update_rep};
use crate::compress::strategy::btopt_finder::{BtOptFinder, MatchSearchCtx, MatchSearchInput};
use crate::compress::strategy::btopt_price::{
    Match, OptPriceState, PriceTable, Stretch, ZSTD_OPT_NUM, literal_price, ll_inc_price,
};
use crate::error::Error;
use crate::workspace::MatchFinderScratch;

const BITCOST_MULTIPLIER: i32 = 1 << 8;

/// Mirrors C `ZSTD_newRep` (`zstd_compress_internal.h`): returns the updated
/// history (copy + update).
const fn new_rep(mut rep: RepStartType, off_base: u32, ll0: u32) -> RepStartType {
    update_rep(&mut rep, off_base, ll0);
    rep
}

/// Frame-persistent `BtOpt` state, mirrored from the C reference's frame-level
/// `matchState` (finder tables, nextToUpdate, entropy stats, rep codes, LDM
/// hash state). Only per-block stores/tables are rebuilt.
pub(crate) struct BtOptShared {
    pub(crate) finder: BtOptFinder,
    pub(crate) attach: bool,
    pub(crate) state: OptPriceState,
    pub(crate) rep: RepStartType,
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
    pub(crate) window_low_limit: usize,
    /// LDM overrides used to load the dictionary prefix into the LDM hash table.
    pub(crate) ldm_overrides: LdmOverrides,
    /// First content block not yet window-updated for LDM (the dict load is a
    /// separate segment, so the first content block is non-contiguous in C).
    pub(crate) ldm_first_content: bool,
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
            rep: REP_START,
            // Window base = frame_start - ZSTD_WINDOW_START_INDEX; the frame slice
            // starts at frame_start, so base is -2 (window-relative offsets = raw + 2).
            ldm_state: LdState::new(-2, &LdmParams::with_overrides(params, ldm_overrides)),
            seeded: false,
            prefix_len: 0,
            dict_prefix: false,
            window_low_limit: 2,
            ldm_overrides: *ldm_overrides,
            ldm_first_content: true,
        }
    }

    /// Enforces `ZSTD_window_enforceMaxDist`: if the window exceeds `maxDist`,
    /// raises `window_low_limit` (C referential: content index + 2). Also applies
    /// the frame-loop clamp `next_to_update = max(next_to_update, low_limit)`
    /// (`ZSTD_compress_frameChunk`).
    pub(crate) const fn enforce_window_low_limit(&mut self, params: &CParams, block_start: usize) {
        let block_start_c = block_start + 2;
        let max_dist = 1usize << params.window_log.get();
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
    ) -> Result<(), Error> {
        const HASH_READ_SIZE: usize = 8;
        self.seeded = true;
        self.prefix_len = prefix_len;
        self.dict_prefix = dict_prefix;
        let ldm_params = LdmParams::with_overrides(params, &self.ldm_overrides);
        window_update(&mut self.ldm_state, 0, prefix_len, false, true);
        fill_dict_hash_table(&mut self.ldm_state, &frame[..prefix_len], &ldm_params);
        let prefix_i64 = i64::try_from(prefix_len).map_err(|_| Error::InvalidBlock)?;
        self.ldm_state.loaded_dict_end =
            u32::try_from(prefix_i64 - self.ldm_state.base).map_err(|_| Error::InvalidBlock)?;
        if self.attach {
            // AttachDict: main finder starts at the first content position
            // (window.dictLimit), dict finder holds the dictionary only.
            self.rep = REP_START;
            self.finder.set_next_to_update_c_referential(prefix_len + 2);
            self.finder.set_window_low_limit(prefix_len + 2);
            if let Some(dict_finder) = self.finder.dict_finder.as_mut() {
                if prefix_len > HASH_READ_SIZE {
                    let mls = dict_finder.min_match_clamp();
                    dict_finder.update_tree(
                        frame,
                        prefix_len.saturating_sub(HASH_READ_SIZE),
                        prefix_len,
                        mls,
                    );
                }
                dict_finder.set_next_to_update_c_referential(prefix_len + 2);
            }
            return Ok(());
        }
        self.rep = [0, 0, 0];
        if prefix_len <= HASH_READ_SIZE {
            return Ok(());
        }
        let fill_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mls = params.min_match.clamp(MinMatch3, MinMatch6);
        self.finder.update_tree(frame, fill_end, prefix_len, mls);
        // Dict-load path: after `ZSTD_updateTree`, nextToUpdate is reset to (iend - base).
        self.finder.set_next_to_update_c_referential(prefix_len + 2);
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
    let curr = block_start + 2 + shared.finder.base_shift();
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
            ldm_first_content: &mut shared.ldm_first_content,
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
    let curr = block_start + 2 + shared.finder.base_shift();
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
            ldm_first_content: &mut shared.ldm_first_content,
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
        shared.finder.apply_init_stats_mutations(src_size);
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

struct LdmStoreInput<'a> {
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    params: &'a CParams,
    ldm_state: &'a mut LdState,
    store: &'a mut RawSeqStore,
    enable_ldm: Option<bool>,
    overrides: &'a LdmOverrides,
    ldm_first_content: &'a mut bool,
}

/// Generates the LDM raw sequence store for a block when `ZSTD_resolveEnableLdm`
/// says LDM is enabled (`strategy >= BtOpt && windowLog >= 27`); otherwise the
/// store is left empty (LDM no-ops). The `LdState` hash table persists across
/// blocks (window-relative entries); the store is cleared and re-filled in-place
/// per block. `window_update` runs before `generate_sequences`, mirroring
/// `ZSTD_compressContinue_internal`: the first content block after a dict load
/// is a new segment, later blocks are contiguous.
fn ldm_store_for(input: LdmStoreInput<'_>) -> Result<bool, Error> {
    let LdmStoreInput {
        data,
        block_start,
        block_end,
        params,
        ldm_state,
        store,
        enable_ldm,
        overrides,
        ldm_first_content,
    } = input;
    let enabled = enable_ldm
        .unwrap_or_else(|| resolve_enable_ldm(params.strategy, u32::from(params.window_log.get())));
    store.clear_keep_capacity();
    if !enabled {
        return Ok(false);
    }
    let ldm_params = LdmParams::with_overrides(params, overrides);
    let src_size = block_end - block_start;
    // mirror `ZSTD_ldm_getMaxNbSeq`: srcSize / minMatchLength
    store.capacity = src_size / ldm_params.min_match_length as usize;
    window_update(
        ldm_state,
        i64::try_from(block_start).map_err(|_| Error::InvalidBlock)?,
        src_size,
        false,
        *ldm_first_content,
    );
    *ldm_first_content = true;
    generate_sequences(ldm_state, store, &ldm_params, data, block_start, block_end)?;
    Ok(true)
}

/// Mirrors the `fix current position with one literal` improvement block.
/// Returns the possibly-extended `last_pos`.
/// Mirrors the `fix current position with one literal` improvement block.
/// Returns the possibly-extended `last_pos`.
fn fix_with_one_literal(ctx: &mut OptCtx<'_, '_>, cur: usize, inr: usize, last_pos: u32) -> u32 {
    let opt = &mut *ctx.opt;
    let data = ctx.data;
    let state = &*ctx.state;
    let opt_level = ctx.opt_level;
    let iend = ctx.iend;
    let prev_match = opt.literal_step(cur, data[inr - 1], state, opt_level);
    if opt_level < 1 {
        return last_pos;
    }
    let Some(prev_match) = prev_match else {
        return last_pos;
    };
    if prev_match.litlen != 0 || ll_inc_price(1, state, opt_level) >= 0 || inr >= iend {
        return last_pos;
    }
    let lit_len = opt.stretch(cur - 1).litlen + 1;
    let lit_price_cur = literal_price(data[inr], state, opt_level).cast_signed();
    let with1literal = prev_match.price + lit_price_cur + ll_inc_price(1, state, opt_level);
    let price_cur = opt.stretch(cur).price;
    let with_more_literals =
        price_cur + lit_price_cur + ll_inc_price(lit_len + 1, state, opt_level);
    if with1literal < with_more_literals && with1literal < opt.stretch(cur + 1).price {
        let prev = cur - prev_match.mlen as usize;
        let prev_litlen = opt.stretch(prev).litlen;
        let new_reps = new_rep(
            opt.stretch(prev).rep,
            prev_match.off,
            u32::from(prev_litlen == 0),
        );
        let s = opt.stretch_mut(cur + 1);
        s.mlen = prev_match.mlen;
        s.off = prev_match.off;
        s.litlen = 1;
        s.rep = new_reps;
        s.price = with1literal;
        if (last_pos as usize) < cur + 1 {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "block positions and lens are < 2^24 (128 KiB blocks)"
            )]
            return (cur + 1) as u32;
        }
    }
    last_pos
}

/// Offset history update for the confirmed stretch at `cur` (litlen == 0 only).
fn update_rep_for_confirmed_stretch(opt: &mut PriceTable, cur: usize) {
    if opt.stretch(cur).litlen == 0 {
        let mlen = opt.stretch(cur).mlen as usize;
        let prev = cur - mlen;
        let prev_litlen = opt.stretch(prev).litlen;
        let new_reps = new_rep(
            opt.stretch(prev).rep,
            opt.stretch(cur).off,
            u32::from(prev_litlen == 0),
        );
        opt.stretch_mut(cur).rep = new_reps;
    }
}

/// An `opt-level`-aware forward-pass result: goto-shortest or settled `last_pos`.
struct ForwardOutcome {
    goto_shortest_path: bool,
    goto_last_stretch: Option<Stretch>,
    goto_last_pos: u32,
    last_pos: u32,
    cur: usize,
}

fn search_matches(ctx: &mut OptCtx<'_, '_>, inr: usize, cur: usize) {
    let opt = &mut *ctx.opt;
    let finder = &mut *ctx.finder;
    let opt_ldm = &mut ctx.opt_ldm;
    let matches = &mut *ctx.matches;
    let data = ctx.data;
    let iend = ctx.iend;
    let block_start = ctx.block_start;
    let min_match = ctx.min_match;
    let mls = ctx.mls;
    let ll0_cur = u32::from(opt.stretch(cur).litlen == 0);
    let cur_rep = opt.stretch(cur).rep;
    finder.get_all_matches(&mut MatchSearchCtx::new(MatchSearchInput {
        data,
        ip_idx: inr,
        i_limit: iend,
        rep: cur_rep,
        ll0: ll0_cur,
        length_to_beat: min_match,
        mls,
        matches,
        prefix_len: ctx.prefix_len,
    }));
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    opt_ldm_process_match_candidate(
        opt_ldm,
        matches,
        (inr - block_start) as u32,
        (iend - inr) as u32,
        min_match,
    );
}

const fn maybe_goto_last(
    matches_cur: &[Match],
    cur: usize,
    ip: usize,
    iend: usize,
    sufficient_len: u32,
) -> Option<(Stretch, u32)> {
    let longest_ml = matches_cur[matches_cur.len() - 1].len;
    if longest_ml > sufficient_len
        || (cur + longest_ml as usize) >= ZSTD_OPT_NUM
        || (ip + cur + longest_ml as usize) >= iend
    {
        let stretch = Stretch {
            price: 0,
            off: matches_cur[matches_cur.len() - 1].off,
            mlen: longest_ml,
            litlen: 0,
            rep: [0, 0, 0],
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let goto_last_pos = cur as u32 + longest_ml;
        return Some((stretch, goto_last_pos));
    }
    None
}

/// Mirrors the forward pass: iterates `cur` from 1 while `cur <= last_pos`,
/// updating prices and rep history for each current position.
fn forward_pass(ctx: &mut OptCtx<'_, '_>, mut last_pos: u32) -> ForwardOutcome {
    let mut cur = 1usize;
    let mut goto_shortest_path = false;
    let mut goto_last_stretch: Option<Stretch> = None;
    let mut goto_last_pos = 0u32;
    while cur <= last_pos as usize {
        let inr = ctx.ip + cur;

        last_pos = fix_with_one_literal(&mut *ctx, cur, inr, last_pos);
        update_rep_for_confirmed_stretch(ctx.opt, cur);

        // last match must start at a minimum distance of 8 from the end
        if inr > ctx.ilimit {
            cur += 1;
            continue;
        }
        if cur == last_pos as usize {
            break;
        }
        // early update abort (optLevel 0 only)
        if ctx.opt_level == 0
            && ctx.opt.stretch(cur + 1).price <= ctx.opt.stretch(cur).price + BITCOST_MULTIPLIER / 2
        {
            cur += 1;
            continue;
        }

        search_matches(&mut *ctx, inr, cur);
        if ctx.matches.is_empty() {
            cur += 1;
            continue;
        }

        if let Some((stretch, goto_pos)) = maybe_goto_last(
            ctx.matches.as_slice(),
            cur,
            ctx.ip,
            ctx.iend,
            ctx.sufficient_len,
        ) {
            goto_last_stretch = Some(stretch);
            goto_last_pos = goto_pos;
            goto_shortest_path = true;
            break;
        }

        last_pos = ctx.opt.set_match_prices(
            cur,
            ctx.matches.as_slice(),
            ctx.min_match,
            &*ctx.state,
            ctx.opt_level,
            last_pos,
        );
        cur += 1;
    }

    ForwardOutcome {
        goto_shortest_path,
        goto_last_stretch,
        goto_last_pos,
        last_pos,
        cur,
    }
}

/// `opt` table context for the forward-pass loop of the noDict opt block.
struct OptCtx<'a, 'b> {
    data: &'a [u8],
    block_start: usize,
    prefix_len: usize,
    opt: &'a mut PriceTable<'b>,
    state: &'a mut OptPriceState,
    finder: &'a mut BtOptFinder,
    rep: &'a mut RepStartType,
    opt_ldm: OptLdm<'a>,
    matches: &'a mut Vec<Match>,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
    anchor: usize,
    ip: usize,
    iend: usize,
    ilimit: usize,
    sufficient_len: u32,
    min_match: u32,
    mls: MinMatch,
    opt_level: i32,
}

impl OptCtx<'_, '_> {
    /// Finds the first match for the current position and initializes opt[0].
    /// Returns `Some((litlen, matches))` or `None` when ip advanced past the
    /// unmatchable region (no match found) — the caller must `continue`.
    fn find_first_match(&mut self) -> Option<u32> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let litlen = (self.ip - self.anchor) as u32;
        let ll0 = u32::from(litlen == 0);
        let rep_cur = *self.rep;
        self.matches.clear();
        self.finder
            .get_all_matches(&mut MatchSearchCtx::new(MatchSearchInput {
                data: self.data,
                ip_idx: self.ip,
                i_limit: self.iend,
                rep: rep_cur,
                ll0,
                length_to_beat: self.min_match,
                mls: self.mls,
                matches: self.matches,
                prefix_len: self.prefix_len,
            }));
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        opt_ldm_process_match_candidate(
            &mut self.opt_ldm,
            self.matches,
            (self.ip - self.block_start) as u32,
            (self.iend - self.ip) as u32,
            self.min_match,
        );
        if self.matches.is_empty() {
            self.ip += 1;
            return None;
        }
        self.opt.stretch_mut(0).mlen = 0;
        self.opt.stretch_mut(0).litlen = litlen;
        self.opt.stretch_mut(0).price = self
            .state
            .lit_length_price(litlen, self.opt_level)
            .cast_signed();
        self.opt.stretch_mut(0).rep = rep_cur;
        Some(litlen)
    }

    fn emit_current_sequences(
        &mut self,
        last_stretch: Stretch,
        cur: usize,
        last_pos: u32,
    ) -> Result<(), Error> {
        emit_sequences(
            &mut EmitSeqCtx {
                opt: &mut *self.opt,
                state: &mut *self.state,
                sequences: &mut *self.sequences,
                literals: &mut *self.literals,
                data: self.data,
                anchor: &mut self.anchor,
                ip: &mut self.ip,
                opt_level: self.opt_level,
            },
            last_stretch,
            cur,
            last_pos,
        )
    }

    /// Large-match fast path: immediate encoding without a forward pass.
    /// Returns `true` when the stretch was already emitted.
    fn handle_large_match(&mut self) -> Result<bool, Error> {
        let Some(last) = self.matches.last() else {
            return Ok(false);
        };
        let max_ml = last.len;
        let max_off_base = last.off;
        if max_ml <= self.sufficient_len {
            return Ok(false);
        }
        let last_stretch = Stretch {
            price: 0,
            off: max_off_base,
            mlen: max_ml,
            litlen: 0,
            rep: [0, 0, 0],
        };
        let cur = 0usize;
        let last_pos = max_ml;
        *self.rep = new_rep(
            self.opt.stretch(0).rep,
            last_stretch.off,
            u32::from(self.opt.stretch(0).litlen == 0),
        );
        self.emit_current_sequences(last_stretch, cur, last_pos)?;
        Ok(true)
    }

    /// Normal path: initialize opt[0], run the forward pass, then emit.
    fn normal_path(&mut self, litlen: u32) -> Result<(), Error> {
        self.opt.init_first_stretch(
            litlen,
            self.state,
            self.opt_level,
            self.min_match,
            *self.rep,
        );
        let last_pos = self.opt.set_initial_match_prices(
            self.matches.as_slice(),
            self.min_match,
            self.state,
            self.opt_level,
        );

        let outcome = forward_pass(&mut *self, last_pos);

        if outcome.goto_shortest_path {
            let last_stretch = outcome.goto_last_stretch.unwrap_or(Stretch {
                price: 0,
                off: 0,
                mlen: 0,
                litlen: 0,
                rep: [0, 0, 0],
            });
            let last_pos = outcome.goto_last_pos;
            let cur = outcome.cur;
            *self.rep = new_rep(
                self.opt.stretch(cur).rep,
                last_stretch.off,
                u32::from(self.opt.stretch(cur).litlen == 0),
            );
            self.emit_current_sequences(last_stretch, cur, last_pos)?;
            return Ok(());
        }

        let last_stretch = *self.opt.stretch(outcome.last_pos as usize);
        let cur = (outcome.last_pos as usize).saturating_sub(last_stretch.mlen as usize);

        if last_stretch.mlen == 0 {
            // no solution: all matches converted into literals
            self.ip += outcome.last_pos as usize;
            return Ok(());
        }

        if last_stretch.litlen == 0 {
            *self.rep = new_rep(
                self.opt.stretch(cur).rep,
                last_stretch.off,
                u32::from(self.opt.stretch(cur).litlen == 0),
            );
        } else {
            *self.rep = last_stretch.rep;
        }

        let emit_cur = if last_stretch.litlen == 0 {
            cur
        } else {
            cur.saturating_sub(last_stretch.litlen as usize)
        };
        self.emit_current_sequences(last_stretch, emit_cur, outcome.last_pos)?;
        Ok(())
    }

    /// The `while ip < ilimit` loop.
    fn run(&mut self) -> Result<(), Error> {
        while self.ip < self.ilimit {
            let Some(litlen) = self.find_first_match() else {
                continue;
            };
            if self.handle_large_match()? {
                continue;
            }
            self.normal_path(litlen)?;
        }
        self.literals
            .extend_from_slice(&self.data[self.anchor..self.iend]);
        Ok(())
    }
}

/// Bundled inputs for C `ZSTD_compressBlock_opt_generic`.
struct RunOptCtx<'a, 'b> {
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    prefix_len: usize,
    dict_prefix: bool,
    params: &'a CParams,
    opt_level: i32,
    opt: &'a mut PriceTable<'b>,
    state: &'a mut OptPriceState,
    finder: &'a mut BtOptFinder,
    rep: &'a mut RepStartType,
    ldm_store: &'a mut RawSeqStore,
    matches: &'a mut Vec<Match>,
    literals: &'a mut Vec<u8>,
    sequences: &'a mut Vec<CompressSeq>,
}

/// Mirrors C `ZSTD_compressBlock_opt_generic`.
fn run_opt(ctx: &mut RunOptCtx<'_, '_>) -> Result<(), Error> {
    let data = ctx.data;
    let block_start = ctx.block_start;
    let block_end = ctx.block_end;
    let params = ctx.params;
    let opt_level = ctx.opt_level;
    let opt = &mut *ctx.opt;
    let state = &mut *ctx.state;
    let finder = &mut *ctx.finder;
    let rep = &mut *ctx.rep;
    let ldm_store = &mut *ctx.ldm_store;
    let iend = block_end;
    let ilimit = iend.saturating_sub(8);
    let mls = params.min_match.clamp(MinMatch3, MinMatch6);
    let min_match = if params.min_match == MinMatch3 { 3 } else { 4 };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    let sufficient_len = params.target_length.min(ZSTD_OPT_NUM as u32 - 1);

    state.rescale_freqs(&data[block_start..block_end], opt_level);
    state.set_base_prices(opt_level);

    let mut opt_ldm = OptLdm::new(ldm_store);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 0, (iend - block_start) as u32);

    // C `ip += (ip == prefixStart)`: skip the first content position. With a
    // real dictionary, `prefixStart` is the first content position
    // (`block_start == prefix_len`); a contiguous MT overlap prefix leaves
    // `prefixStart` at the prefix start (`block_start == 0` case only).
    let ip = if block_start == 0 || (block_start == ctx.prefix_len && ctx.dict_prefix) {
        block_start + 1
    } else {
        block_start
    };

    let mut ctx2 = OptCtx {
        data,
        block_start,
        prefix_len: ctx.prefix_len,
        opt,
        state,
        finder,
        rep,
        opt_ldm,
        matches: ctx.matches,
        literals: ctx.literals,
        sequences: ctx.sequences,
        anchor: block_start,
        ip,
        iend,
        ilimit,
        sufficient_len,
        min_match,
        mls,
        opt_level,
    };
    ctx2.run()?;
    // Mirror C `ZSTD_ldm_blockCompress`: advance raw sequence store past the
    // whole block, whatever the parser reserved.
    opt_ldm_skip_raw_seq_store_bytes(ldm_store, iend - block_start);
    Ok(())
}

/// Context for the `_shortestPath` save phase: the stores, the anchor/ip
/// cursors and the entropy stats that the save loop updates.
struct EmitSeqCtx<'a, 'b> {
    opt: &'a mut PriceTable<'b>,
    state: &'a mut OptPriceState,
    sequences: &'a mut Vec<CompressSeq>,
    literals: &'a mut Vec<u8>,
    data: &'a [u8],
    anchor: &'a mut usize,
    ip: &'a mut usize,
    opt_level: i32,
}

/// `_shortestPath` save phase: rewrites the price table into sequences
/// (storeStart..=storeEnd), emitting stored sequences and the final literals run.
fn emit_sequences(
    ctx: &mut EmitSeqCtx<'_, '_>,
    last_stretch: Stretch,
    cur: usize,
    _last_pos: u32,
) -> Result<(), Error> {
    let opt = &mut *ctx.opt;
    let state = &mut *ctx.state;
    let sequences = &mut *ctx.sequences;
    let literals = &mut *ctx.literals;
    let anchor = &mut *ctx.anchor;
    let ip = &mut *ctx.ip;
    let data = ctx.data;
    let opt_level = ctx.opt_level;
    // Reverse traversal: opt[storeEnd] = lastStretch (litlen fixed in loop).
    let store_end = cur + 2;
    opt.stretch_mut(store_end).mlen = last_stretch.mlen;
    opt.stretch_mut(store_end).off = last_stretch.off;
    opt.stretch_mut(store_end).rep = last_stretch.rep;
    opt.stretch_mut(store_end).price = last_stretch.price;
    opt.stretch_mut(store_end).litlen = last_stretch.litlen;

    let mut store_start = store_end;
    let mut stretch_pos = cur;

    loop {
        let next_stretch = *opt.stretch(stretch_pos);
        opt.stretch_mut(store_start).litlen = next_stretch.litlen;
        if next_stretch.mlen == 0 {
            break;
        }
        store_start -= 1;
        opt.stretch_mut(store_start).mlen = next_stretch.mlen;
        opt.stretch_mut(store_start).off = next_stretch.off;
        opt.stretch_mut(store_start).rep = next_stretch.rep;
        opt.stretch_mut(store_start).price = next_stretch.price;
        // litlen of store_start is fixed by the next loop iteration
        stretch_pos =
            stretch_pos.saturating_sub(next_stretch.litlen as usize + next_stretch.mlen as usize);
    }

    // save sequences
    for store_pos in store_start..=store_end {
        let llen = opt.stretch(store_pos).litlen;
        let mlen = opt.stretch(store_pos).mlen;
        let off_base = opt.stretch(store_pos).off;
        let advance = llen + mlen;

        if mlen == 0 {
            // only literals => must be last "sequence"
            *ip = *anchor + llen as usize;
            continue;
        }

        let lit_end = *anchor + llen as usize;
        if lit_end > data.len() {
            return Err(Error::InvalidBlock);
        }
        let lit_run = &data[*anchor..lit_end];
        state.add_sequence_stats(lit_run, llen, off_base, mlen);
        sequences.push(CompressSeq {
            literals_length: llen,
            off_base,
            match_length: mlen,
        });
        literals.extend_from_slice(lit_run);
        *anchor += advance as usize;
        *ip = *anchor;
    }

    state.set_base_prices(opt_level);
    Ok(())
}

#[cfg(test)]
mod tests;
