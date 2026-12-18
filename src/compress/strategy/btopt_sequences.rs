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
    LdState, LdmParams, OptLdm, RawSeqStore, generate_sequences,
    opt_get_next_match_and_update_seq_store, opt_ldm_process_match_candidate, resolve_enable_ldm,
};
use crate::compress::params::CParams;
use crate::compress::sequences::{CompressSeq, update_rep};
use crate::compress::strategy::btopt_finder::{BtOptFinder, MatchSearchCtx};
use crate::compress::strategy::btopt_price::{
    Match, OptPriceState, PriceTable, Stretch, ZSTD_OPT_NUM, literal_price, ll_inc_price,
};
use crate::error::Error;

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
    pub(crate) state: OptPriceState,
    pub(crate) rep: RepStartType,
    pub(crate) ldm_state: LdState,
    /// Job-init seeding done (prefix tree fill + rep invalidation).
    pub(crate) seeded: bool,
    /// Window low limit (C referential: content index + 2), monotonically raised
    /// per block (C `window->lowLimit`, `ZSTD_window_enforceMaxDist`).
    pub(crate) window_low_limit: usize,
}

impl BtOptShared {
    pub(crate) fn new(params: &CParams) -> Self {
        Self {
            finder: BtOptFinder::new(params),
            state: OptPriceState::new(true),
            rep: REP_START,
            // Window base = frame_start - ZSTD_WINDOW_START_INDEX; the frame slice
            // starts at frame_start, so base is -2 (window-relative offsets = raw + 2).
            ldm_state: LdState::new(-2, &LdmParams::new(params)),
            seeded: false,
            window_low_limit: 2,
        }
    }

