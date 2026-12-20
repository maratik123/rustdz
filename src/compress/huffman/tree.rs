//! Huffman table building: tree construction and canonical table extraction.
//! Faithful port of the C reference `HUF_sort` / `HUF_buildTree` /
//! `HUF_setMaxHeight` / `HUF_buildCTableFromTree`.

use crate::common::highbit32;
use crate::error::Error;
use tinyvec::ArrayVec;

pub(crate) const HUF_TABLELOG_MAX: u8 = 12;
pub(crate) const HUF_SYMBOLVALUE_MAX: usize = 255;
pub(crate) const HUF_TABLELOG_DEFAULT: u8 = 11;
/// First parent-node index (`HUF_SYMBOLVALUE_MAX + 1`).
pub(crate) const STARTNODE: i32 = 256;
/// Size of the rankPosition bucket table (C: `RANK_POSITION_TABLE_SIZE`).
pub(crate) const RANK_POSITION_TABLE_SIZE: usize = 192;
/// Log-bucket base: `(RANK_POSITION_TABLE_SIZE - 1) - 32 - 1 = 158`.
pub(crate) const RANK_POSITION_LOG_BUCKETS_BEGIN: u32 = 158;
/// Distinct-count bucket cutoff (C: `RANK_POSITION_LOG_BUCKETS_BEGIN` + `ZSTD_highbit32` thereof = 165).
pub(crate) const RANK_POSITION_DISTINCT_COUNT_CUTOFF: usize = 165;
/// Distinct-count bucket cutoff as u32 (same value as the usize constant).
pub(crate) const RANK_POSITION_DISTINCT_COUNT_CUTOFF_U32: u32 = 165;
/// Sentinel for an undefined rankLast entry (`0xF0F0F0F0` in C).
pub(crate) const NO_SYMBOL: u32 = 0xF0F0_F0F0;
/// Count of the fake barrier entry at index -1 in C (`huffNode0[0]`).
pub(crate) const FAKE_BARRIER_COUNT: u32 = 1 << 31;
/// Count of the barrier nodes between the two parents (`1U << 30`).
pub(crate) const BARRIER_COUNT: u32 = 1 << 30;
/// Number of nodes in the tree arrays (`2 * (HUF_SYMBOLVALUE_MAX + 1)`) plus the fake barrier entry slot.
pub(crate) const TABLE_NODES: usize = 2 * 256 + 1;

/// Bucket index for a count (C: `HUF_getIndex`).
pub(crate) fn get_index(count: u32) -> usize {
    if count < RANK_POSITION_DISTINCT_COUNT_CUTOFF_U32 {
        usize::try_from(count).unwrap_or(0)
    } else {
        usize::try_from(highbit32(count) + RANK_POSITION_LOG_BUCKETS_BEGIN).unwrap_or(0)
    }
}

/// Caller invariant: index fits i32 by construction.
pub(crate) fn idx_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or_else(|_| unreachable!("n fits i32 by construction"))
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Node {
    pub(crate) count: u32,
    pub(crate) parent: u16,
    pub(crate) byte: u8,
    pub(crate) nb_bits: u8,
}

/// Maps C index `i` (>= -1) to the node array position (`i + 1`); C index `-1` is the fake barrier entry.
pub(crate) fn node_index(c_index: i32) -> usize {
    usize::try_from(c_index + 1).unwrap_or_else(|_| unreachable!("c_index >= -1 by C semantics"))
}

pub(crate) fn node_at(nodes: &[Node], c_index: i32) -> &Node {
    &nodes[node_index(c_index)]
}

pub(crate) fn node_at_mut(nodes: &mut [Node], c_index: i32) -> &mut Node {
    &mut nodes[node_index(c_index)]
}

/// Count of a node at C index (-1 reads the fake barrier entry).
pub(crate) fn node_count(nodes: &[Node], c_index: i32) -> u32 {
    node_at(nodes, c_index).count
}

