//! Huffman table building and literals encoding (Phase 3).
//!
//! Faithful port of the C reference `HUF_sort` / `HUF_buildTree` /
//! `HUF_setMaxHeight` / `HUF_buildCTableFromTree`
//! (`zstd-rs/zstd-safe/zstd-sys/zstd/lib/compress/huf_compress.c`).

use crate::compress::fse::{
    build_c_table, compress_using_c_table, normalize_count, optimal_table_log, write_ncount_body,
};
use crate::error::Error;

const HUF_TABLELOG_MAX: u8 = 12;
const HUF_SYMBOLVALUE_MAX: usize = 255;
const HUF_TABLELOG_DEFAULT: u8 = 11;
/// First parent-node index (`HUF_SYMBOLVALUE_MAX + 1`).
const STARTNODE: i32 = 256;
/// Size of the rankPosition bucket table (C: `RANK_POSITION_TABLE_SIZE`).
const RANK_POSITION_TABLE_SIZE: usize = 192;
/// Log-bucket base: `(RANK_POSITION_TABLE_SIZE - 1) - 32 - 1 = 158`.
const RANK_POSITION_LOG_BUCKETS_BEGIN: u32 = 158;
/// Distinct-count bucket cutoff (C: `RANK_POSITION_LOG_BUCKETS_BEGIN` + `ZSTD_highbit32` thereof = 165).
const RANK_POSITION_DISTINCT_COUNT_CUTOFF: usize = 165;
/// Distinct-count bucket cutoff as u32 (same value as the usize constant).
const RANK_POSITION_DISTINCT_COUNT_CUTOFF_U32: u32 = 165;
/// Sentinel for an undefined rankLast entry (`0xF0F0F0F0` in C).
const NO_SYMBOL: u32 = 0xF0F0_F0F0;
/// Count of the fake barrier entry at index -1 in C (`huffNode0[0]`).
const FAKE_BARRIER_COUNT: u32 = 1 << 31;
/// Count of the barrier nodes between the two parents (`1U << 30`).
const BARRIER_COUNT: u32 = 1 << 30;
/// Number of nodes in the tree arrays (`2 * (HUF_SYMBOLVALUE_MAX + 1)`) plus the fake barrier entry slot.
const TABLE_NODES: usize = 2 * 256 + 1;

/// Highest set bit position (C: `ZSTD_highbit32`). Input is non-zero by caller invariant.
const fn highbit32(val: u32) -> u32 {
    val.ilog2()
}

/// Bucket index for a count (C: `HUF_getIndex`).
fn get_index(count: u32) -> usize {
    if count < RANK_POSITION_DISTINCT_COUNT_CUTOFF_U32 {
        usize::try_from(count).unwrap_or(0)
    } else {
        usize::try_from(highbit32(count) + RANK_POSITION_LOG_BUCKETS_BEGIN).unwrap_or(0)
    }
}

/// Caller invariant: index fits i32 by construction.
fn idx_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or_else(|_| unreachable!("n fits i32 by construction"))
}

#[derive(Debug, Default, Clone, Copy)]
struct Node {
    count: u32,
    parent: u16,
    byte: u8,
    nb_bits: u8,
}

/// Maps C index `i` (>= -1) to the node array position (`i + 1`); C index `-1` is the fake barrier entry.
fn node_index(c_index: i32) -> usize {
    usize::try_from(c_index + 1).unwrap_or_else(|_| unreachable!("c_index >= -1 by C semantics"))
}

fn node_at(nodes: &[Node], c_index: i32) -> &Node {
    &nodes[node_index(c_index)]
}

fn node_at_mut(nodes: &mut [Node], c_index: i32) -> &mut Node {
    &mut nodes[node_index(c_index)]
}

/// Count of a node at C index (-1 reads the fake barrier entry).
fn node_count(nodes: &[Node], c_index: i32) -> u32 {
    node_at(nodes, c_index).count
}