    /// Enforces `ZSTD_window_enforceMaxDist`: if the window exceeds `maxDist`,
    /// raises `window_low_limit` (C referential: content index + 2). Also applies
    /// the frame-loop clamp `next_to_update = max(next_to_update, low_limit)`
    /// (`ZSTD_compress_frameChunk`).
    pub(crate) const fn enforce_window_low_limit(&mut self, params: &CParams, block_start: usize) {
        let block_start_c = block_start + 2;
        let max_dist = 1usize << params.window_log;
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
    pub(crate) fn seed_prefix(&mut self, frame: &[u8], prefix_len: usize, params: &CParams) {
        const HASH_READ_SIZE: usize = 8;
        self.rep = [0, 0, 0];
        self.seeded = true;
        if prefix_len <= HASH_READ_SIZE {
            return;
        }
        let fill_end = prefix_len.saturating_sub(HASH_READ_SIZE);
        let mls = params.min_match.clamp(3, 6);
        self.finder.update_tree(frame, fill_end, prefix_len, mls);
        // Dict-load path: after `ZSTD_updateTree`, nextToUpdate is reset to (iend - base).
        self.finder.set_next_to_update_c_referential(prefix_len + 2);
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
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    btopt_sequences_frame(
        data,
        0,
        data.len(),
        params,
        opt_level,
        &mut BtOptShared::new(params),
        None,
    )
}

/// Frame-persistent BtOpt/BtUltra variant: the finder (hash/chain tables,
/// nextToUpdate), entropy stats and rep history persist across blocks of a
/// frame; only the per-block LDM store and price table are rebuilt. `data`
/// is the full window slice; `block_start`/`block_end` are window-relative.
pub(crate) fn btopt_sequences_frame(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    opt_level: i32,
    shared: &mut BtOptShared,
    enable_ldm: Option<bool>,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let mut opt = PriceTable::new();
    let ldm_store = ldm_store_for(
        data,
        block_start,
        block_end,
        params,
        &mut shared.ldm_state,
        enable_ldm,
    )?;
    let mut run = RunOptCtx {
        data,
        block_start,
        block_end,
        params,
        opt_level,
        opt: &mut opt,
        state: &mut shared.state,
        finder: &mut shared.finder,
        rep: &mut shared.rep,
        ldm_store,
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
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    btultra2_sequences_frame(
        data,
        0,
        data.len(),
        params,
        &mut BtOptShared::new(params),
        None,
    )
}

/// Frame-persistent `BtUltra2` variant. The stats-seeding pass runs only when
/// the frame is fresh (no data processed yet, no LDM) and the block is larger
/// than 8 bytes.
pub(crate) fn btultra2_sequences_frame(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    shared: &mut BtOptShared,
    enable_ldm: Option<bool>,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    const PREDEF_THRESHOLD: usize = 8;
    let curr = block_start + 2 + shared.finder.base_shift();
    let next = shared.finder.next_to_update();
    if curr > next + 384 {
        let skip = curr.saturating_sub(next + 384).min(192);
        shared.finder.set_next_to_update_c_referential(curr - skip);
    }
    let mut opt = PriceTable::new();
    let ldm_store = ldm_store_for(
        data,
        block_start,
        block_end,
        params,
        &mut shared.ldm_state,
        enable_ldm,
    )?;
    // Mirror C ZSTD_compressBlock_btultra2: first block, no ldm, no dictionary,
    // start of frame (curr == window.dictLimit), and a srcSize large enough to
    // employ default stats. `curr == dictLimit` ⟺ block_start == 0 && base_shift == 0;
    // dictLimit == lowLimit ⟺ window_low_limit == 2 (no prefix/load yet).
    let frame_fresh = shared.state.is_fresh()
        && ldm_store.is_none()
        && block_start == 0
        && shared.finder.base_shift() == 0
        && shared.window_low_limit == 2;
    if frame_fresh && (block_end - block_start) > PREDEF_THRESHOLD {
        // mirror ZSTD_initStats_ultra: seed the entropy stats with a throwaway
        // pass, keeping the state and the finder, then apply the four window
        // mutations (base -= srcSize; dictLimit += srcSize; lowLimit =
        // dictLimit; nextToUpdate = dictLimit). The seed pass's own sequence
        // store is discarded (run_opt returns it, and it is dropped here).
        let mut tmp_rep = shared.rep;
        let seed_store = ldm_store.clone();
        let src_size = block_end - block_start;
        let mut run = RunOptCtx {
            data,
            block_start,
            block_end,
            params,
            opt_level: 2,
            opt: &mut opt,
            state: &mut shared.state,
            finder: &mut shared.finder,
            rep: &mut tmp_rep,
            ldm_store: seed_store,
        };
        let _ = run_opt(&mut run)?;
        shared.finder.apply_init_stats_mutations(src_size);
        // window.lowLimit = window.dictLimit (C referential).
        shared.window_low_limit = shared.finder.base_shift() + 2;
    }
    let mut run = RunOptCtx {
        data,
        block_start,
        block_end,
        params,
        opt_level: 2,
        opt: &mut opt,
        state: &mut shared.state,
        finder: &mut shared.finder,
        rep: &mut shared.rep,
        ldm_store,
    };
    run_opt(&mut run)
}

/// Generates the LDM raw sequence store for a block when `ZSTD_resolveEnableLdm`
/// says LDM is enabled (`strategy >= BtOpt && windowLog >= 27`); otherwise None.
/// The `LdState` hash table persists across blocks (window-relative entries);
/// only the store is rebuilt per block.
fn ldm_store_for(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    ldm_state: &mut LdState,
    enable_ldm: Option<bool>,
) -> Result<Option<RawSeqStore>, Error> {
    let enabled =
        enable_ldm.unwrap_or_else(|| resolve_enable_ldm(params.strategy, params.window_log));
    if !enabled {
        return Ok(None);
    }
    let ldm_params = LdmParams::new(params);
    let src_size = block_end - block_start;
    // mirror `ZSTD_ldm_getMaxNbSeq`: srcSize / minMatchLength
    let capacity = src_size / ldm_params.min_match_length as usize;
    let mut store = RawSeqStore::new(capacity);
    generate_sequences(
        ldm_state,
        &mut store,
        &ldm_params,
        data,
        block_start,
        block_end,
    )?;
    Ok(Some(store))
}

/// Context for the `fix current position with one literal` block.
struct LiteralFixCtx<'a> {
    opt: &'a mut PriceTable,
    data: &'a [u8],
    state: &'a OptPriceState,
    opt_level: i32,
    cur: usize,
    inr: usize,
    iend: usize,
}

/// Mirrors the `fix current position with one literal` improvement block.
/// Returns the possibly-extended `last_pos`.
fn fix_with_one_literal(ctx: &mut LiteralFixCtx<'_>, last_pos: u32) -> u32 {
    let opt = &mut *ctx.opt;
    let state = ctx.state;
    let opt_level = ctx.opt_level;
    let cur = ctx.cur;
    let inr = ctx.inr;
    let iend = ctx.iend;
    let data = ctx.data;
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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        if last_pos < (cur + 1) as u32 {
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

/// Context for the forward-pass loop of the noDict opt block.
struct ForwardCtx<'a> {
    opt: &'a mut PriceTable,
    state: &'a OptPriceState,
    data: &'a [u8],
    finder: &'a mut BtOptFinder,
    opt_ldm: &'a mut OptLdm,
    block_start: usize,
    ip: usize,
    iend: usize,
    ilimit: usize,
    sufficient_len: u32,
    min_match: u32,
    mls: u32,
    opt_level: i32,
    last_pos: u32,
}

struct ForwardMatchSearchCtx<'a> {
    opt: &'a mut PriceTable,
    finder: &'a mut BtOptFinder,
    opt_ldm: &'a mut OptLdm,
    data: &'a [u8],
    inr: usize,
    iend: usize,
    block_start: usize,
    min_match: u32,
    mls: u32,
}

fn search_matches(ctx: &mut ForwardMatchSearchCtx<'_>, cur: usize) -> Vec<Match> {
    let opt = &mut *ctx.opt;
    let finder = &mut *ctx.finder;
    let opt_ldm = &mut *ctx.opt_ldm;
    let ll0_cur = u32::from(opt.stretch(cur).litlen == 0);
    let matches_cur = finder.get_all_matches(&mut MatchSearchCtx::new(
        ctx.data,
        ctx.inr,
        ctx.iend,
        opt.stretch(cur).rep,
        ll0_cur,
        ctx.min_match,
        ctx.mls,
    ));
    let mut matches_cur: Vec<Match> = matches_cur
        .into_iter()
        .map(|m| Match {
            off: m.off,
            len: m.len,
        })
        .collect();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    opt_ldm_process_match_candidate(
        opt_ldm,
        &mut matches_cur,
        (ctx.inr - ctx.block_start) as u32,
        (ctx.iend - ctx.inr) as u32,
        ctx.min_match,
    );
    matches_cur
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
        let goto_last_pos = (cur + longest_ml as usize) as u32;
        return Some((stretch, goto_last_pos));
    }
    None
}

/// Mirrors the forward pass: iterates `cur` from 1 while `cur <= last_pos`,
/// updating prices and rep history for each current position.
fn forward_pass(ctx: &mut ForwardCtx<'_>) -> ForwardOutcome {
    let opt = &mut *ctx.opt;
    let state = ctx.state;
    let data = ctx.data;
    let finder = &mut *ctx.finder;
    let opt_ldm = &mut *ctx.opt_ldm;
    let block_start = ctx.block_start;
    let ip = ctx.ip;
    let iend = ctx.iend;
    let ilimit = ctx.ilimit;
    let sufficient_len = ctx.sufficient_len;
    let min_match = ctx.min_match;
    let mls = ctx.mls;
    let opt_level = ctx.opt_level;
    let mut last_pos = ctx.last_pos;
    let mut cur = 1usize;
    let mut goto_shortest_path = false;
    let mut goto_last_stretch: Option<Stretch> = None;
    let mut goto_last_pos = 0u32;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    while cur as u32 <= last_pos {
        let inr = ip + cur;

        last_pos = fix_with_one_literal(
            &mut LiteralFixCtx {
                opt,
                data,
                state,
                opt_level,
                cur,
                inr,
                iend,
            },
            last_pos,
        );
        update_rep_for_confirmed_stretch(opt, cur);

        // last match must start at a minimum distance of 8 from the end
        if inr > ilimit {
            cur += 1;
            continue;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        if cur as u32 == last_pos {
            break;
        }
        // early update abort (optLevel 0 only)
        if opt_level == 0
            && opt.stretch(cur + 1).price <= opt.stretch(cur).price + BITCOST_MULTIPLIER / 2
        {
            cur += 1;
            continue;
        }

        let matches_cur = search_matches(
            &mut ForwardMatchSearchCtx {
                opt,
                finder,
                opt_ldm,
                data,
                inr,
                iend,
                block_start,
                min_match,
                mls,
            },
            cur,
        );
        if matches_cur.is_empty() {
            cur += 1;
            continue;
        }

        if let Some((stretch, goto_pos)) =
            maybe_goto_last(&matches_cur, cur, ip, iend, sufficient_len)
        {
            goto_last_stretch = Some(stretch);
            goto_last_pos = goto_pos;
            goto_shortest_path = true;
            break;
        }

        last_pos = opt.set_match_prices(cur, &matches_cur, min_match, state, opt_level, last_pos);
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
struct OptCtx<'a> {
    data: &'a [u8],
    block_start: usize,
    opt: &'a mut PriceTable,
    state: &'a mut OptPriceState,
    finder: &'a mut BtOptFinder,
    rep: &'a mut RepStartType,
    opt_ldm: OptLdm,
    sequences: Vec<CompressSeq>,
    literals: Vec<u8>,
    anchor: usize,
    ip: usize,
    iend: usize,
    ilimit: usize,
    sufficient_len: u32,
    min_match: u32,
    mls: u32,
    opt_level: i32,
}

impl OptCtx<'_> {
    /// Finds the first match for the current position and initializes opt[0].
    /// Returns `Some((litlen, matches))` or `None` when ip advanced past the
    /// unmatchable region (no match found) — the caller must `continue`.
    fn find_first_match(&mut self) -> Option<(u32, Vec<Match>)> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let litlen = (self.ip - self.anchor) as u32;
        let ll0 = u32::from(litlen == 0);
        let matches_found = self.finder.get_all_matches(&mut MatchSearchCtx::new(
            self.data,
            self.ip,
            self.iend,
            *self.rep,
            ll0,
            self.min_match,
            self.mls,
        ));
        let mut matches: Vec<Match> = matches_found
            .into_iter()
            .map(|m| Match {
                off: m.off,
                len: m.len,
            })
            .collect();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        opt_ldm_process_match_candidate(
            &mut self.opt_ldm,
            &mut matches,
            (self.ip - self.block_start) as u32,
            (self.iend - self.ip) as u32,
            self.min_match,
        );
        if matches.is_empty() {
            self.ip += 1;
            return None;
        }
        self.opt.stretch_mut(0).mlen = 0;
        self.opt.stretch_mut(0).litlen = litlen;
        self.opt.stretch_mut(0).price = self
            .state
            .lit_length_price(litlen, self.opt_level)
            .cast_signed();
        self.opt.stretch_mut(0).rep = *self.rep;
        Some((litlen, matches))
    }

    /// Large-match fast path: immediate encoding without a forward pass.
    /// Returns `true` when the stretch was already emitted.
    fn handle_large_match(&mut self, matches: &[Match]) -> Result<bool, Error> {
        let max_ml = matches[matches.len() - 1].len;
        let max_off_base = matches[matches.len() - 1].off;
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
        emit_sequences(
            &mut EmitSeqCtx {
                opt: &mut *self.opt,
                state: &mut *self.state,
                sequences: &mut self.sequences,
                literals: &mut self.literals,
                data: self.data,
                anchor: &mut self.anchor,
                ip: &mut self.ip,
                opt_level: self.opt_level,
            },
            last_stretch,
            cur,
            last_pos,
        )?;
        Ok(true)
    }

    /// Normal path: initialize opt[0], run the forward pass, then emit.
    fn normal_path(&mut self, litlen: u32, matches: &[Match]) -> Result<(), Error> {
        self.opt.init_first_stretch(
            litlen,
            self.state,
            self.opt_level,
            self.min_match,
            *self.rep,
        );
        let last_pos =
            self.opt
                .set_initial_match_prices(matches, self.min_match, self.state, self.opt_level);

        let outcome = forward_pass(&mut ForwardCtx {
            opt: &mut *self.opt,
            state: &*self.state,
            data: self.data,
            finder: &mut *self.finder,
            opt_ldm: &mut self.opt_ldm,
            block_start: self.block_start,
            ip: self.ip,
            iend: self.iend,
            ilimit: self.ilimit,
            sufficient_len: self.sufficient_len,
            min_match: self.min_match,
            mls: self.mls,
            opt_level: self.opt_level,
            last_pos,
        });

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
            emit_sequences(
                &mut EmitSeqCtx {
                    opt: &mut *self.opt,
                    state: &mut *self.state,
                    sequences: &mut self.sequences,
                    literals: &mut self.literals,
                    data: self.data,
                    anchor: &mut self.anchor,
                    ip: &mut self.ip,
                    opt_level: self.opt_level,
                },
                last_stretch,
                cur,
                last_pos,
            )?;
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

        emit_sequences(
            &mut EmitSeqCtx {
                opt: &mut *self.opt,
                state: &mut *self.state,
                sequences: &mut self.sequences,
                literals: &mut self.literals,
                data: self.data,
                anchor: &mut self.anchor,
                ip: &mut self.ip,
                opt_level: self.opt_level,
            },
            last_stretch,
            if last_stretch.litlen == 0 {
                cur
            } else {
                cur.saturating_sub(last_stretch.litlen as usize)
            },
            outcome.last_pos,
        )?;
        Ok(())
    }

    /// The `while ip < ilimit` loop.
    fn run(&mut self) -> Result<(), Error> {
        while self.ip < self.ilimit {
            let Some((litlen, matches)) = self.find_first_match() else {
                continue;
            };
            if self.handle_large_match(&matches)? {
                continue;
            }
            self.normal_path(litlen, &matches)?;
        }
        self.literals
            .extend_from_slice(&self.data[self.anchor..self.iend]);
        Ok(())
    }
}

/// Bundled inputs for C `ZSTD_compressBlock_opt_generic`.
struct RunOptCtx<'a> {
    data: &'a [u8],
    block_start: usize,
    block_end: usize,
    params: &'a CParams,
    opt_level: i32,
    opt: &'a mut PriceTable,
    state: &'a mut OptPriceState,
    finder: &'a mut BtOptFinder,
    rep: &'a mut RepStartType,
    ldm_store: Option<RawSeqStore>,
}