/// Insertion sort by descending count (C: `HUF_insertionSort`).
pub(crate) const fn insertion_sort(arr: &mut [Node], low: usize, high: usize) {
    let mut i = low + 1;
    while i <= high {
        let key = arr[i];
        let mut j = i;
        while j > low && arr[j - 1].count < key.count {
            arr[j] = arr[j - 1];
            j -= 1;
        }
        arr[j] = key;
        i += 1;
    }
}

/// Quicksort partition using the rightmost element as pivot (C: `HUF_quickSortPartition`).
pub(crate) const fn quick_sort_partition(arr: &mut [Node], low: usize, high: usize) -> usize {
    let pivot = arr[high].count;
    let mut i = low.cast_signed() - 1;
    let mut j = low;
    while j < high {
        if arr[j].count > pivot {
            i += 1;
            arr.swap(i.cast_unsigned(), j);
        }
        j += 1;
    }
    arr.swap((i + 1).cast_unsigned(), high);
    (i + 1).cast_unsigned()
}

/// Classic quicksort by descending order, with insertion sort below threshold (C: `HUF_simpleQuickSort`).
pub(crate) const fn simple_quick_sort(arr: &mut [Node], low: usize, high: usize) {
    const INSERTION_THRESHOLD: usize = 8;
    if low > high {
        return;
    }
    if high - low < INSERTION_THRESHOLD {
        insertion_sort(arr, low, high);
        return;
    }
    let mut low = low;
    let mut high = high;
    while low < high {
        let idx = quick_sort_partition(arr, low, high);
        if idx - low < high - idx {
            // C calls insertion_sort(low, idx - 1) with idx == low, which is a no-op.
            if idx > low {
                simple_quick_sort(arr, low, idx - 1);
            }
            low = idx + 1;
        } else {
            // Branch condition guarantees idx >= 1, so `idx - 1` is a valid bound.
            if idx < high {
                simple_quick_sort(arr, idx + 1, high);
            }
            high = idx - 1;
        }
    }
}

/// `HUF_sort`: sorts symbols [0, maxSymbolValue] by count descending via a bucket sort.
pub(crate) fn huf_sort(
    nodes: &mut [Node],
    counts: &[u32; 256],
    max_symbol_value: usize,
) -> Result<(), Error> {
    let alphabet = max_symbol_value + 1;
    let mut rank_position = [(0usize, 0usize); RANK_POSITION_TABLE_SIZE];

    // Compute base, set curr to base.
    for &c in &counts[..alphabet] {
        let lower_rank = get_index(c);
        rank_position[lower_rank].0 += 1;
    }

    // Set up the rankPosition table (suffix accumulation).
    for n in (1..RANK_POSITION_TABLE_SIZE).rev() {
        rank_position[n - 1].0 += rank_position[n].0;
        rank_position[n - 1].1 = rank_position[n - 1].0;
    }

    // Insert each symbol into its appropriate bucket, setting up rankPosition table.
    for (n, &c) in counts[..alphabet].iter().enumerate() {
        let r = get_index(c) + 1;
        let pos = rank_position[r].1;
        rank_position[r].1 += 1;
        if pos >= alphabet {
            return Err(Error::InvalidHuffmanTable);
        }
        let byte = u8::try_from(n).map_err(|_| Error::InvalidHuffmanTable)?;
        let idx = idx_i32(pos);
        node_at_mut(nodes, idx).count = c;
        node_at_mut(nodes, idx).byte = byte;
    }

    // Sort each log-bucket.
    for &(bucket_start_idx, bucket_end) in &rank_position[RANK_POSITION_DISTINCT_COUNT_CUTOFF..] {
        let bucket_size = bucket_end - bucket_start_idx;
        if bucket_size > 1 {
            let slice_start = bucket_start_idx + 1;
            let slice_end = slice_start + bucket_size;
            simple_quick_sort(&mut nodes[slice_start..slice_end], 0, bucket_size - 1);
        }
    }
    Ok(())
}

