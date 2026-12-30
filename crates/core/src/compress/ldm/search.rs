use super::hash::{LdEntry, LdState};
use crate::common::count_match;

/// Params for a single bucket search in the Ldm matcher.
pub(crate) struct BucketSearchParams<'a> {
    pub(crate) src: &'a [u8],
    pub(crate) split: usize,
    pub(crate) checksum: u32,
    pub(crate) hash: usize,
    pub(crate) anchor: usize,
    pub(crate) lowest_index: u32,
    pub(crate) low_prefix_raw: usize,
    pub(crate) min_match_length: usize,
    pub(crate) iend: usize,
    pub(crate) ents_per_bucket: usize,
    pub(crate) ext_dict: bool,
    pub(crate) dict_limit: u32,
    pub(crate) dict_base_raw: i64,
    pub(crate) dict_start_raw: usize,
    pub(crate) dict_end_raw: usize,
    pub(crate) base: i64,
}

/// Window-relative offset -> raw position in `src`. The bases used here are
/// only ever shifted so valid offsets map to `raw >= 0`; saturating at 0
/// keeps a stale entry from indexing out of bounds instead of panicking.
pub(crate) fn offset_to_raw(base: i64, offset: u32) -> usize {
    // Valid offsets give `raw >= 0` and `raw <= src.len()`, so the checked
    // conversion succeeds; `unwrap_or(0)` only fires for a stale entry,
    // preserving the documented saturating-at-0 behavior above.
    usize::try_from(base + i64::from(offset)).unwrap_or(0)
}

/// Mirrors C `ZSTD_count_2segments` (`zstd_compress_internal.h`): counts
/// forward from `ip` against `match_pos`, and if the match reaches
/// `match_end` (the end of the dict segment), continues against `i_start`
/// (the start of the prefix segment).
fn count_2segments(
    src: &[u8],
    ip: usize,
    match_pos: usize,
    i_end: usize,
    match_end: usize,
    i_start: usize,
) -> usize {
    let segment_len = match_end.saturating_sub(match_pos);
    let v_end = ip.saturating_add(segment_len).min(i_end);
    let first = count_match(src, ip, match_pos, v_end);
    if match_pos.saturating_add(first) != match_end {
        return first;
    }
    first + count_match(src, ip.saturating_add(first), i_start, i_end)
}

/// Mirrors C `ZSTD_ldm_countBackwardsMatch_2segments` (`zstd_ldm.c`): counts
/// backwards from `p_in`/`p_match` down to `p_match_base`; if it reaches
/// the prefix start (`p_match_base != dict_start`), the match continues
/// backwards into the dict segment from `dict_end` down to `dict_start`.
const fn count_backwards_match_2segments(
    src: &[u8],
    p_in: usize,
    p_match: usize,
    anchor: usize,
    p_match_base: usize,
    dict_start: usize,
    dict_end: usize,
) -> usize {
    let first = count_backwards_match(src, p_in, p_match, anchor, p_match_base);
    if p_match.saturating_sub(first) != p_match_base || p_match_base == dict_start {
        return first;
    }
    first
        + count_backwards_match(
            src,
            p_in.saturating_sub(first),
            dict_end,
            anchor,
            dict_start,
        )
}

/// Searches a bucket for the best entry (forward + backward match total).
pub(crate) fn find_best(
    state: &LdState,
    params: &BucketSearchParams<'_>,
) -> Option<(LdEntry, usize, usize)> {
    let BucketSearchParams {
        src,
        split,
        checksum,
        hash,
        anchor,
        lowest_index,
        low_prefix_raw,
        min_match_length,
        iend,
        ents_per_bucket,
        ext_dict,
        dict_limit,
        dict_base_raw,
        dict_start_raw,
        dict_end_raw,
        base,
    } = *params;
    let bucket_start = hash * ents_per_bucket;
    let mut best_entry: Option<LdEntry> = None;
    let mut best_forward_match_length = 0usize;
    let mut best_backward_match_length = 0usize;
    for entry in &state.hash_table[bucket_start..bucket_start + ents_per_bucket] {
        if entry.checksum != checksum || entry.offset <= lowest_index {
            continue;
        }
        let (forward_match_length, backward_match_length) = if ext_dict {
            let p_match = if entry.offset < dict_limit {
                offset_to_raw(dict_base_raw, entry.offset)
            } else {
                offset_to_raw(base, entry.offset)
            };
            let match_end = if entry.offset < dict_limit {
                dict_end_raw
            } else {
                iend
            };
            let low_match_ptr = if entry.offset < dict_limit {
                dict_start_raw
            } else {
                low_prefix_raw
            };
            let forward = count_2segments(src, split, p_match, iend, match_end, low_prefix_raw);
            (
                forward,
                count_backwards_match_2segments(
                    src,
                    split,
                    p_match,
                    anchor,
                    low_match_ptr,
                    dict_start_raw,
                    dict_end_raw,
                ),
            )
        } else {
            let p_match = offset_to_raw(base, entry.offset);
            (
                count_match(src, split, p_match, iend),
                count_backwards_match(src, split, p_match, anchor, low_prefix_raw),
            )
        };
        if forward_match_length < min_match_length {
            continue;
        }
        let total = forward_match_length + backward_match_length;
        let best_total = best_forward_match_length + best_backward_match_length;
        if best_entry.is_none() || total > best_total {
            best_entry = Some(*entry);
            best_forward_match_length = forward_match_length;
            best_backward_match_length = backward_match_length;
        }
    }
    best_entry.map(|e| (e, best_forward_match_length, best_backward_match_length))
}
const fn count_backwards_match(
    src: &[u8],
    split: usize,
    p_match: usize,
    anchor: usize,
    p_match_base: usize,
) -> usize {
    let mut match_length = 0usize;
    let mut p_in = split;
    let mut p_match = p_match;
    while p_in > anchor && p_match > p_match_base && src[p_in - 1] == src[p_match - 1] {
        p_in -= 1;
        p_match -= 1;
        match_length += 1;
    }
    match_length
}
