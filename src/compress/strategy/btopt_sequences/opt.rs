use super::emit::{EmitSeqCtx, emit_sequences};
use crate::common::RepStartType;
use crate::compress::consts::ZSTD_OPT_NUM;
use crate::compress::ldm::{
    OptLdm, RawSeqStore, opt_get_next_match_and_update_seq_store, opt_ldm_process_match_candidate,
    opt_ldm_skip_raw_seq_store_bytes,
};
use crate::compress::params::MinMatch::{MinMatch3, MinMatch6};
use crate::compress::params::{CParams, MinMatch};
use crate::compress::sequences::{CompressSeq, update_rep};
use crate::compress::strategy::btopt_finder::{BtOptFinder, MatchSearchCtx, MatchSearchInput};
use crate::compress::strategy::btopt_price::{
    Match, OptPriceState, PriceTable, Stretch, literal_price, ll_inc_price,
};
use crate::error::Error;

const BITCOST_MULTIPLIER: i32 = 1 << 8;

/// Mirrors C `ZSTD_newRep` (`zstd_compress_internal.h`): returns the updated
/// history (copy + update).
const fn new_rep(mut rep: RepStartType, off_base: u32, ll0: u32) -> RepStartType {
    update_rep(&mut rep, off_base, ll0);
    rep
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
pub(crate) struct RunOptCtx<'a, 'b> {
    pub(crate) data: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) prefix_len: usize,
    pub(crate) dict_prefix: bool,
    pub(crate) params: &'a CParams,
    pub(crate) opt_level: i32,
    pub(crate) opt: &'a mut PriceTable<'b>,
    pub(crate) state: &'a mut OptPriceState,
    pub(crate) finder: &'a mut BtOptFinder,
    pub(crate) rep: &'a mut RepStartType,
    pub(crate) ldm_store: &'a mut RawSeqStore,
    pub(crate) matches: &'a mut Vec<Match>,
    pub(crate) literals: &'a mut Vec<u8>,
    pub(crate) sequences: &'a mut Vec<CompressSeq>,
}

/// Mirrors C `ZSTD_compressBlock_opt_generic`.
pub(crate) fn run_opt(ctx: &mut RunOptCtx<'_, '_>) -> Result<(), Error> {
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
