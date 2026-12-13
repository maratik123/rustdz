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
#![expect(
    clippy::cast_possible_truncation,
    reason = "block positions and lengths are < 2^24 (128 KiB blocks)"
)]

//! Contract mirrors `btlazy2_sequences`: `(literals, sequences)` where
//! `literals` is the concatenation of every stored sequence's literal run
//! plus the final `data[anchor..iend]` run, and each `CompressSeq` carries
//! the raw C `offBase` (1..3 for repcodes, `offset + 3` for plain offsets).

use super::btopt_finder::BtOptFinder;
use super::btopt_price::{
    Match, OptPriceState, PriceTable, REP_START, Stretch, ZSTD_OPT_NUM, literal_price, ll_inc_price,
};
use super::greedy::REP_NUM;
use super::ldm::{
    LdState, LdmParams, OptLdm, RawSeqStore, generate_sequences,
    opt_get_next_match_and_update_seq_store, opt_ldm_process_match_candidate, resolve_enable_ldm,
};
use super::params::CParams;
use super::sequences::CompressSeq;
use crate::error::Error;

const BITCOST_MULTIPLIER: i32 = 1 << 8;

/// Mirrors C `ZSTD_updateRep` (`zstd_compress_internal.h`): updates the
/// offset history in place. `offBase` uses `ZSTD_storeSeq()` sumtype format
/// (repcode 1..3, or `offset + REP_NUM`).
const fn update_rep(rep: &mut [u32; 3], off_base: u32, ll0: u32) {
    if off_base > REP_NUM {
        // full offset
        rep[2] = rep[1];
        rep[1] = rep[0];
        rep[0] = off_base - REP_NUM;
    } else {
        // repcode
        let rep_code = off_base - 1 + ll0;
        if rep_code > 0 {
            let current_offset = if rep_code == REP_NUM {
                rep[0].wrapping_sub(1)
            } else {
                rep[rep_code as usize]
            };
            rep[2] = if rep_code >= 2 { rep[1] } else { rep[2] };
            rep[1] = rep[0];
            rep[0] = current_offset;
        }
    }
}

/// Mirrors C `ZSTD_newRep` (`zstd_compress_internal.h`): returns the updated
/// history (copy + update).
const fn new_rep(rep: [u32; 3], off_base: u32, ll0: u32) -> [u32; 3] {
    let mut new_reps = rep;
    update_rep(&mut new_reps, off_base, ll0);
    new_reps
}

/// Frame-persistent `BtOpt` state, mirrored from the C reference's frame-level
/// `matchState` (finder tables, nextToUpdate, entropy stats, rep codes, LDM
/// hash state). Only per-block stores/tables are rebuilt.
pub(crate) struct BtOptShared {
    pub(crate) finder: BtOptFinder,
    pub(crate) state: OptPriceState,
    pub(crate) rep: [u32; 3],
    pub(crate) ldm_state: LdState,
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
        }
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
    let mut shared = BtOptShared::new(params);
    btopt_sequences_frame(data, 0, data.len(), params, opt_level, &mut shared, None)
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
    btopt_sequences_frame_inner(
        data,
        block_start,
        block_end,
        params,
        opt_level,
        shared,
        enable_ldm,
    )
}

fn btopt_sequences_frame_inner(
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
    run_opt(
        data,
        block_start,
        block_end,
        params,
        opt_level,
        &mut opt,
        &mut shared.state,
        &mut shared.finder,
        &mut shared.rep,
        ldm_store,
    )
}

