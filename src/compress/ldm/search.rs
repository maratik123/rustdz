use super::hash::{LdEntry, LdState};
use crate::common::count_match;
use crate::consts::WINDOW_START_INDEX;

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
    } = *params;
    let bucket_start = hash * ents_per_bucket;
    let mut best_entry: Option<LdEntry> = None;
    let mut best_forward_match_length = 0usize;
    let mut best_backward_match_length = 0usize;
    for entry in &state.hash_table[bucket_start..bucket_start + ents_per_bucket] {
        if entry.checksum != checksum || entry.offset <= lowest_index {
            continue;
        }
        let p_match = entry.offset.saturating_sub(WINDOW_START_INDEX) as usize;
        let forward_match_length = count_match(src, split, p_match, iend);
        if forward_match_length < min_match_length {
            continue;
        }
        let backward_match_length =
            count_backwards_match(src, split, p_match, anchor, low_prefix_raw);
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
