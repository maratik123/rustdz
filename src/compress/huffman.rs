//! Huffman table building and literals encoding (Phase 3).

use crate::error::Error;

/// Number of nodes in the tree arrays (`2 * (HUF_SYMBOLVALUE_MAX + 1)`).
const TABLE_NODES: usize = 2 * 256;
/// First parent-node index (`HUF_SYMBOLVALUE_MAX + 1`).
const STARTNODE: usize = 256;
/// Sentinel for an undefined rankLast entry (`0xF0F0F0F0` in C).
const NO_SYMBOL: usize = 0xF0F0_F0F0;

#[derive(Debug, Default, Clone, Copy)]
struct Node {
    count: u32,
    parent: usize,
    nb_bits: u8,
}

/// A canonical Huffman table built from per-symbol counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HuffmanTable {
    /// Per-symbol weight (1..=15 for present symbols, 0 otherwise).
    weights: [u8; 256],
    /// Depth of the table (number of bits in the canonical code).
    max_bits: u8,
    /// Canonical code per present symbol (0 otherwise).
    codes: [u32; 256],
}

impl HuffmanTable {
    /// Per-symbol canonical weight (1..=15 for present symbols, 0 otherwise).
    pub(crate) const fn weights(&self) -> &[u8; 256] {
        &self.weights
    }
}

/// Builds a canonical Huffman table from the per-symbol histogram.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if no symbol is present, if a single symbol is
/// present (the reference implementation RLE-encodes single-symbol input instead),
/// or if the tree cannot be built within `max_table_log` bits.
pub(crate) fn build_table(counts: &[u32; 256], max_table_log: u8) -> Result<HuffmanTable, Error> {
    if max_table_log == 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut max_symbol = None;
    for (i, &c) in counts.iter().enumerate() {
        if c > 0 {
            max_symbol = Some(i);
        }
    }
    let alphabet_size = max_symbol.map_or(0, |s| s + 1);
    if alphabet_size == 0 {
        return Err(Error::InvalidHuffmanTable);
    }

    // Sort by count descending; stable sort keeps symbol index order within
    // equal counts (matching the decoder's tie-break convention).
    let mut sorted: Vec<usize> = (0..alphabet_size).collect();
    sorted.sort_by(|&a, &b| counts[b].cmp(&counts[a]));

    let (mut nodes, non_null) = build_tree(counts, &sorted, alphabet_size)?;

    // Enforce max height (HUF_setMaxHeight).
    let max_bits = enforce_max_height(&mut nodes, non_null, max_table_log)?;
    if max_bits > 11 {
        return Err(Error::InvalidHuffmanTable);
    }

    // Convert nb_bits to weights, then assign canonical codes in symbol order
    // within each rank (stable sort by weight keeps symbol index order).
    let mut weights = [0u8; 256];
    for (rank, &sym) in sorted.iter().enumerate() {
        if nodes[rank].count > 0 {
            weights[sym] = max_bits + 1 - nodes[rank].nb_bits;
        }
    }
    let mut codes = [0u32; 256];
    let mut symbol_order: Vec<usize> = (0..alphabet_size).filter(|&s| weights[s] > 0).collect();
    symbol_order.sort_by_key(|&s| weights[s]);
    let mut u_start = 0usize;
    for &s in &symbol_order {
        let w = u32::from(weights[s]);
        let length = 1usize << (w - 1);
        codes[s] = u32::try_from(u_start >> (w - 1)).map_err(|_| Error::InvalidHuffmanTable)?;
        u_start += length;
    }

    Ok(HuffmanTable {
        weights,
        max_bits,
        codes,
    })
}