/// Insertion sort by descending count (C: `HUF_insertionSort`).
const fn insertion_sort(arr: &mut [Node], low: usize, high: usize) {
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
const fn quick_sort_partition(arr: &mut [Node], low: usize, high: usize) -> usize {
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
const fn simple_quick_sort(arr: &mut [Node], low: usize, high: usize) {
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
fn huf_sort(nodes: &mut [Node], counts: &[u32; 256], max_symbol_value: usize) -> Result<(), Error> {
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
fn huf_build_tree(nodes: &mut [Node], max_symbol_value: u32) -> Result<i32, Error> {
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
        let n1 = if node_count(nodes, low_s) < node_count(nodes, low_n) {
            let v = low_s;
            low_s -= 1;
            v
        } else {
            let v = low_n;
            low_n += 1;
            v
        };
        let n2 = if node_count(nodes, low_s) < node_count(nodes, low_n) {
            let v = low_s;
            low_s -= 1;
            v
        } else {
            let v = low_n;
            low_n += 1;
            v
        };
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
fn huf_set_max_height(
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
fn clamp_to_target(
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
fn init_rank_last(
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
fn pay_cost(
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
fn repay_cost(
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
fn huf_build_ctable_from_tree(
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
    weights: [u8; 256],
    /// Exact maximum nbBits of the tree after clamping (tableLog).
    max_bits: u8,
    /// Canonical code per present symbol (0 otherwise).
    codes: [u32; 256],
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
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "consumed by 4.1.3.2 (entropy tables)")
    )]
    pub(crate) const fn max_bits(&self) -> u8 {
        self.max_bits
    }

    /// Max symbol index with a present weight (C: maxSymbolValue).
    pub(crate) fn max_symbol_value(&self) -> Option<usize> {
        self.weights.iter().rposition(|&w| w > 0)
    }
}

/// Mirrors C `HUF_writeCTable_wksp` (`maxSymbolValue <= 128` or FSE-compressed path).
///
/// Returns the Huffman table description header bytes: either a FSE-compressed
/// weight stream (`op[0] = hSize`, followed by hSize bytes) or the raw 4-bit
/// values with `op[0] = 128 + maxSymbolValue - 1`.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the table cannot be represented (e.g.
/// maxSymbolValue > 128 with the raw path, or both paths fail).
pub(crate) fn write_header(table: &HuffmanTable, max_dst_size: usize) -> Result<Vec<u8>, Error> {
    const MAX_FSE_TABLELOG_FOR_HUFF_HEADER: u8 = 6;
    const MAX_WEIGHTS: usize = 13; // HUF_TABLELOG_MAX + 1

    let max_symbol_value = table.max_symbol_value().ok_or(Error::InvalidHuffmanTable)?;
    if max_symbol_value > HUF_SYMBOLVALUE_MAX {
        return Err(Error::InvalidHuffmanTable);
    }
    if max_dst_size < 1 {
        return Err(Error::InvalidHuffmanTable);
    }

    // weights[n] for n in 0..maxSymbolValue (C: wksp->huffWeight).
    // Weight 0 for absent symbols (bitsToWeight[0] = 0).
    let weights = table.weights();

    // FSE-compressed path.
    {
        let mut count = vec![0u32; MAX_WEIGHTS];
        let mut largest_count = 0u32;
        for &w in weights.iter().take(max_symbol_value) {
            let w = usize::from(w);
            count[w] += 1;
        }
        let largest_present = count
            .iter()
            .rposition(|&c| c > 0)
            .ok_or(Error::InvalidHuffmanTable)?;
        for &c in &count {
            if c > largest_count {
                largest_count = c;
            }
        }
        let wt_size = max_symbol_value;
        if wt_size > 1
            && largest_count > 1
            && largest_count != u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?
        {
            let table_log = optimal_table_log(
                MAX_FSE_TABLELOG_FOR_HUFF_HEADER.into(),
                wt_size,
                largest_present,
            );
            let normalized = normalize_count(
                &count,
                largest_present,
                u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?,
                table_log,
                false,
            )?;
            let ncount = write_ncount_body(&normalized, largest_present, table_log)?;
            let ct = build_c_table(&normalized, largest_present, table_log)?;
            let fse_bytes = compress_using_c_table(&weights[..wt_size], &ct, true)?;
            // hSize = FSE stream size (ncount header + encoded symbols)
            let h_size = ncount.len() + fse_bytes.len();
            if h_size > 1 && h_size < max_symbol_value / 2 {
                let mut out = Vec::with_capacity(h_size + 1);
                out.push(u8::try_from(h_size).map_err(|_| Error::InvalidHuffmanTable)?);
                out.extend_from_slice(&ncount);
                out.extend_from_slice(&fse_bytes);
                return Ok(out);
            }
        }
    }

    // Raw 4-bit path.
    if max_symbol_value > (256 - 128) {
        return Err(Error::InvalidHuffmanTable);
    }
    if max_symbol_value.div_ceil(2) + 1 > max_dst_size {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut out = Vec::with_capacity(max_symbol_value.div_ceil(2) + 1);
    out.push(128 + u8::try_from(max_symbol_value - 1).map_err(|_| Error::InvalidHuffmanTable)?);
    for n in (0..max_symbol_value).step_by(2) {
        let w0 = weights[n] << 4;
        let w1 = if n + 1 < max_symbol_value {
            weights[n + 1]
        } else {
            0
        } & 0x0F;
        out.push(w0 | w1);
    }
    Ok(out)
}

/// Number of distinct symbols present (all entries with count != 0).
/// Mirrors C `HUF_cardinality`.
pub(crate) fn cardinality(count: &[u32], max_symbol_value: usize) -> u32 {
    let mut cardinality = 0u32;
    for &c in count.iter().take(max_symbol_value + 1) {
        if c != 0 {
            cardinality += 1;
        }
    }
    cardinality
}

/// Minimum Huffman table log for a symbol cardinality (`highbit32 + 1`).
/// Mirrors C `HUF_minTableLog`.
pub(crate) const fn min_table_log(symbol_cardinality: u32) -> u32 {
    highbit32(symbol_cardinality) + 1
}

/// Estimated compressed size in bytes for a table over `count`
/// (`sum(nbBits * count) >> 3`). Mirrors C `HUF_estimateCompressedSize`.
pub(crate) fn estimate_compressed_size(
    table: &HuffmanTable,
    count: &[u32],
    max_symbol_value: usize,
) -> usize {
    let mut nb_bits = 0u64;
    let max_bits = u32::from(table.max_bits);
    for (n, &count_s) in count.iter().enumerate().take(max_symbol_value + 1) {
        let w = table.weights[n];
        if w == 0 {
            continue;
        }
        let nb_bits_sym = max_bits + 1 - u32::from(w);
        nb_bits += u64::from(nb_bits_sym) * u64::from(count_s);
    }
    (nb_bits >> 3) as usize
}

/// Validates a table against a histogram: the header's maxSymbolValue must be
/// at least `max_symbol_value`, and every symbol with count != 0 must be tabled.
/// Mirrors C `HUF_validateCTable`.
pub(crate) fn validate_c_table(
    table: &HuffmanTable,
    count: &[u32],
    max_symbol_value: usize,
) -> bool {
    // C returns false when the header maxSymbolValue is smaller than expected.
    let header_max = table.max_symbol_value().unwrap_or(usize::MAX);
    if header_max < max_symbol_value {
        return false;
    }
    for (n, &count_s) in count.iter().enumerate().take(max_symbol_value + 1) {
        if count_s != 0 && table.weights[n] == 0 {
            return false;
        }
    }
    true
}

/// Mirrors C `HUF_compressWeights`: encodes the 4-bit weight values into an
/// FSE-compressed stream appended to `out`.
///
/// Returns the number of bytes written. Returns 0 or 1 when the FSE path is
/// unusable (caller falls back to the raw 4-bit path).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "docs/3.1.8.10c-a-sequences-huffman.md — consumer lands in 3.1.8.10c-a-iii/iv"
    )
)]
pub(crate) fn compress_weights(weights: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    const MAX_WEIGHTS: usize = 13; // HUF_TABLELOG_MAX + 1
    const MAX_FSE_TABLELOG_FOR_HUFF_HEADER: u32 = 6;

    let wt_size = weights.len();
    if wt_size <= 1 {
        return Ok(0); // Not compressible
    }

    // Scan input and build symbol stats (mirrors C `HIST_count_simple`).
    let mut count = vec![0u32; MAX_WEIGHTS];
    let mut largest_present = 0usize;
    for &w in weights {
        let w = usize::from(w);
        if w >= MAX_WEIGHTS {
            return Err(Error::InvalidHuffmanTable);
        }
        count[w] += 1;
        if w > largest_present {
            largest_present = w;
        }
    }
    let mut max_count = 0u32;
    for &c in &count {
        if c > max_count {
            max_count = c;
        }
    }
    if max_count == u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)? {
        return Ok(1); // only a single symbol in src: rle
    }
    if max_count == 1 {
        return Ok(0); // each symbol present maximum once: not compressible
    }

    let table_log = optimal_table_log(MAX_FSE_TABLELOG_FOR_HUFF_HEADER, wt_size, largest_present);
    let normalized = normalize_count(
        &count,
        largest_present,
        u32::try_from(wt_size).map_err(|_| Error::InvalidHuffmanTable)?,
        table_log,
        false,
    )?;
    let ncount = write_ncount_body(&normalized, largest_present, table_log)?;
    let ct = build_c_table(&normalized, largest_present, table_log)?;
    let fse_bytes = compress_using_c_table(weights, &ct, true)?;

    let h_size = ncount.len() + fse_bytes.len();
    if h_size == 0 {
        return Ok(0); // not enough space for compressed data
    }
    out.extend_from_slice(&ncount);
    out.extend_from_slice(&fse_bytes);
    Ok(h_size)
}

/// Mirrors C `HUF_compress1X_usingCTable`: 1-stream Huffman-coded block.
/// Equivalent to `encode_stream` (byte-identical, verified against the
/// pinned C reference fixture).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "docs/3.1.8.10c-a-sequences-huffman.md — consumer lands in 3.1.8.10c-a-iii/iv"
    )
)]
pub(crate) fn compress_1x(table: &HuffmanTable, symbols: &[u8]) -> Result<Vec<u8>, Error> {
    encode_stream(table, symbols)
}

/// Mirrors C `HUF_compress4X_usingCTable`: 4-stream Huffman-coded block.
/// Equivalent to `encode_stream_4` (byte-identical, verified against the
/// pinned C reference fixture).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "docs/3.1.8.10c-a-sequences-huffman.md — consumer lands in 3.1.8.10c-a-iii/iv"
    )
)]
pub(crate) fn compress_4x(table: &HuffmanTable, symbols: &[u8]) -> Result<Vec<u8>, Error> {
    encode_stream_4(table, symbols)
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

    let mut nodes = vec![Node::default(); TABLE_NODES];
    huf_sort(&mut nodes, counts, max_symbol)?;

    let non_null_rank = huf_build_tree(&mut nodes, u32::try_from(max_symbol).unwrap_or(0))?;

    let max_nb_bits = huf_set_max_height(&mut nodes, non_null_rank, max_table_log)?;
    if max_nb_bits > HUF_TABLELOG_MAX {
        return Err(Error::InvalidHuffmanTable);
    }

    let (weights, codes) =
        huf_build_ctable_from_tree(&nodes, non_null_rank, max_symbol, max_nb_bits)?;

    Ok(HuffmanTable {
        weights,
        max_bits: max_nb_bits,
        codes,
    })
}
/// Chooses the Huffman table log (C: `HUF_optimalTableLog`). For strategies at
/// or above `BtUltra` (`HUF_flags_optimalDepth`), probes each candidate log and
/// keeps the one minimising the estimated total size (compressed size estimate
/// plus header). Otherwise uses the FSE heuristic `FSE_optimalTableLog_internal`.
pub(crate) fn optimal_huff_log(
    counts: &[u32; 256],
    max_symbol_value: usize,
    src_size: usize,
    max_table_log: u8,
    optimal_depth: bool,
) -> u8 {
    let max_table_log_u32 = u32::from(max_table_log);
    if !optimal_depth {
        // FSE_optimalTableLog_internal(maxTableLog, srcSize, maxSymbolValue, 1)
        let src_size_u32 = u32::try_from(src_size).unwrap_or(u32::MAX);
        let max_bits_src = highbit32(src_size_u32.saturating_sub(1)).saturating_sub(1);
        let min_bits_src = highbit32(src_size_u32) + 1;
        let min_bits_symbols = highbit32(u32::try_from(max_symbol_value).unwrap_or(u32::MAX)) + 2;
        let min_bits = min_bits_src.min(min_bits_symbols);
        let mut table_log = max_table_log_u32;
        if table_log == 0 {
            table_log = 11; // FSE_DEFAULT_TABLELOG
        }
        if max_bits_src < table_log {
            table_log = max_bits_src;
        }
        if min_bits > table_log {
            table_log = min_bits;
        }
        table_log = table_log.clamp(5, 12);
        return u8::try_from(table_log).unwrap_or(u8::MAX);
    }

    let symb_cardinality = cardinality(counts, max_symbol_value);
    let min_table_log = min_table_log(symb_cardinality);
    let mut opt_size = usize::MAX - 1;
    let mut opt_log = max_table_log_u32;
    for guess in min_table_log..=max_table_log_u32 {
        let Ok(table) = build_table(counts, u8::try_from(guess).unwrap_or(u8::MAX)) else {
            continue;
        };
        let max_bits = u32::from(table.max_bits);
        if max_bits < guess && guess > min_table_log {
            break;
        }
        let Ok(header) = write_header(&table, 131_072) else {
            continue;
        };
        let h_size = header.len();
        let new_size = estimate_compressed_size(&table, counts, max_symbol_value) + h_size;
        if new_size > opt_size + 1 {
            break;
        }
        if new_size < opt_size {
            opt_size = new_size;
            opt_log = guess;
        }
    }
    u8::try_from(opt_log).unwrap_or(u8::MAX)
}

