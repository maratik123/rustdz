use crate::compress::ldm::LdmOverrides;
use crate::compress::ldm::{
    LdState, LdmParams, RawSeqStore, generate_sequences, resolve_enable_ldm, window_update,
};
use crate::compress::params::CParams;
use crate::compress::sequences::CompressSeq;
use crate::compress::strategy::btopt_price::{OptPriceState, PriceTable, Stretch};
use crate::error::Error;

pub(crate) struct LdmStoreInput<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) block_start: usize,
    pub(crate) block_end: usize,
    pub(crate) params: &'a CParams,
    pub(crate) ldm_state: &'a mut LdState,
    pub(crate) store: &'a mut RawSeqStore,
    pub(crate) enable_ldm: Option<bool>,
    pub(crate) overrides: &'a LdmOverrides,
}

/// Generates the LDM raw sequence store for a block when `ZSTD_resolveEnableLdm`
/// says LDM is enabled (`strategy >= BtOpt && windowLog >= 27`); otherwise the
/// store is left empty (LDM no-ops). The `LdState` hash table persists across
/// blocks (window-relative entries); the store is cleared and re-filled in-place
/// per block. `window_update` runs before `generate_sequences`, mirroring
/// `ZSTD_compressContinue_internal`: the first content block after a dict load
/// is a new segment, later blocks are contiguous.
pub(crate) fn ldm_store_for(input: LdmStoreInput<'_>) -> Result<bool, Error> {
    let LdmStoreInput {
        data,
        block_start,
        block_end,
        params,
        ldm_state,
        store,
        enable_ldm,
        overrides,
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
    // Every block is a new input segment (the flag formerly tracked here was
    // always `true`: set on construction and re-set after every call).
    window_update(
        ldm_state,
        i64::try_from(block_start).map_err(|_| Error::InvalidBlock)?,
        src_size,
        false,
        true,
    )?;
    generate_sequences(ldm_state, store, &ldm_params, data, block_start, block_end)?;
    Ok(true)
}

/// Context for the `_shortestPath` save phase: the stores, the anchor/ip
/// cursors and the entropy stats that the save loop updates.
pub(crate) struct EmitSeqCtx<'a, 'b> {
    pub(crate) opt: &'a mut PriceTable<'b>,
    pub(crate) state: &'a mut OptPriceState,
    pub(crate) sequences: &'a mut Vec<CompressSeq>,
    pub(crate) literals: &'a mut Vec<u8>,
    pub(crate) data: &'a [u8],
    pub(crate) anchor: &'a mut usize,
    pub(crate) ip: &'a mut usize,
    pub(crate) opt_level: i32,
}

/// `_shortestPath` save phase: rewrites the price table into sequences
/// (storeStart..=storeEnd), emitting stored sequences and the final literals run.
pub(crate) fn emit_sequences(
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