/// `HUF_sort/HUF_buildTree`: sorts symbols by count descending and builds the unlimited-height tree.
fn build_tree(
    counts: &[u32; 256],
    sorted: &[usize],
    alphabet_size: usize,
) -> Result<(Vec<Node>, usize), Error> {
    let mut nodes = vec![Node::default(); TABLE_NODES];
    for (rank, &sym) in sorted.iter().enumerate() {
        nodes[rank].count = counts[sym];
    }
    let mut non_null = 0usize;
    while non_null < alphabet_size && nodes[non_null].count > 0 {
        non_null += 1;
    }
    if non_null < 2 {
        // A single nonzero symbol is RLE-encoded by the caller, not tabled.
        return Err(Error::InvalidHuffmanTable);
    }
    non_null -= 1; // position of the last nonzero-count symbol

    let low_s = non_null;
    let node_root = STARTNODE + non_null - 1;
    nodes[STARTNODE].count = nodes[low_s].count + nodes[low_s - 1].count;
    nodes[low_s].parent = STARTNODE;
    nodes[low_s - 1].parent = STARTNODE;
    let initial_node = STARTNODE + 1;
    // After decrementing twice, lowS starts at non_null - 2 and may be -1; the
    // C code uses a fake barrier entry (1<<31) to stand in for the negative index.
    // Keep lowS as isize and treat a negative value as the barrier.
    let mut low_first: isize = non_null.cast_signed() - 2;
    let mut low_n2: isize = STARTNODE.cast_signed();
    if node_root >= initial_node {
        for node in nodes
            .iter_mut()
            .skip(initial_node)
            .take(node_root - initial_node + 1)
        {
            node.count = 1u32 << 30;
        }
    }

    let mut node_nb = initial_node;
    while node_nb <= node_root {
        // HUF_buildTree: two candidates, re-evaluating the condition between
        // them (faithful port of the C code).
        let low_s_count = if low_first < 0 {
            1u32 << 31
        } else {
            nodes[low_first.cast_unsigned()].count
        };
        let n1 = if low_s_count < nodes[low_n2.cast_unsigned()].count {
            let v = low_first;
            low_first -= 1;
            v
        } else {
            let v = low_n2;
            low_n2 += 1;
            v
        };
        let low_s_count = if low_first < 0 {
            1u32 << 31
        } else {
            nodes[low_first.cast_unsigned()].count
        };
        let n2 = if low_s_count < nodes[low_n2.cast_unsigned()].count {
            let v = low_first;
            low_first -= 1;
            v
        } else {
            let v = low_n2;
            low_n2 += 1;
            v
        };
        if n1 < 0 || n2 < 0 {
            return Err(Error::InvalidHuffmanTable);
        }
        let (n1, n2) = (n1.cast_unsigned(), n2.cast_unsigned());
        nodes[node_nb].count = nodes[n1].count + nodes[n2].count;
        nodes[n1].parent = node_nb;
        nodes[n2].parent = node_nb;
        node_nb += 1;
    }

    // Distribute bit counts (unlimited tree height).
    nodes[node_root].nb_bits = 0;
    for n in (STARTNODE..node_root).rev() {
        let parent = nodes[n].parent;
        nodes[n].nb_bits = nodes[parent].nb_bits + 1;
    }
    for i in 0..=non_null {
        let parent = nodes[i].parent;
        nodes[i].nb_bits = nodes[parent].nb_bits + 1;
    }

    Ok((nodes, non_null))
}

/// `HUF_setMaxHeight`: adjust the tree so every symbol uses at most `target_nb_bits`.
fn enforce_max_height(
    nodes: &mut [Node],
    last_non_null: usize,
    target_nb_bits: u8,
) -> Result<u8, Error> {
    let largest_bits = nodes[last_non_null].nb_bits;
    if largest_bits <= target_nb_bits {
        return Ok(largest_bits);
    }
    let (mut total_cost, n) =
        adjust_oversized_ranks(nodes, last_non_null, target_nb_bits, largest_bits)?;
    if total_cost == 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut rank_last = [NO_SYMBOL; 14];
    init_rank_last(nodes, n, target_nb_bits, &mut rank_last);
    while total_cost > 0 {
        total_cost = pay_cost(nodes, &mut rank_last, target_nb_bits, total_cost)?;
    }
    while total_cost < 0 {
        total_cost = repay_cost(
            nodes,
            &mut rank_last,
            n,
            last_non_null,
            target_nb_bits,
            total_cost,
        )?;
    }
    Ok(target_nb_bits)
}

/// Clamp any oversized ranks to `target_nb_bits` and compute the normalized excess cost.
/// Also returns the index of the last node below the target rank (stops at the first
/// symbol using fewer bits than `target_nb_bits`).
fn adjust_oversized_ranks(
    nodes: &mut [Node],
    last_non_null: usize,
    target_nb_bits: u8,
    largest_bits: u8,
) -> Result<(i64, isize), Error> {
    let base_cost: u64 = 1u64 << (largest_bits - target_nb_bits);
    let mut total_cost: i64 = 0;
    let mut n: isize = last_non_null.cast_signed();
    while u32::from(nodes[n.cast_unsigned()].nb_bits) > u32::from(target_nb_bits) {
        let nb_bits = nodes[n.cast_unsigned()].nb_bits;
        total_cost += base_cost.cast_signed() - i64::from(1u32 << (largest_bits - nb_bits));
        nodes[n.cast_unsigned()].nb_bits = target_nb_bits;
        n -= 1;
    }
    if n < 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    while nodes[n.cast_unsigned()].nb_bits == target_nb_bits {
        n -= 1;
        if n < 0 {
            return Err(Error::InvalidHuffmanTable);
        }
    }
    total_cost >>= largest_bits - target_nb_bits;
    Ok((total_cost, n))
}