/// `HUF_buildTree`: builds the unlimited-depth Huffman tree; returns the last non-null rank index.
/// Picks the cheaper of the two pending left/right branches, advancing it.
pub(crate) fn pick_next(nodes: &[Node], low_s: &mut i32, low_n: &mut i32) -> i32 {
    if node_count(nodes, *low_s) < node_count(nodes, *low_n) {
        let v = *low_s;
        *low_s -= 1;
        v
    } else {
        let v = *low_n;
        *low_n += 1;
        v
    }
}

pub(crate) fn huf_build_tree(nodes: &mut [Node], max_symbol_value: u32) -> Result<i32, Error> {
    let mut non_null_rank = max_symbol_value.cast_signed();
    while node_at(nodes, non_null_rank).count == 0 {
        non_null_rank -= 1;
    }
    // A single non-null symbol is RLE-encoded by the caller, not tabled.
    if non_null_rank < 1 {
        return Err(Error::InvalidHuffmanTable);
    }

    let low_s0 = non_null_rank;
    let node_root = STARTNODE + low_s0 - 1;
    let mut low_n = STARTNODE;
    let low_s0_count = node_at(nodes, low_s0).count;
    let low_s0_parent = u16::try_from(STARTNODE).map_err(|_| Error::InvalidHuffmanTable)?;
    node_at_mut(nodes, STARTNODE).count = low_s0_count + node_at(nodes, low_s0 - 1).count;
    node_at_mut(nodes, low_s0).parent = low_s0_parent;
    node_at_mut(nodes, low_s0 - 1).parent = low_s0_parent;
    let initial_node = STARTNODE + 1;
    let mut low_s = low_s0 - 2;

    // Barrier nodes (1U << 30) and the fake entry at index -1 (1U << 31).
    for n in initial_node..=node_root {
        node_at_mut(nodes, n).count = BARRIER_COUNT;
    }
    node_at_mut(nodes, -1).count = FAKE_BARRIER_COUNT;

    let mut node_nb = initial_node;
    while node_nb <= node_root {
        let n1 = pick_next(nodes, &mut low_s, &mut low_n);
        let n2 = pick_next(nodes, &mut low_s, &mut low_n);
        if n1 < -1 || n2 < -1 {
            return Err(Error::InvalidHuffmanTable);
        }
        node_at_mut(nodes, node_nb).count = node_count(nodes, n1) + node_count(nodes, n2);
        let parent_idx = u16::try_from(node_nb).map_err(|_| Error::InvalidHuffmanTable)?;
        node_at_mut(nodes, n1).parent = parent_idx;
        node_at_mut(nodes, n2).parent = parent_idx;
        node_nb += 1;
    }

    // Distribute bit counts (unlimited tree height).
    node_at_mut(nodes, node_root).nb_bits = 0;
    for n in (STARTNODE..node_root).rev() {
        let parent = node_at(nodes, n).parent;
        node_at_mut(nodes, n).nb_bits = node_at(nodes, i32::from(parent)).nb_bits + 1;
    }
    for n in 0..=non_null_rank {
        let parent = node_at(nodes, n).parent;
        node_at_mut(nodes, n).nb_bits = node_at(nodes, i32::from(parent)).nb_bits + 1;
    }
    Ok(non_null_rank)
}

/// `HUF_setMaxHeight`: returns the max nbBits after clamping to `target_nb_bits`.
pub(crate) fn huf_set_max_height(
    nodes: &mut [Node],
    last_non_null: i32,
    target_nb_bits: u8,
) -> Result<u8, Error> {
    let largest_bits = node_at(nodes, last_non_null).nb_bits;
    if u32::from(largest_bits) <= u32::from(target_nb_bits) {
        return Ok(largest_bits);
    }

    let (total_cost_in, n) = clamp_to_target(nodes, last_non_null, target_nb_bits, largest_bits)?;
    let mut rank_last = [NO_SYMBOL; HUF_TABLELOG_MAX as usize + 2];
    init_rank_last(nodes, &mut rank_last, n, target_nb_bits)?;

    let total_cost = pay_cost(nodes, &mut rank_last, target_nb_bits, total_cost_in)?;
    repay_cost(nodes, &mut rank_last, n, target_nb_bits, total_cost)?;

    Ok(target_nb_bits)
}