/// Mirrors C `ZSTD_compressBlock_opt_generic`.
fn run_opt(ctx: &mut RunOptCtx<'_>) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let data = ctx.data;
    let block_start = ctx.block_start;
    let block_end = ctx.block_end;
    let params = ctx.params;
    let opt_level = ctx.opt_level;
    let opt = &mut *ctx.opt;
    let state = &mut *ctx.state;
    let finder = &mut *ctx.finder;
    let rep = &mut *ctx.rep;
    let ldm_store = ctx.ldm_store.take();
    let iend = block_end;
    let ilimit = iend.saturating_sub(8);
    let mls = params.min_match.clamp(3, 6);
    let min_match = if params.min_match == 3 { 3 } else { 4 };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    let sufficient_len = params.target_length.min((ZSTD_OPT_NUM - 1) as u32);

    state.rescale_freqs(&data[block_start..block_end], opt_level);
    state.set_base_prices(opt_level);

    let mut opt_ldm = OptLdm::new();
    if let Some(store) = ldm_store {
        opt_ldm.seq_store = store;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "block positions and lens are < 2^24 (128 KiB blocks)"
    )]
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 0, (iend - block_start) as u32);

    let ip = if block_start == 0 {
        block_start + 1
    } else {
        block_start
    };

    let mut ctx = OptCtx {
        data,
        block_start,
        opt,
        state,
        finder,
        rep,
        opt_ldm,
        sequences: Vec::new(),
        literals: Vec::new(),
        anchor: block_start,
        ip,
        iend,
        ilimit,
        sufficient_len,
        min_match,
        mls,
        opt_level,
    };
    ctx.run()?;
    Ok((ctx.literals, ctx.sequences))
}

