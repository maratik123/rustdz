use super::SegmentCtx;
use super::dispatch::call_block_compressor;
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::CParams;
use crate::compress::params::MinMatch;
use crate::error::Error;
use crate::parameters::Strategy;

pub(crate) use crate::compress::consts::HASH_READ_SIZE;

/// C `ZSTD_ldm_limitTableUpdate`: shrink `nextToUpdate` toward the anchor when
/// it is far away.
pub(crate) fn limit_table_update(next_to_update: &mut usize, anchor: usize) {
    let curr = anchor;
    if curr > *next_to_update + 1024 {
        *next_to_update = curr - usize::min(512, curr - *next_to_update - 1024);
    }
}

/// `DFast` double-hash fill: insert [`ip_start`, `ip_end`) — `ip_start..ip_end` inclusive step 3.
/// `long_table`/`small_table` are resized if fresh.
pub(crate) fn dfast_fill_tables(
    frame: &[u8],
    ip_start: usize,
    ip_end: usize,
    params: &CParams,
    long_table: &mut Vec<u32>,
    small_table: &mut Vec<u32>,
) -> Result<(), Error> {
    let hlog_long = params.hash_log.get();
    let hlog_small = params.chain_log.get();
    if long_table.is_empty() {
        long_table.resize(1usize << hlog_long, 0);
    }
    if small_table.is_empty() {
        small_table.resize(1usize << hlog_small, 0);
    }
    let mut ip = ip_start;
    while ip + 2 <= ip_end {
        let curr = ip;
        let lg = hash_ptr(&frame[ip..], hlog_long, MinMatch::MinMatch8);
        let ls = hash_ptr(&frame[ip..], hlog_small, params.min_match);
        long_table[lg as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        small_table[ls as usize] = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
        ip += 3;
    }
    Ok(())
}

/// History tables filled by the Fast/DFast pre-pass (`ZSTD_ldm_fillFastTables`).
pub(crate) struct FillTablesTables<'a> {
    long: &'a mut Vec<u32>,
    small: &'a mut Vec<u32>,
    fast: &'a mut Vec<u32>,
}

// C `ZSTD_ldm_fillFastTables` (Fast/DFast only; other strategies fill
// internally). Fills the history tables from `next_to_update` to `end -
// HASH_READ_SIZE`. Positions are absolute (frame-relative).
pub(crate) fn fill_fast_tables(
    strategy: Strategy,
    frame: &[u8],
    next_to_update: usize,
    end: usize,
    params: &CParams,
    tables: FillTablesTables<'_>,
) -> Result<(), Error> {
    let FillTablesTables { long, small, fast } = tables;
    let iend = end.saturating_sub(HASH_READ_SIZE);
    match strategy {
        Strategy::Fast => {
            let hlog = params.hash_log.get();
            if fast.is_empty() {
                fast.resize(1usize << hlog, 0);
            }
            let mut ip = next_to_update;
            while ip + 3 < iend + 2 {
                let h = hash_ptr(&frame[ip..], hlog, params.min_match);
                fast[h as usize] = u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
                ip += 3;
            }
        }
        Strategy::DFast => {
            dfast_fill_tables(frame, next_to_update, iend, params, long, small)?;
        }
        _ => {}
    }
    Ok(())
}

/// Pre-fills the history tables for `[next_to_update, seg_start)` and runs the
/// strategy's block compressor over the segment `[seg_start, seg_end)`.
pub(crate) fn fill_tables_and_compress_segment(
    ctx: &mut SegmentCtx<'_>,
) -> Result<(usize, usize), Error> {
    limit_table_update(ctx.next_to_update, ctx.seg_start);
    fill_fast_tables(
        ctx.strategy,
        ctx.frame,
        *ctx.next_to_update,
        ctx.seg_start,
        ctx.params,
        FillTablesTables {
            long: &mut ctx.shared.matcher.hash_long,
            small: &mut ctx.shared.matcher.hash_small,
            fast: &mut ctx.shared.matcher.hash_fast,
        },
    )?;
    call_block_compressor(ctx)
}