/// Populate `rank_last`: the last (smallest by count) symbol of each rank.
fn init_rank_last(nodes: &[Node], n: isize, target_nb_bits: u8, rank_last: &mut [usize; 14]) {
    let mut current_nb_bits = u32::from(target_nb_bits);
    for pos in (0..=n.cast_unsigned()).rev() {
        if u32::from(nodes[pos].nb_bits) >= current_nb_bits {
            continue;
        }
        current_nb_bits = u32::from(nodes[pos].nb_bits);
        let rank_index = u32::from(target_nb_bits) - current_nb_bits;
        rank_last[rank_index as usize] = pos;
    }
}

/// Pay one rank of excess cost: increase the bit width of the smallest symbol of the
/// chosen rank, then fix up the new and old ranks.
fn pay_cost(
    nodes: &mut [Node],
    rank_last: &mut [usize; 14],
    target_nb_bits: u8,
    total_cost: i64,
) -> Result<i64, Error> {
    let mut n_bits_to_decrease = total_cost.cast_unsigned().ilog2() + 1;
    while n_bits_to_decrease > 1 {
        let high_pos = rank_last[n_bits_to_decrease as usize];
        let low_pos = rank_last[(n_bits_to_decrease - 1) as usize];
        if high_pos == NO_SYMBOL {
            n_bits_to_decrease -= 1;
            continue;
        }
        if low_pos == NO_SYMBOL {
            break;
        }
        let high_total = nodes[high_pos].count;
        let low_total = 2 * u64::from(nodes[low_pos].count);
        if u64::from(high_total) <= low_total {
            break;
        }
        n_bits_to_decrease -= 1;
    }
    while rank_last[n_bits_to_decrease as usize] == NO_SYMBOL {
        n_bits_to_decrease += 1;
        if n_bits_to_decrease > 12 {
            return Err(Error::InvalidHuffmanTable);
        }
    }
    let remaining = total_cost - (1i64 << (n_bits_to_decrease - 1));
    let rank_pos = rank_last[n_bits_to_decrease as usize];
    nodes[rank_pos].nb_bits += 1;
    if rank_last[(n_bits_to_decrease - 1) as usize] == NO_SYMBOL {
        rank_last[(n_bits_to_decrease - 1) as usize] = rank_pos;
    }
    if rank_pos == 0 {
        rank_last[n_bits_to_decrease as usize] = NO_SYMBOL;
    } else {
        let new_pos = rank_pos - 1;
        rank_last[n_bits_to_decrease as usize] = new_pos;
        if u32::from(nodes[new_pos].nb_bits) != u32::from(target_nb_bits) - n_bits_to_decrease {
            rank_last[n_bits_to_decrease as usize] = NO_SYMBOL;
        }
    }
    Ok(remaining)
}

/// Repay normalized cost: move the smallest nodes of the lowest rank up one rank.
const fn repay_cost(
    nodes: &mut [Node],
    rank_last: &mut [usize; 14],
    n: isize,
    last_non_null: usize,
    target_nb_bits: u8,
    total_cost: i64,
) -> Result<i64, Error> {
    if rank_last[1] == NO_SYMBOL {
        let mut p = n;
        while nodes[p.cast_unsigned()].nb_bits == target_nb_bits {
            p -= 1;
            if p < 0 {
                return Err(Error::InvalidHuffmanTable);
            }
        }
        nodes[(p + 1).cast_unsigned()].nb_bits -= 1;
        rank_last[1] = (p + 1).cast_unsigned();
        return Ok(total_cost + 1);
    }
    let rank_pos = rank_last[1];
    if rank_pos >= last_non_null {
        return Err(Error::InvalidHuffmanTable);
    }
    nodes[rank_pos + 1].nb_bits -= 1;
    rank_last[1] += 1;
    Ok(total_cost + 1)
}

/// Encodes `symbols` into a 1-stream Huffman-coded block.
///
/// # Errors
/// Returns `InvalidHuffmanCode` if a symbol is not present in the table.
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
}