/// Clamps oversized ranks to `target_nb_bits`; returns the normalized excess cost
/// and the index of the last node below the target.
pub(crate) fn clamp_to_target(
    nodes: &mut [Node],
    last_non_null: i32,
    target_nb_bits: u8,
    largest_bits: u8,
) -> Result<(i32, i32), Error> {
    let base_cost = 1u32 << (u32::from(largest_bits) - u32::from(target_nb_bits));
    let mut total_cost: i32 = 0;
    let mut n = last_non_null;

    while u32::from(node_at(nodes, n).nb_bits) > u32::from(target_nb_bits) {
        let nb = node_at(nodes, n).nb_bits;
        total_cost += base_cost.cast_signed() - (1 << (u32::from(largest_bits) - u32::from(nb)));
        node_at_mut(nodes, n).nb_bits = target_nb_bits;
        n -= 1;
    }
    if n < 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    // n stops at the first symbol using fewer bits than targetNbBits.
    while node_at(nodes, n).nb_bits == target_nb_bits {
        n -= 1;
        if n < 0 {
            return Err(Error::InvalidHuffmanTable);
        }
    }

    // Renormalize cost from 2^largestBits to 2^targetNbBits.
    total_cost >>= u32::from(largest_bits) - u32::from(target_nb_bits);
    if total_cost <= 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    Ok((total_cost, n))
}

/// Initializes rankLast with the first symbol of each distinct nbBits level.
pub(crate) fn init_rank_last(
    nodes: &[Node],
    rank_last: &mut [u32; HUF_TABLELOG_MAX as usize + 2],
    n: i32,
    target_nb_bits: u8,
) -> Result<(), Error> {
    let mut current_nb_bits = u32::from(target_nb_bits);
    let mut pos = n;
    while pos >= 0 {
        let nb = u32::from(node_at(nodes, pos).nb_bits);
        if nb >= current_nb_bits {
            pos -= 1;
            continue;
        }
        current_nb_bits = nb;
        let idx = usize::try_from(u32::from(target_nb_bits) - current_nb_bits)
            .map_err(|_| Error::InvalidHuffmanTable)?;
        rank_last[idx] = pos.cast_unsigned();
        pos -= 1;
    }
    Ok(())
}