pub(crate) fn encode_stream(table: &HuffmanTable, symbols: &[u8]) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    let mut container: u64 = 0;
    let mut bit_pos: u32 = 0;
    for &sym in symbols.iter().rev() {
        let weight = table.weights[sym as usize];
        if weight == 0 {
            return Err(Error::InvalidHuffmanCode);
        }
        let nb_bits = u32::from(table.max_bits) + 1 - u32::from(weight);
        if bit_pos + nb_bits > 63 {
            flush(&mut container, &mut bit_pos, &mut bytes)?;
        }
        let code = table.codes[sym as usize];
        container |= u64::from(code) << bit_pos;
        bit_pos += nb_bits;
    }
    container |= 1u64 << bit_pos;
    bit_pos += 1;
    flush(&mut container, &mut bit_pos, &mut bytes)?;
    if !bit_pos.is_multiple_of(8) {
        let byte = u8::try_from((container >> (bit_pos / 8 * 8)) & 0xFF)
            .map_err(|_| Error::UnexpectedEof)?;
        bytes.push(byte);
    }
    Ok(bytes)
}

fn flush(container: &mut u64, bit_pos: &mut u32, bytes: &mut Vec<u8>) -> Result<(), Error> {
    let byte_count = *bit_pos / 8;
    for i in 0..byte_count {
        let byte =
            u8::try_from((*container >> (i * 8)) & 0xFF).map_err(|_| Error::UnexpectedEof)?;
        bytes.push(byte);
    }
    *bit_pos -= byte_count * 8;
    if byte_count * 8 >= 64 {
        *container = 0;
    } else {
        *container >>= byte_count * 8;
    }
    Ok(())
}