/// Context for the `_shortestPath` save phase: the stores, the anchor/ip
/// cursors and the entropy stats that the save loop updates.
struct EmitSeqCtx<'a> {
    opt: &'a mut PriceTable,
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
    ctx: &mut EmitSeqCtx<'_>,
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
mod tests {
    use super::*;
    use crate::compress::parity_fixtures::fill_deterministic;
    use crate::parameters::Strategy;
    use crate::test_util::{
        assert_expected_literals, assert_seqs_match, assert_stored_literals, parse_fixture,
    };

    fn w17_params() -> CParams {
        CParams {
            window_log: 17,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: Strategy::BtOpt,
        }
    }

    const SEQ_FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/btopt/btopt-seq-w17.txt"
    ));

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btopt_sequences_match_c_reference_fixture() {
        let params = w17_params();
        let data = fill_deterministic(131_072);

        let parsed = parse_fixture(SEQ_FIXTURE);

        let (literals, sequences) =
            btopt_sequences(&data, &params, 0).expect("btopt should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);
        if let Some(n) = parsed.nb_seq {
            assert_eq!(
                sequences.len(),
                n as usize,
                "sequence count must match fixture nbSeq"
            );
        }

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btopt_sequences_with_ldm_enabled_smoke() {
        // window_log >= 27 with BtOpt enables LDM (ZSTD_resolveEnableLdm).
        let params = CParams {
            window_log: 27,
            ..w17_params()
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let data: Vec<u8> = (0..131_072usize).map(|i| (i / 64) as u8).collect();

        let (literals, sequences) =
            btopt_sequences(&data, &params, 0).expect("btopt with LDM should succeed");
        // literals + matches must cover the whole block
        let lit_sum: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        let match_sum: usize = sequences.iter().map(|s| s.match_length as usize).sum();
        let consumed = lit_sum + match_sum;
        let final_literals = literals.len() - lit_sum;
        assert_eq!(consumed + final_literals, data.len());
        assert!(
            !sequences.is_empty(),
            "LDM-enabled btopt should emit sequences"
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btultra_sequences_match_c_reference_fixture() {
        let params = CParams {
            strategy: Strategy::BtUltra,
            ..w17_params()
        };
        let data = fill_deterministic(131_072);

        let fixture = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/btultra/btultra-seq-w17.txt"
        ));

        let parsed = parse_fixture(fixture);

        let (literals, sequences) =
            btopt_sequences(&data, &params, 2).expect("btultra should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btultra2_sequences_match_c_reference_fixture() {
        let params = CParams {
            strategy: Strategy::BtUltra2,
            ..w17_params()
        };
        let data = fill_deterministic(131_072);

        let fixture = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/btultra2/btultra2-seq-w17.txt"
        ));

        let parsed = parse_fixture(fixture);

        let (literals, sequences) =
            btultra2_sequences(&data, &params).expect("btultra2 should succeed");

        assert_seqs_match(&sequences, &parsed.expected_seqs);

        assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
        assert_stored_literals(&sequences, &parsed.litbytes);
    }

    fn w27_two_block_data() -> Vec<u8> {
        // 2 blocks of 1024 bytes: repeated 64-byte period, identical intra-block structure
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test helper values fit in the target type"
        )]
        (0..2048usize).map(|i| (i % 64) as u8).collect()
    }

    fn w27_btopt_params() -> CParams {
        CParams {
            window_log: 27,
            ..w17_params()
        }
    }

    fn two_block_params(strategy: Strategy) -> CParams {
        CParams {
            strategy,
            ..w27_btopt_params()
        }
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btopt_block1_first_sequence_has_zero_litlen() {
        let params = two_block_params(Strategy::BtOpt);
        let data = w27_two_block_data();
        let mut shared = BtOptShared::new(&params);
        let _ = btopt_sequences_frame(&data, 0, 1024, &params, 0, &mut shared, None)
            .expect("block 0 should succeed");
        let (_literals, sequences) =
            btopt_sequences_frame(&data, 1024, 2048, &params, 0, &mut shared, None)
                .expect("block 1 should succeed");
        assert!(
            !sequences.is_empty(),
            "block 1 should emit at least one sequence"
        );
        assert_eq!(
            sequences[0].literals_length, 0,
            "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btultra_block1_first_sequence_has_zero_litlen() {
        let params = two_block_params(Strategy::BtUltra);
        let data = w27_two_block_data();
        let mut shared = BtOptShared::new(&params);
        let _ = btopt_sequences_frame(&data, 0, 1024, &params, 2, &mut shared, None)
            .expect("block 0 should succeed");
        let (_literals, sequences) =
            btopt_sequences_frame(&data, 1024, 2048, &params, 2, &mut shared, None)
                .expect("block 1 should succeed");
        assert!(
            !sequences.is_empty(),
            "block 1 should emit at least one sequence"
        );
        assert_eq!(
            sequences[0].literals_length, 0,
            "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn btultra2_block1_first_sequence_has_zero_litlen() {
        let params = two_block_params(Strategy::BtUltra2);
        let data = w27_two_block_data();
        let mut shared = BtOptShared::new(&params);
        let _ = btultra2_sequences_frame(&data, 0, 1024, &params, &mut shared, None)
            .expect("block 0 should succeed");
        let (_literals, sequences) =
            btultra2_sequences_frame(&data, 1024, 2048, &params, &mut shared, None)
                .expect("block 1 should succeed");
        assert!(
            !sequences.is_empty(),
            "block 1 should emit at least one sequence"
        );
        assert_eq!(
            sequences[0].literals_length, 0,
            "block 1 first sequence must start with litlen == 0 (C: ip starts at istart, only advances when ip == prefixStart)"
        );
    }
    /// Block 256 of the LDM frame (seed 0x5EED, windowLog 27, level 17).
    /// The rustdz port targets the single-threaded path (per-block LDM,
    /// mirror of `ZSTD_buildSeqStore`), whose ground truth (C reference,
    /// nbWorkers=0) for block 256 is 32 sequences / 32 stored literals /
    /// 4 trailing literal bytes. The multithreaded golden fixture (nbWorkers=1)
    /// uses job-level LDM and yields 32 sequences / 30 stored literals /
    /// 4 trailing literal bytes; that divergence is reported by the
    /// byte-exact `ldm_parity` test.
    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn ldm_block256_final_stretch_matches_golden_split() {
        let data = fill_deterministic(68 * 1024 * 1024);
        let params = CParams {
            window_log: 27,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy: Strategy::BtOpt,
        };
        let block_size = 131_072usize;
        let start = 256 * block_size;
        let end = (start + block_size).min(data.len());
        let mut shared = BtOptShared::new(&params);
        // replay blocks 0..255 (frame-persistent state), then run block 256
        for b in 0..256 {
            let s = b * block_size;
            let e = (s + block_size).min(data.len());
            btopt_sequences_frame(&data, s, e, &params, 0, &mut shared, None)
                .expect("replay block");
        }
        let (literals, sequences) =
            btopt_sequences_frame(&data, start, end, &params, 0, &mut shared, None)
                .expect("block 256");
        let stored: u32 = sequences.iter().map(|s| s.literals_length).sum();
        let trailing = literals.len() - stored as usize;
        assert_eq!(sequences.len(), 32, "32 sequences");
        assert_eq!(
            stored, 32,
            "stored literals must be 32 (single-threaded C), got {stored}"
        );
        assert_eq!(
            trailing, 4,
            "4 trailing literal bytes (single-threaded C), got {trailing}"
        );
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn ldm_override_controls_store() {
        // Default off (BtOpt, window 20): explicit true enables LDM.
        let params = CParams {
            window_log: 20,
            ..w17_params()
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "block positions and lens are < 2^24 (128 KiB blocks)"
        )]
        let data: Vec<u8> = (0..4096usize).map(|i| (i / 37) as u8).collect();
        let mut shared = BtOptShared::new(&params);
        let store = ldm_store_for(
            &data,
            0,
            data.len(),
            &params,
            &mut shared.ldm_state,
            Some(true),
        )
        .expect("ldm_store_for");
        assert!(store.is_some(), "explicit enable must build an LDM store");
        let store = ldm_store_for(
            &data,
            0,
            data.len(),
            &params,
            &mut shared.ldm_state,
            Some(false),
        )
        .expect("ldm_store_for");
        assert!(store.is_none(), "explicit disable must skip the LDM store");

        // Default on (BtUltra2, window 31): explicit false disables LDM.
        let params_on = CParams {
            strategy: Strategy::BtUltra2,
            window_log: 31,
            ..w17_params()
        };
        let mut shared = BtOptShared::new(&params_on);
        let store = ldm_store_for(
            &data,
            0,
            data.len(),
            &params_on,
            &mut shared.ldm_state,
            Some(false),
        )
        .expect("ldm_store_for");
        assert!(
            store.is_none(),
            "explicit disable must skip a default-enabled LDM"
        );
        let store = ldm_store_for(
            &data,
            0,
            data.len(),
            &params_on,
            &mut shared.ldm_state,
            None,
        )
        .expect("ldm_store_for");
        assert!(store.is_some(), "internal default must build an LDM store");
    }
}