/// Pays the normalized cost (increasing bits on the cheapest ranks).
pub(crate) fn pay_cost(
    nodes: &mut [Node],
    rank_last: &mut [u32; HUF_TABLELOG_MAX as usize + 2],
    target_nb_bits: u8,
    mut total_cost: i32,
) -> Result<i32, Error> {
    while total_cost > 0 {
        let mut n_bits_to_decrease = highbit32(total_cost.cast_unsigned()) + 1;
        while n_bits_to_decrease > 1 {
            let idx = usize::try_from(n_bits_to_decrease).unwrap_or(0);
            let high_pos = rank_last[idx];
            let low_pos = rank_last[usize::try_from(n_bits_to_decrease - 1).unwrap_or(0)];
            if high_pos == NO_SYMBOL {
                n_bits_to_decrease -= 1;
                continue;
            }
            if low_pos == NO_SYMBOL {
                break;
            }
            let high_total = node_at(nodes, high_pos.cast_signed()).count;
            let low_total = 2 * node_at(nodes, low_pos.cast_signed()).count;
            if high_total <= low_total {
                break;
            }
            n_bits_to_decrease -= 1;
        }
        while (n_bits_to_decrease <= u32::from(HUF_TABLELOG_MAX))
            && rank_last[usize::try_from(n_bits_to_decrease).unwrap_or(0)] == NO_SYMBOL
        {
            n_bits_to_decrease += 1;
        }
        let idx = usize::try_from(n_bits_to_decrease).unwrap_or(0);
        if rank_last[idx] == NO_SYMBOL {
            return Err(Error::InvalidHuffmanTable);
        }
        // Increase the number of bits to gain back half the rank cost.
        total_cost -= 1 << (n_bits_to_decrease - 1);
        let rank_pos = rank_last[idx];
        node_at_mut(nodes, rank_pos.cast_signed()).nb_bits += 1;

        let low_idx = usize::try_from(n_bits_to_decrease - 1).unwrap_or(0);
        if rank_last[low_idx] == NO_SYMBOL {
            rank_last[low_idx] = rank_pos;
        }
        if rank_pos == 0 {
            rank_last[idx] = NO_SYMBOL;
        } else {
            let new_pos = rank_pos - 1;
            rank_last[idx] = new_pos;
            let nb = node_at(nodes, new_pos.cast_signed()).nb_bits;
            let expected = i32::from(target_nb_bits) - n_bits_to_decrease.cast_signed();
            if i32::from(nb) != expected {
                rank_last[idx] = NO_SYMBOL;
            }
        }
    }
    Ok(total_cost)
}

/// Repays the normalized cost (decreasing bits on the most-used symbols).
pub(crate) fn repay_cost(
    nodes: &mut [Node],
    rank_last: &mut [u32; HUF_TABLELOG_MAX as usize + 2],
    n: i32,
    target_nb_bits: u8,
    mut total_cost: i32,
) -> Result<i32, Error> {
    let mut n = n;
    while total_cost < 0 {
        // Special case: no rank 1 symbol (using targetNbBits-1);
        // create one from the largest rank 0 symbol (using targetNbBits).
        if rank_last[1] == NO_SYMBOL {
            while node_at(nodes, n).nb_bits == target_nb_bits {
                n -= 1;
                if n < 0 {
                    return Err(Error::InvalidHuffmanTable);
                }
            }
            node_at_mut(nodes, n + 1).nb_bits -= 1;
            rank_last[1] = u32::try_from(n + 1).map_err(|_| Error::InvalidHuffmanTable)?;
            total_cost += 1;
            continue;
        }
        let rank1_pos = rank_last[1].cast_signed();
        node_at_mut(nodes, rank1_pos + 1).nb_bits -= 1;
        rank_last[1] = u32::try_from(rank1_pos + 1).map_err(|_| Error::InvalidHuffmanTable)?;
        total_cost += 1;
    }
    Ok(total_cost)
}

/// `HUF_buildCTableFromTree`: exact maximum nbBits plus canonical codes.
pub(crate) fn huf_build_ctable_from_tree(
    nodes: &[Node],
    non_null_rank: i32,
    max_symbol_value: usize,
    max_nb_bits: u8,
) -> Result<([u8; 256], [u32; 256]), Error> {
    let alphabet_size = max_symbol_value + 1;
    let mut nb_per_rank = [0u16; HUF_TABLELOG_MAX as usize + 1];
    let mut val_per_rank = [0u16; HUF_TABLELOG_MAX as usize + 1];

    for n in 0..=non_null_rank {
        nb_per_rank[node_at(nodes, n).nb_bits as usize] += 1;
    }
    // Determine starting value per rank.
    let mut min = 0u16;
    for n in (1..=usize::from(max_nb_bits)).rev() {
        val_per_rank[n] = min;
        min += nb_per_rank[n];
        min >>= 1;
    }

    // Assign nbBits per symbol (symbol order).
    let mut nb_bits_per_symbol = [0u8; 256];
    for n in 0..alphabet_size {
        let n32 = i32::try_from(n).unwrap_or(-1);
        let nb_bits = node_at(nodes, n32).nb_bits;
        if nb_bits == 0 {
            continue;
        }
        let byte = usize::from(node_at(nodes, n32).byte);
        nb_bits_per_symbol[byte] = nb_bits;
    }

    // Assign values within each rank (symbol order).
    let mut weights = [0u8; 256];
    let mut codes = [0u32; 256];
    for n in 0..alphabet_size {
        let nb_bits = nb_bits_per_symbol[n];
        if nb_bits == 0 {
            continue;
        }
        weights[n] = u8::try_from(u32::from(max_nb_bits) + 1 - u32::from(nb_bits))
            .map_err(|_| Error::InvalidHuffmanTable)?;
        codes[n] = u32::from(val_per_rank[usize::from(nb_bits)]);
        val_per_rank[usize::from(nb_bits)] += 1;
    }

    Ok((weights, codes))
}