/// Encodes `symbols` into a 4-stream Huffman-coded block (jump table + 4 streams).
///
/// # Errors
/// Returns `InvalidHuffmanCode` if a symbol is not present in the table, the
/// stream is too small for 4 streams, or a stream length overflows u16.
pub(crate) fn encode_stream_4(table: &HuffmanTable, symbols: &[u8]) -> Result<Vec<u8>, Error> {
    if symbols.len() < 12 {
        return Err(Error::InvalidHuffmanCode);
    }
    let segment_size = symbols.len().div_ceil(4);
    let mut lengths = [0u16; 3];
    let mut streams = Vec::new();
    let mut offset = 0usize;
    for length in &mut lengths {
        let len = segment_size.min(symbols.len() - offset);
        let encoded = encode_stream(table, &symbols[offset..offset + len])?;
        *length = u16::try_from(encoded.len()).map_err(|_| Error::InvalidHuffmanCode)?;
        streams.push(encoded);
        offset += len;
    }
    let encoded = encode_stream(table, &symbols[offset..])?;
    streams.push(encoded);

    let mut out = Vec::new();
    for length in lengths {
        out.extend_from_slice(&length.to_le_bytes());
    }
    for s in &streams {
        out.extend_from_slice(s);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    // Pinned histogram from an 8192-byte deterministic block (repeated text),
    // captured from the instrumented C reference (target/probe/ref.txt).
    const PINNED_HISTOGRAM: [u32; 256] = [
        1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 1575, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 157, 0, 607, 93, 36, 36, 36, 33, 26, 25,
        25, 25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 158,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 157, 158, 158, 157, 472, 158, 157, 315, 158, 158, 158,
        157, 158, 158, 631, 158, 158, 315, 158, 157, 316, 157, 158, 158, 157, 157, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];

    /// `(nbBits, value)` per symbol from the C reference for `PINNED_HISTOGRAM`.
    const PINNED_CODES: [(usize, u8, u32); 40] = [
        (0, 9, 0),
        (32, 2, 3),
        (46, 6, 2),
        (48, 4, 8),
        (49, 6, 3),
        (50, 8, 1),
        (51, 8, 2),
        (52, 8, 3),
        (53, 8, 4),
        (54, 8, 5),
        (55, 8, 6),
        (56, 8, 7),
        (57, 9, 1),
        (84, 5, 12),
        (97, 6, 4),
        (98, 5, 13),
        (99, 6, 5),
        (100, 6, 6),
        (101, 4, 9),
        (102, 6, 7),
        (103, 6, 8),
        (104, 5, 14),
        (105, 6, 9),
        (106, 6, 10),
        (107, 6, 11),
        (108, 6, 12),
        (109, 6, 13),
        (110, 6, 14),
        (111, 4, 10),
        (112, 6, 15),
        (113, 6, 16),
        (114, 5, 15),
        (115, 6, 17),
        (116, 6, 18),
        (117, 4, 11),
        (118, 6, 19),
        (119, 6, 20),
        (120, 6, 21),
        (121, 6, 22),
        (122, 6, 23),
    ];

    use super::*;
    use crate::decompress::huffman::{HuffmanDecoder, decode_stream, decode_stream_4};
    use std::assert_matches;

    fn counts_from(symbols: &[u8]) -> [u32; 256] {
        let mut counts = [0u32; 256];
        for &s in symbols {
            counts[usize::from(s)] += 1;
        }
        counts
    }

    fn assert_roundtrip(symbols: &[u8]) {
        let counts = counts_from(symbols);
        let table = build_table(&counts, 11).unwrap();
        let decoder = HuffmanDecoder::new(&table.weights).unwrap();
        let src = encode_stream(&table, symbols).unwrap();
        let out = decode_stream(&decoder, &src, symbols.len()).unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn empty_histogram_rejected() {
        let counts = [0u32; 256];
        assert_matches!(build_table(&counts, 11), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn single_symbol_rejected() {
        let mut counts = [0u32; 256];
        counts[7] = 10;
        assert_matches!(build_table(&counts, 11), Err(Error::InvalidHuffmanTable));
    }

    #[test]
    fn matches_c_reference_on_pinned_block() {
        let table = build_table(&PINNED_HISTOGRAM, 11).unwrap();
        assert_eq!(table.max_bits, 9);
        for &(sym, nb_bits, value) in &PINNED_CODES {
            assert_eq!(table.weights[sym], table.max_bits + 1 - nb_bits);
            assert_eq!(table.codes[sym], value);
        }
        // No other symbols present in the pinned histogram are tabled.
        let mut expected = [0u8; 256];
        let mut expected_codes = [0u32; 256];
        for &(sym, nb_bits, value) in &PINNED_CODES {
            expected[sym] = table.max_bits + 1 - nb_bits;
            expected_codes[sym] = value;
        }
        assert_eq!(table.weights, expected);
        assert_eq!(table.codes, expected_codes);
    }

    #[test]
    fn weights_only_for_present_symbols() {
        let symbols = b"aabbccddddeeee";
        let counts = counts_from(symbols);
        let table = build_table(&counts, 11).unwrap();
        for (sym, &w) in table.weights.iter().enumerate() {
            if counts[sym] == 0 {
                assert_eq!(w, 0);
            } else {
                assert!(w >= 1);
            }
        }
    }

    #[test]
    fn roundtrip_two_symbols() {
        assert_roundtrip(b"abababababababab");
    }

    #[test]
    fn roundtrip_four_symbols() {
        assert_roundtrip(b"aabbccddddeeee");
    }

    #[test]
    fn roundtrip_skewed_symbol_distribution() {
        let mut symbols = Vec::new();
        symbols.extend_from_slice(&[0u8; 50]);
        symbols.extend_from_slice(&[1u8; 5]);
        symbols.extend_from_slice(&[2u8; 3]);
        symbols.extend_from_slice(&[3u8; 1]);
        assert_roundtrip(&symbols);
    }

    #[test]
    fn roundtrip_4stream_decodes() {
        let symbols = b"aabbccddeeeffggghhiiijjj";
        let counts = counts_from(symbols);
        let table = build_table(&counts, 11).unwrap();
        let decoder = HuffmanDecoder::new(&table.weights).unwrap();
        let src = encode_stream_4(&table, symbols).unwrap();
        let out = decode_stream_4(&decoder, &src, symbols.len()).unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn encode_stream_rejects_missing_symbol() {
        let mut counts = [0u32; 256];
        counts[1] = 2;
        counts[2] = 2;
        let table = build_table(&counts, 11).unwrap();
        assert_matches!(
            encode_stream(&table, &[123]),
            Err(Error::InvalidHuffmanCode)
        );
    }

    fn parse_fixture() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
        let text = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/huffman/huffman-probe-w17-lit.txt"
        ));
        let mut litbytes = None;
        let mut header = None;
        let mut stream_1x = None;
        let mut stream_4x = None;
        for line in text.lines() {
            if let Some(hex) = line.strip_prefix("litbytes=") {
                litbytes = Some(hex_decode(hex));
            } else if let Some(hex) = line.strip_prefix("header=") {
                header = Some(hex_decode(hex));
            } else if let Some(hex) = line.strip_prefix("1x=") {
                stream_1x = Some(hex_decode(hex));
            } else if let Some(hex) = line.strip_prefix("4x=") {
                stream_4x = Some(hex_decode(hex));
            }
        }
        let litbytes = litbytes.unwrap();
        let header = header.unwrap();
        let stream_1x = stream_1x.unwrap();
        let stream_4x = stream_4x.unwrap();
        (litbytes, header, stream_1x, stream_4x)
    }

    fn hex_decode(hex: &str) -> Vec<u8> {
        let hex = hex.split_whitespace().collect::<Vec<_>>().join("");
        let mut out = Vec::with_capacity(hex.len() / 2);
        let mut chars = hex.chars();
        while let (Some(hi), Some(lo)) = (chars.next(), chars.next()) {
            let hi = hi.to_digit(16).unwrap();
            let lo = lo.to_digit(16).unwrap();
            out.push(u8::try_from((hi << 4) | lo).unwrap());
        }
        out
    }

    #[test]
    fn pinned_block_streams_match_c_reference() {
        let (symbols, _header, stream_1x, stream_4x) = parse_fixture();
        let counts = counts_from(&symbols);
        let table = build_table(&counts, 11).unwrap();
        let encoded_1x = encode_stream(&table, &symbols).unwrap();
        assert_eq!(encoded_1x, stream_1x);
        let encoded_4x = encode_stream_4(&table, &symbols).unwrap();
        assert_eq!(encoded_4x, stream_4x);

        assert_eq!(compress_1x(&table, &symbols).unwrap(), encoded_1x);
        assert_eq!(compress_4x(&table, &symbols).unwrap(), encoded_4x);
    }

    #[test]
    fn cardinality_counts_present_symbols() {
        let count = [3u32, 0, 2, 0, 1];
        assert_eq!(cardinality(&count, 4), 3);
    }

    #[test]
    fn min_table_log_is_highbit_plus_one() {
        assert_eq!(min_table_log(1), 1);
        assert_eq!(min_table_log(2), 2);
        assert_eq!(min_table_log(3), 2);
        assert_eq!(min_table_log(5), 3);
    }

    #[test]
    fn estimate_compressed_size_positive_for_present_table() {
        let mut counts = [0u32; 256];
        counts[0] = 3;
        counts[1] = 2;
        counts[2] = 3;
        counts[3] = 2;
        counts[4] = 3;
        let table = build_table(&counts, 11).unwrap();
        assert!(estimate_compressed_size(&table, &counts, 4) > 0);
    }

    #[test]
    fn validate_c_table_rejects_missing_symbol() {
        let mut counts = [0u32; 256];
        counts[0] = 12;
        counts[1] = 12;
        let table = build_table(&counts, 11).unwrap();
        assert!(validate_c_table(&table, &counts, 1));

        let mut missing = counts;
        missing[2] = 1; // symbol 2 present in counts but has no table weight
        assert!(!validate_c_table(&table, &missing, 2));
    }

    #[test]
    fn compress_weights_rle_marker_and_zero_paths() {
        let weights = [2u8; 4];
        let mut out = Vec::new();
        assert_eq!(compress_weights(&weights, &mut out).unwrap(), 1);

        let weights = [1u8];
        let mut out = Vec::new();
        assert_eq!(compress_weights(&weights, &mut out).unwrap(), 0);

        let weights = [1u8, 2, 3];
        let mut out = Vec::new();
        assert_eq!(compress_weights(&weights, &mut out).unwrap(), 0);
    }

    #[test]
    fn compress_weights_fse_path_produces_bytes() {
        let weights = [1u8, 1, 2, 2, 3, 3, 4, 4];
        let mut out = Vec::new();
        let h_size = compress_weights(&weights, &mut out).unwrap();
        assert!(h_size > 1);
        assert_eq!(out.len(), h_size);
    }

    #[test]
    fn pinned_block_header_matches_c_reference() {
        let (symbols, header, _s1x, _s4x) = parse_fixture();
        let counts = counts_from(&symbols);
        let table = build_table(&counts, 11).unwrap();
        let hdr = write_header(&table, 4096).unwrap();
        assert_eq!(hdr, header);
    }
}