/// `BtUltra2` (`ZSTD_compressBlock_btultra2`): same opt parser as `BtUltra`
/// (optLevel 2), preceded by a stats-seeding pass (`ZSTD_initStats_ultra`)
/// when the frame is fresh (stats empty, no ldm, no dictionary, start of
/// frame, srcSize > 8). The seeding pass regenerates the entropy stats and
/// is discarded; only the entropy stats survive into the real pass, which
/// rebuilds its history from scratch (`resetSeqStore` + dropped tables).
#[cfg(test)]
pub(crate) fn btultra2_sequences(
    data: &[u8],
    params: &CParams,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let mut shared = BtOptShared::new(params);
    btultra2_sequences_frame(data, 0, data.len(), params, &mut shared, None)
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
    let mut opt = PriceTable::new();
    let ldm_store = ldm_store_for(
        data,
        block_start,
        block_end,
        params,
        &mut shared.ldm_state,
        enable_ldm,
    )?;
    let frame_fresh = shared.state.is_fresh() && ldm_store.is_none() && block_start == 0;
    if frame_fresh && (block_end - block_start) > PREDEF_THRESHOLD {
        // mirror ZSTD_initStats_ultra: seed the entropy stats with a throwaway
        // pass, keeping only the stats, then drop the finder history.
        let mut tmp_rep = shared.rep;
        let seed_store = ldm_store.clone();
        let _ = run_opt(
            data,
            block_start,
            block_end,
            params,
            2,
            &mut opt,
            &mut shared.state,
            &mut shared.finder,
            &mut tmp_rep,
            seed_store,
        )?;
        // the real pass forgets the first-scan history, keeping only stats
        shared.finder = BtOptFinder::new(params);
    }
    run_opt(
        data,
        block_start,
        block_end,
        params,
        2,
        &mut opt,
        &mut shared.state,
        &mut shared.finder,
        &mut shared.rep,
        ldm_store,
    )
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

#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C reference structure one-to-one"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors C ZSTD_compressBlock_opt_generic argument set"
)]
fn run_opt(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    opt_level: i32,
    opt: &mut PriceTable,
    state: &mut OptPriceState,
    finder: &mut BtOptFinder,
    rep: &mut [u32; 3],
    ldm_store: Option<RawSeqStore>,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    let iend = block_end;
    let ilimit = iend.saturating_sub(8);
    let mls = params.min_match.clamp(3, 6);
    let min_match = if params.min_match == 3 { 3 } else { 4 };
    let sufficient_len = params.target_length.min((ZSTD_OPT_NUM - 1) as u32);

    state.rescale_freqs(data, opt_level);
    state.set_base_prices(opt_level);

    let mut opt_ldm = OptLdm::new();
    if let Some(store) = ldm_store {
        opt_ldm.seq_store = store;
    }
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 0, (iend - block_start) as u32);

    let mut sequences = Vec::new();
    let mut literals = Vec::new();

    // Mirror C: ip starts at istart (== prefixStart == base + dictLimit) and
    // only advances by one when ip == prefixStart — i.e. only when the block
    // start equals the window base (block 0 of a fresh frame).
    let mut ip = if block_start == 0 {
        block_start + 1
    } else {
        block_start
    };
    let mut anchor = block_start;

    while ip < ilimit {
        // find first match
        let litlen = (ip - anchor) as u32;
        let ll0 = u32::from(litlen == 0);
        let matches_found = finder.get_all_matches(data, ip, iend, *rep, ll0, min_match, mls);
        let mut matches: Vec<Match> = matches_found
            .into_iter()
            .map(|m| Match {
                off: m.off,
                len: m.len,
            })
            .collect();
        opt_ldm_process_match_candidate(
            &mut opt_ldm,
            &mut matches,
            (ip - block_start) as u32,
            (iend - ip) as u32,
            min_match,
        );
        if matches.is_empty() {
            ip += 1;
            continue;
        }
        // initialize opt[0] (stretch: match with litlen literals before it)
        opt.stretch_mut(0).mlen = 0;
        opt.stretch_mut(0).litlen = litlen;
        opt.stretch_mut(0).price = state.lit_length_price(litlen, opt_level).cast_signed();
        opt.stretch_mut(0).rep = *rep;

        // large match -> immediate encoding
        let max_ml = matches[matches.len() - 1].len;
        let max_off_base = matches[matches.len() - 1].off;
        if max_ml > sufficient_len {
            let last_stretch = Stretch {
                price: 0,
                off: max_off_base,
                mlen: max_ml,
                litlen: 0,
                rep: [0, 0, 0],
            };
            let cur = 0usize;
            let last_pos = max_ml;

            // history update (litlen == 0 -> newReps from confirmed stretch)
            *rep = new_rep(
                opt.stretch(0).rep,
                last_stretch.off,
                u32::from(opt.stretch(0).litlen == 0),
            );

            emit_sequences(
                &mut *opt,
                &mut *state,
                &mut sequences,
                &mut literals,
                data,
                &mut anchor,
                &mut ip,
                last_stretch,
                cur,
                last_pos,
                opt_level,
            )?;
            continue;
        }

        // set prices for first matches starting position == 0
        opt.init_first_stretch(litlen, state, opt_level, min_match, *rep);
        let mut last_pos = opt.set_initial_match_prices(&matches, min_match, state, opt_level);

        // check further positions
        let mut cur = 1usize;
        let mut goto_shortest_path = false;
        let mut goto_last_stretch: Option<Stretch> = None;
        let mut goto_last_pos = 0u32;
        while cur as u32 <= last_pos {
            let inr = ip + cur;

            // Fix current position with one literal if cheaper
            let prev_match = opt.literal_step(cur, data[inr - 1], state, opt_level);
            // `with1literal` match+1-literal improvement (optLevel >= 1 only)
            if opt_level >= 1
                && let Some(prev_match) = prev_match
                && prev_match.litlen == 0
                && ll_inc_price(1, state, opt_level) < 0
                && inr < iend
            {
                {
                    let lit_len = opt.stretch(cur - 1).litlen + 1;
                    let lit_price_cur = literal_price(data[inr], state, opt_level).cast_signed();
                    let with1literal =
                        prev_match.price + lit_price_cur + ll_inc_price(1, state, opt_level);
                    let price_cur = opt.stretch(cur).price;
                    let with_more_literals =
                        price_cur + lit_price_cur + ll_inc_price(lit_len + 1, state, opt_level);
                    if with1literal < with_more_literals
                        && with1literal < opt.stretch(cur + 1).price
                    {
                        let prev = cur - prev_match.mlen as usize;
                        let prev_litlen = opt.stretch(prev).litlen;
                        let new_reps = new_rep(
                            opt.stretch(prev).rep,
                            prev_match.off,
                            u32::from(prev_litlen == 0),
                        );
                        {
                            let s = opt.stretch_mut(cur + 1);
                            s.mlen = prev_match.mlen;
                            s.off = prev_match.off;
                            s.litlen = 1;
                            s.rep = new_reps;
                            s.price = with1literal;
                        }
                        if last_pos < (cur + 1) as u32 {
                            last_pos = (cur + 1) as u32;
                        }
                    }
                }
            }

            // Offset history update (confirmed stretch)
            {
                let cur_litlen = opt.stretch(cur).litlen;
                if cur_litlen == 0 {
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

            // last match must start at a minimum distance of 8 from the end
            if inr > ilimit {
                cur += 1;
                continue;
            }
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

            let ll0_cur = u32::from(opt.stretch(cur).litlen == 0);

            let matches_cur = finder.get_all_matches(
                data,
                inr,
                iend,
                opt.stretch(cur).rep,
                ll0_cur,
                min_match,
                mls,
            );
            let mut matches_cur: Vec<Match> = matches_cur
                .into_iter()
                .map(|m| Match {
                    off: m.off,
                    len: m.len,
                })
                .collect();
            opt_ldm_process_match_candidate(
                &mut opt_ldm,
                &mut matches_cur,
                (inr - block_start) as u32,
                (iend - inr) as u32,
                min_match,
            );
            if matches_cur.is_empty() {
                cur += 1;
                continue;
            }

            let longest_ml = matches_cur[matches_cur.len() - 1].len;
            if longest_ml > sufficient_len
                || (cur + longest_ml as usize) >= ZSTD_OPT_NUM
                || (ip + cur + longest_ml as usize) >= iend
            {
                goto_last_stretch = Some(Stretch {
                    price: 0,
                    off: matches_cur[matches_cur.len() - 1].off,
                    mlen: longest_ml,
                    litlen: 0,
                    rep: [0, 0, 0],
                });
                goto_last_pos = (cur + longest_ml as usize) as u32;
                goto_shortest_path = true;
                break;
            }

            last_pos =
                opt.set_match_prices(cur, &matches_cur, min_match, state, opt_level, last_pos);
            cur += 1;
        }

        if goto_shortest_path {
            let last_stretch = goto_last_stretch.unwrap_or(Stretch {
                price: 0,
                off: 0,
                mlen: 0,
                litlen: 0,
                rep: [0, 0, 0],
            });
            let last_pos = goto_last_pos;
            // cur is the current position in the forward loop
            // history update
            *rep = new_rep(
                opt.stretch(cur).rep,
                last_stretch.off,
                u32::from(opt.stretch(cur).litlen == 0),
            );

            emit_sequences(
                &mut *opt,
                &mut *state,
                &mut sequences,
                &mut literals,
                data,
                &mut anchor,
                &mut ip,
                last_stretch,
                cur,
                last_pos,
                opt_level,
            )?;
            continue;
        }

        // normal end of forward pass
        let last_stretch = *opt.stretch(last_pos as usize);
        let cur = (last_pos as usize).saturating_sub(last_stretch.mlen as usize);

        if last_stretch.mlen == 0 {
            // no solution: all matches converted into literals
            ip += last_pos as usize;
            continue;
        }

        // history update
        if last_stretch.litlen == 0 {
            *rep = new_rep(
                opt.stretch(cur).rep,
                last_stretch.off,
                u32::from(opt.stretch(cur).litlen == 0),
            );
        } else {
            *rep = last_stretch.rep;
            // cur adjusted below
        }

        emit_sequences(
            &mut *opt,
            &mut *state,
            &mut sequences,
            &mut literals,
            data,
            &mut anchor,
            &mut ip,
            last_stretch,
            if last_stretch.litlen == 0 {
                cur
            } else {
                cur.saturating_sub(last_stretch.litlen as usize)
            },
            last_pos,
            opt_level,
        )?;
    }

    literals.extend_from_slice(&data[anchor..iend]);
    Ok((literals, sequences))
}

/// `_shortestPath` save phase: rewrites the price table into sequences
/// (storeStart..=storeEnd), emitting stored sequences and the final literals run.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors C _shortestPath save phase"
)]
fn emit_sequences(
    opt: &mut PriceTable,
    state: &mut OptPriceState,
    sequences: &mut Vec<CompressSeq>,
    literals: &mut Vec<u8>,
    data: &[u8],
    anchor: &mut usize,
    ip: &mut usize,
    last_stretch: Stretch,
    cur: usize,
    _last_pos: u32,
    opt_level: i32,
) -> Result<(), Error> {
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
    use super::super::params::Strategy;
    use super::super::parity_fixtures::fill_deterministic;
    use super::*;

    fn hex_decode(hex: &str) -> Vec<u8> {
        hex.as_bytes()
            .chunks(2)
            .filter_map(|pair| {
                let s = std::str::from_utf8(pair).ok()?;
                u8::from_str_radix(s, 16).ok()
            })
            .collect()
    }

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

    #[test]
    fn btopt_sequences_match_c_reference_fixture() {
        let params = w17_params();
        let data = fill_deterministic(131_072);

        let mut litbytes = String::new();
        let mut lastlitbytes = String::new();
        let mut expected_seqs = Vec::new();
        let mut expected_nb_seq = None;
        for line in SEQ_FIXTURE.lines() {
            let line = line.trim();
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = hex.to_string();
            } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
                lastlitbytes = hex.to_string();
            } else if let Some(v) = line.strip_prefix("nbSeq=") {
                expected_nb_seq = Some(v.parse().expect("nbSeq"));
            } else if let Some(rest) = line.strip_prefix("seq ") {
                let mut lit = 0u32;
                let mut off = 0u32;
                let mut ml = 0u32;
                for part in rest.split(' ') {
                    if let Some(v) = part.strip_prefix("lit=") {
                        lit = v.parse().expect("lit");
                    } else if let Some(v) = part.strip_prefix("off=") {
                        off = v.parse().expect("off");
                    } else if let Some(v) = part.strip_prefix("ml=") {
                        ml = v.parse().expect("ml");
                    }
                }
                expected_seqs.push((lit, off, ml));
            }
        }

        let (literals, sequences) =
            btopt_sequences(&data, &params, 0).expect("btopt should succeed");

        assert_eq!(
            sequences.len(),
            expected_seqs.len(),
            "sequence count must match the C reference"
        );
        if let Some(n) = expected_nb_seq {
            assert_eq!(
                sequences.len(),
                n,
                "sequence count must match fixture nbSeq"
            );
        }
        for (seq, &(lit, off, ml)) in sequences.iter().zip(expected_seqs.iter()) {
            assert_eq!(seq.literals_length, lit, "literals length");
            assert_eq!(seq.off_base, off, "offBase");
            assert_eq!(seq.match_length, ml, "match length");
        }

        let expected_lits = hex_decode(&litbytes);
        let mut expected_bytes = expected_lits.clone();
        expected_bytes.extend_from_slice(&hex_decode(&lastlitbytes));
        assert_eq!(
            literals, expected_bytes,
            "literal bytes (stored + final run)"
        );

        let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        assert_eq!(stored, expected_lits.len(), "stored literals byte count");
    }

    #[test]
    fn btopt_sequences_with_ldm_enabled_smoke() {
        // window_log >= 27 with BtOpt enables LDM (ZSTD_resolveEnableLdm).
        let params = CParams {
            window_log: 27,
            ..w17_params()
        };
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

        let mut litbytes = String::new();
        let mut lastlitbytes = String::new();
        let mut expected_seqs = Vec::new();
        for line in fixture.lines() {
            let line = line.trim();
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = hex.to_string();
            } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
                lastlitbytes = hex.to_string();
            } else if let Some(rest) = line.strip_prefix("seq ") {
                let mut lit = 0u32;
                let mut off = 0u32;
                let mut ml = 0u32;
                for part in rest.split(' ') {
                    if let Some(v) = part.strip_prefix("lit=") {
                        lit = v.parse().expect("lit");
                    } else if let Some(v) = part.strip_prefix("off=") {
                        off = v.parse().expect("off");
                    } else if let Some(v) = part.strip_prefix("ml=") {
                        ml = v.parse().expect("ml");
                    }
                }
                expected_seqs.push((lit, off, ml));
            }
        }

        let (literals, sequences) =
            btopt_sequences(&data, &params, 2).expect("btultra should succeed");

        assert_eq!(
            sequences.len(),
            expected_seqs.len(),
            "sequence count must match the C reference"
        );
        for (seq, &(lit, off, ml)) in sequences.iter().zip(expected_seqs.iter()) {
            assert_eq!(seq.literals_length, lit, "literals length");
            assert_eq!(seq.off_base, off, "offBase");
            assert_eq!(seq.match_length, ml, "match length");
        }

        let expected_lits = hex_decode(&litbytes);
        let mut expected_bytes = expected_lits.clone();
        expected_bytes.extend_from_slice(&hex_decode(&lastlitbytes));
        assert_eq!(
            literals, expected_bytes,
            "literal bytes (stored + final run)"
        );

        let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        assert_eq!(stored, expected_lits.len(), "stored literals byte count");
    }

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

        let mut litbytes = String::new();
        let mut lastlitbytes = String::new();
        let mut expected_seqs = Vec::new();
        for line in fixture.lines() {
            let line = line.trim();
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = hex.to_string();
            } else if let Some(hex) = line.strip_prefix("lastlitbytes=") {
                lastlitbytes = hex.to_string();
            } else if let Some(rest) = line.strip_prefix("seq ") {
                let mut lit = 0u32;
                let mut off = 0u32;
                let mut ml = 0u32;
                for part in rest.split(' ') {
                    if let Some(v) = part.strip_prefix("lit=") {
                        lit = v.parse().expect("lit");
                    } else if let Some(v) = part.strip_prefix("off=") {
                        off = v.parse().expect("off");
                    } else if let Some(v) = part.strip_prefix("ml=") {
                        ml = v.parse().expect("ml");
                    }
                }
                expected_seqs.push((lit, off, ml));
            }
        }

        let (literals, sequences) =
            btultra2_sequences(&data, &params).expect("btultra2 should succeed");

        assert_eq!(
            sequences.len(),
            expected_seqs.len(),
            "sequence count must match the C reference"
        );
        for (seq, &(lit, off, ml)) in sequences.iter().zip(expected_seqs.iter()) {
            assert_eq!(seq.literals_length, lit, "literals length");
            assert_eq!(seq.off_base, off, "offBase");
            assert_eq!(seq.match_length, ml, "match length");
        }

        let expected_lits = hex_decode(&litbytes);
        let mut expected_bytes = expected_lits.clone();
        expected_bytes.extend_from_slice(&hex_decode(&lastlitbytes));
        assert_eq!(
            literals, expected_bytes,
            "literal bytes (stored + final run)"
        );

        let stored: usize = sequences.iter().map(|s| s.literals_length as usize).sum();
        assert_eq!(stored, expected_lits.len(), "stored literals byte count");
    }

    fn w27_two_block_data() -> Vec<u8> {
        // 2 blocks of 1024 bytes: repeated 64-byte period, identical intra-block structure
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

    #[test]
    fn ldm_override_controls_store() {
        // Default off (BtOpt, window 20): explicit true enables LDM.
        let params = CParams {
            window_log: 20,
            ..w17_params()
        };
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