/// A canonical Huffman table built from per-symbol counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HuffmanTable {
    /// Per-symbol weight (1..=15 for present symbols, 0 otherwise).
    pub(crate) weights: [u8; 256],
    /// Exact maximum nbBits of the tree after clamping (tableLog).
    pub(crate) max_bits: u8,
    /// Canonical code per present symbol (0 otherwise).
    pub(crate) codes: [u32; 256],
}

impl Default for HuffmanTable {
    fn default() -> Self {
        Self {
            weights: [0; 256],
            max_bits: 0,
            codes: [0; 256],
        }
    }
}

impl HuffmanTable {
    /// Per-symbol canonical weight (1..=15 for present symbols, 0 otherwise).
    pub(crate) const fn weights(&self) -> &[u8; 256] {
        &self.weights
    }

    /// Exact maximum nbBits of the tree after clamping (tableLog).
    pub(crate) const fn max_bits(&self) -> u8 {
        self.max_bits
    }

    /// Max symbol index with a present weight (C: maxSymbolValue).
    pub(crate) fn max_symbol_value(&self) -> Option<usize> {
        self.weights.iter().rposition(|&w| w > 0)
    }
}

/// Builds a canonical Huffman table from the per-symbol histogram.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if no symbol is present, if a single symbol is
/// present (the reference implementation RLE-encodes single-symbol input instead),
/// or if the tree cannot be built within `max_table_log` bits.
pub(crate) fn build_table(counts: &[u32; 256], max_table_log: u8) -> Result<HuffmanTable, Error> {
    let max_table_log = if max_table_log == 0 {
        HUF_TABLELOG_DEFAULT
    } else {
        max_table_log
    };
    if max_table_log > HUF_TABLELOG_MAX {
        return Err(Error::InvalidHuffmanTable);
    }

    let mut max_symbol = None;
    for (i, &c) in counts.iter().enumerate() {
        if c > 0 {
            max_symbol = Some(i);
        }
    }
    let Some(max_symbol) = max_symbol else {
        return Err(Error::InvalidHuffmanTable);
    };

    let mut nodes: ArrayVec<[Node; TABLE_NODES]> =
        ArrayVec::<[Node; TABLE_NODES]>::from([Node::default(); TABLE_NODES]);
    huf_sort(nodes.as_mut_slice(), counts, max_symbol)?;

    let non_null_rank =
        huf_build_tree(nodes.as_mut_slice(), u32::try_from(max_symbol).unwrap_or(0))?;

    let max_nb_bits = huf_set_max_height(nodes.as_mut_slice(), non_null_rank, max_table_log)?;
    if max_nb_bits > HUF_TABLELOG_MAX {
        return Err(Error::InvalidHuffmanTable);
    }

    let (weights, codes) =
        huf_build_ctable_from_tree(nodes.as_slice(), non_null_rank, max_symbol, max_nb_bits)?;

    Ok(HuffmanTable {
        weights,
        max_bits: max_nb_bits,
        codes,
    })
}
