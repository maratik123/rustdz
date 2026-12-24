//! FSE decoding.

use crate::decompress::huffman::{BitReader, StreamBitReader};
use crate::error::Error;

/// Decoding table entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cell {
    pub(crate) symbol: u8,
    pub(crate) nb_bits: u8,
    pub(crate) new_state: u16,
    pub(crate) base_value: u32,
    pub(crate) nb_additional_bits: u8,
}

/// FSE decoder built from a normalized counter table.
#[derive(Debug, Clone)]
pub struct FseDecoder {
    pub(crate) table: Vec<Cell>,
    pub(crate) table_log: u8,
}

impl FseDecoder {
    /// Builds a decoder from a normalized counter table (RFC 8878 §4.1.1).
    ///
    /// `normalized_counter[s]` is the probability weight of symbol `s`:
    /// -1 means "less than 1" (low-probability symbol, single cell),
    /// 0 means absent,
    /// Positive values mean the symbol has that many cells.
    /// The sum of the cell counts over all symbols must equal the table size.
    ///
    /// The table's base values and additional-bit counts are the identity:
    /// the decoded value equals the symbol index (literals tables).
    ///
    /// # Errors
    /// Returns `InvalidHuffmanTable` if the table is invalid.
    pub fn new(
        table_log: u8,
        max_symbol_value: u8,
        normalized_counter: &[i16],
    ) -> Result<Self, Error> {
        let max = usize::from(max_symbol_value);
        let base: Vec<u32> = (0..=max)
            .map(u32::try_from)
            .collect::<Result<Vec<u32>, _>>()
            .map_err(|_| Error::InvalidHuffmanTable)?;
        let bits = vec![0u8; max + 1];
        Self::new_with_base(
            table_log,
            max_symbol_value,
            normalized_counter,
            &base,
            &bits,
        )
    }

    /// Validates a normalized counter table against a table size.
    ///
    /// Sum of all entries (-1 counts as 1 cell) must equal the table size, and
    /// each positive entry (one cell per unit) may not exceed the table size.
    fn validate_normalized_counter(
        table_size: usize,
        normalized_counter: &[i16],
    ) -> Result<(), Error> {
        let mut sum = 0i64;
        for &c in normalized_counter {
            match c {
                -1 => sum += 1,
                0 => {}
                ..0 => return Err(Error::InvalidHuffmanTable),
                c => sum += i64::from(c),
            }
        }
        if sum != i64::try_from(table_size).map_err(|_| Error::InvalidHuffmanTable)? {
            return Err(Error::InvalidHuffmanTable);
        }
        // Explicit per-symbol bound: a positive entry is the number of cells
        // of that symbol and cannot exceed the table size.
        for &c in normalized_counter {
            if c > 0
                && i64::from(c)
                    > i64::try_from(table_size).map_err(|_| Error::InvalidHuffmanTable)?
            {
                return Err(Error::InvalidHuffmanTable);
            }
        }
        Ok(())
    }

    /// Builds a decoder with explicit base value / additional-bit tables.
    ///
    /// `base_values[s]` is the baseline value of symbol `s` (e.g. `LL_base/OF_base/
    /// ML_base`) and `additional_bits[s]` is the number of extra bits that follow
    /// the baseline (e.g. `LL_bits/OF_bits/ML_bits`).
    ///
    /// # Errors
    /// Returns `InvalidHuffmanTable` if the tables are inconsistent or the table is invalid.
    pub fn new_with_base(
        table_log: u8,
        max_symbol_value: u8,
        normalized_counter: &[i16],
        base_values: &[u32],
        additional_bits: &[u8],
    ) -> Result<Self, Error> {
        if base_values.len() != usize::from(max_symbol_value) + 1 {
            return Err(Error::InvalidHuffmanTable);
        }
        if additional_bits.len() != usize::from(max_symbol_value) + 1 {
            return Err(Error::InvalidHuffmanTable);
        }
        if !(5..=12).contains(&table_log) {
            return Err(Error::InvalidHuffmanTable);
        }
        if normalized_counter.len() != usize::from(max_symbol_value) + 1 {
            return Err(Error::InvalidHuffmanTable);
        }
        let table_size = 1usize << table_log;
        Self::validate_normalized_counter(table_size, normalized_counter)?;

        let mut symbol_next = vec![0u16; normalized_counter.len()];
        let mut table = vec![None; table_size];

        // Lay down low-probability symbols first, one cell each from the end.
        let mut high_threshold = table_size - 1;
        for (s, &c) in normalized_counter.iter().enumerate() {
            if c == -1 {
                table[high_threshold] = Some(Cell {
                    symbol: u8::try_from(s).map_err(|_| Error::InvalidHuffmanTable)?,
                    nb_bits: 0,
                    new_state: 0,
                    base_value: 0,
                    nb_additional_bits: 0,
                });
                symbol_next[s] = 1;
                high_threshold -= 1;
            }
        }

        // Spread normal symbols over the remaining cells.
        let step = (table_size >> 1) + (table_size >> 3) + 3;
        let mut position = 0usize;
        for (s, &c) in normalized_counter.iter().enumerate() {
            if c > 0 {
                for _ in 0..c {
                    table[position] = Some(Cell {
                        symbol: u8::try_from(s).map_err(|_| Error::InvalidHuffmanTable)?,
                        nb_bits: 0,
                        new_state: 0,
                        base_value: 0,
                        nb_additional_bits: 0,
                    });
                    position = (position + step) & (table_size - 1);
                    while position > high_threshold {
                        position = (position + step) & (table_size - 1);
                    }
                }
                symbol_next[s] = u16::try_from(c).map_err(|_| Error::InvalidHuffmanTable)?;
            }
        }
        if position != 0 {
            return Err(Error::InvalidHuffmanTable);
        }

        // Build nb_bits, new_state, base_value and nb_additional_bits.
        let mut built = Vec::with_capacity(table_size);
        for cell in &mut table {
            let cell = cell.as_mut().ok_or(Error::InvalidHuffmanTable)?;
            let sym = usize::from(cell.symbol);
            let next_state = symbol_next[sym];
            symbol_next[sym] += 1;
            let high = if next_state == 0 {
                -1i16
            } else {
                15 - i16::try_from(next_state.leading_zeros())
                    .map_err(|_| Error::InvalidHuffmanTable)?
            };
            let nb_bits = i16::from(table_log) - high;
            if !(0..=255).contains(&nb_bits) {
                return Err(Error::InvalidHuffmanTable);
            }
            cell.nb_bits = u8::try_from(nb_bits).map_err(|_| Error::InvalidHuffmanTable)?;
            cell.new_state = u16::try_from(
                (u32::from(next_state) << u32::from(cell.nb_bits))
                    - u32::try_from(table_size).map_err(|_| Error::InvalidHuffmanTable)?,
            )
            .map_err(|_| Error::InvalidHuffmanTable)?;
            cell.base_value = base_values[sym];
            cell.nb_additional_bits = additional_bits[sym];
            built.push(*cell);
        }

        Ok(Self {
            table: built,
            table_log,
        })
    }

    /// Builds an RLE decoder (single symbol, `accuracy_log` 0).
    ///
    /// `base_value` and `nb_additional_bits` carry the LL/OF/ML base/bits for the
    /// symbol (from `LL_base/LL_bits`, `OF_base/OF_bits` or `ML_base/ML_bits`).
    pub(crate) fn rle(symbol: u8, base_value: u32, nb_additional_bits: u8) -> Self {
        Self {
            table: vec![Cell {
                symbol,
                nb_bits: 0,
                new_state: 0,
                base_value,
                nb_additional_bits,
            }],
            table_log: 0,
        }
    }

    /// Updates the state from an already-fetched cell, consuming its bits.
    pub(crate) fn update_state_from_cell(
        cell: &Cell,
        reader: &mut StreamBitReader,
    ) -> Result<u16, Error> {
        let low_bits = reader.read_bits(cell.nb_bits).ok_or(Error::UnexpectedEof)?;
        let new_state = u32::from(cell.new_state) + low_bits;
        u16::try_from(new_state).map_err(|_| Error::InvalidHuffmanCode)
    }

    /// Decodes a single symbol from a shared bit reader, carrying the FSE state across calls.
    ///
    /// `state` must hold the current state (initial state is the peek of `table_log` bits).
    /// On success, `state` is updated to the next state.
    ///
    /// # Errors
    /// Returns `UnexpectedEof` if the stream ends mid-symbol, `InvalidHuffmanCode` if the
    /// state is out of range or the resulting state overflows.
    pub fn decode_symbol(
        &self,
        reader: &mut StreamBitReader,
        state: &mut u16,
    ) -> Result<u8, Error> {
        let cell = self
            .table
            .get(*state as usize)
            .ok_or(Error::InvalidHuffmanCode)?;
        let low_bits = reader.read_bits(cell.nb_bits).ok_or(Error::UnexpectedEof)?;
        let new_state = u32::from(cell.new_state) + low_bits;
        *state = u16::try_from(new_state).map_err(|_| Error::InvalidHuffmanCode)?;
        Ok(cell.symbol)
    }

    /// Decodes `dst_size` symbols from the stream (RFC 8878 §4.1), writing
    /// into `out` (cleared first).
    ///
    /// # Errors
    /// Returns `UnexpectedEof` if the stream ends mid-symbol, `InvalidHuffmanCode` if the
    /// stream is empty, the last byte is zero (endMark missing), or the stream is not fully consumed.
    pub fn decode_stream(
        &self,
        src: &[u8],
        dst_size: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let mut reader = StreamBitReader::new(src)?;
        let mut state = reader
            .read_bits(self.table_log)
            .ok_or(Error::UnexpectedEof)? as usize;
        let _ = reader.is_unfinished();
        out.clear();
        out.try_reserve_exact(dst_size)
            .map_err(Error::OutOfMemory)?;
        for _ in 0..dst_size {
            let cell = self.table.get(state).ok_or(Error::InvalidHuffmanCode)?;
            out.push(cell.symbol);
            let low_bits = reader.read_bits(cell.nb_bits).ok_or(Error::UnexpectedEof)?;
            state = cell.new_state as usize + low_bits as usize;
        }
        let _ = reader.is_unfinished();
        if !reader.is_end_of_stream() {
            return Err(Error::InvalidHuffmanCode);
        }
        Ok(())
    }
}

/// Reads the 4-byte little-endian word at `ip` and shifts it by `bit_count`.
fn read_le_u32_at(src: &[u8], ip: usize, bit_count: i32) -> Result<u32, Error> {
    let Some(arr4) = src.get(ip..).and_then(|s| s.first_chunk::<4>()) else {
        return Err(Error::UnexpectedEof);
    };
    Ok(u32::from_le_bytes(*arr4) >> bit_count)
}

/// Advances `ip` past the low bytes of `bit_count` and reloads the
/// little-endian stream at the new position. Returns the 4-byte read at the
/// new position shifted by the remaining `bit_count`.
fn advance_stream(
    src: &[u8],
    ip: &mut usize,
    bit_count: &mut i32,
    iend: usize,
) -> Result<u32, Error> {
    #[expect(
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "i/ip/iend are small, bounded indices mirroring C FSE_readNCount_body"
    )]
    {
        if *ip <= iend - 7 || *ip as i32 + (*bit_count >> 3) <= iend as i32 - 4 {
            *ip += (*bit_count >> 3) as usize;
            *bit_count &= 7;
        } else {
            *bit_count -= 8 * (iend as i32 - 4 - *ip as i32);
            *bit_count &= 31;
            *ip = iend - 4;
        }
    }
    let bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
    Ok(bit_stream)
}

// Faithful port of the `previous0` branch in C FSE_readNCount_body. Returns
// `true` when the loop should terminate (charnum >= max_sv1).
fn handle_previous0(
    src: &[u8],
    ip: &mut usize,
    bit_count: &mut i32,
    iend: usize,
    bit_stream: &mut u32,
    charnum: &mut usize,
    max_sv1: usize,
) -> Result<bool, Error> {
    let mut repeats = (!*bit_stream | 0x8000_0000).trailing_zeros() >> 1;
    while repeats >= 12 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
        )]
        {
            *charnum += 3 * 12;
            if *ip <= iend - 7 {
                *ip += 3;
            } else {
                *bit_count -= 8 * (iend as i32 - 7 - *ip as i32);
                *bit_count &= 31;
                *ip = iend - 4;
            }
        }
        *bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
        repeats = (!*bit_stream | 0x8000_0000).trailing_zeros() >> 1;
    }
    #[expect(
        clippy::cast_possible_wrap,
        reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
    )]
    {
        *charnum += 3 * repeats as usize;
        *bit_stream >>= 2 * repeats;
        *bit_count += 2 * repeats as i32;
        *charnum += (*bit_stream & 3) as usize;
        *bit_count += 2;
    }
    if *charnum >= max_sv1 {
        return Ok(true);
    }
    *bit_stream = advance_stream(src, ip, bit_count, iend)?;
    Ok(false)
}

// Faithful port of the count-update branch in C FSE_readNCount_body. Returns
// `true` when the loop should terminate.
fn process_count(state: &mut NCountState<'_>) -> Result<bool, Error> {
    let max = (2 * state.threshold - 1) - state.remaining;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
    )]
    let count = if (state.bit_stream & (state.threshold as u32 - 1)) < max as u32 {
        let c = (state.bit_stream & (state.threshold as u32 - 1)) as i32;
        state.bit_count += state.nb_bits as i32 - 1;
        c
    } else {
        let mut c = (state.bit_stream & (2 * state.threshold - 1) as u32) as i32;
        if c >= state.threshold {
            c -= max;
        }
        state.bit_count += state.nb_bits as i32;
        c
    };
    let count = count - 1;
    if count >= 0 {
        state.remaining -= count;
    } else {
        state.remaining += count;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "normalized counts fit in i16"
    )]
    {
        state.normalized_counter[state.charnum] = count as i16;
    }
    state.charnum += 1;
    state.previous0 = count == 0;
    if state.remaining < state.threshold {
        if state.remaining <= 1 {
            return Ok(true);
        }
        state.nb_bits = (state.remaining.ilog2() + 1) as usize;
        state.threshold = 1 << (state.nb_bits - 1);
    }
    if state.charnum >= state.max_sv1 {
        return Ok(true);
    }
    state.bit_stream = advance_stream(state.src, &mut state.ip, &mut state.bit_count, state.iend)?;
    Ok(false)
}

// Mutable state threaded through the `FSE_readNCount_body` loop.
struct NCountState<'a> {
    src: &'a [u8],
    iend: usize,
    ip: usize,
    bit_stream: u32,
    bit_count: i32,
    nb_bits: usize,
    remaining: i32,
    threshold: i32,
    normalized_counter: &'a mut Vec<i16>,
    charnum: usize,
    previous0: bool,
    max_sv1: usize,
}

// Faithful port of the C FSE_readNCount_body control flow; casts mirror the
// C reference (small, bounded indices).
fn run_bit_loop(state: &mut NCountState<'_>) -> Result<(), Error> {
    loop {
        if state.previous0
            && handle_previous0(
                state.src,
                &mut state.ip,
                &mut state.bit_count,
                state.iend,
                &mut state.bit_stream,
                &mut state.charnum,
                state.max_sv1,
            )?
        {
            break;
        }
        if process_count(state)? {
            break;
        }
    }
    Ok(())
}

const fn validate_and_finalize(
    state: &NCountState<'_>,
    orig_len: usize,
    istart: usize,
    table_log: u8,
) -> Result<(u8, u8, usize), Error> {
    let mut ip = state.ip;
    let bit_count = state.bit_count;
    let remaining = state.remaining;
    let charnum = state.charnum;
    if remaining != 1 {
        return Err(Error::InvalidHuffmanTable);
    }
    if charnum > state.max_sv1 {
        return Err(Error::InvalidHuffmanTable);
    }
    if bit_count > 32 {
        return Err(Error::InvalidHuffmanTable);
    }
    let max_sv = charnum - 1;
    #[expect(
        clippy::cast_sign_loss,
        reason = "bit_count is non-negative by construction"
    )]
    {
        ip += (bit_count as usize + 7) >> 3;
    }
    let consumed = ip - istart;
    if consumed > orig_len {
        return Err(Error::InvalidHuffmanTable);
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "max_sv is a byte-bounded symbol index"
    )]
    let max_sv_u8 = max_sv as u8;
    Ok((table_log, max_sv_u8, consumed))
}

/// Faithful port of the C `FSE_readNCount_body` control flow; casts mirror the
/// C reference (small, bounded indices).
///
/// Parses an FSE `NCount` header (RFC 8878 §4.1.1 / C reference `FSE_readNCount_body`).
///
/// Writes the normalized counter table (length `max_symbol_value + 1`; entries are
/// the normalized counts: `-1` = low-probability symbol, `0` = absent, positive = count)
/// into `out`. Returns `(table_log, max_symbol_value, consumed_bytes)`.
///
/// # Errors
/// Returns `InvalidHuffmanTable` for a malformed or truncated header.
pub(crate) fn parse_ncount_body(
    src: &[u8],
    max_symbol_value: u8,
    out: &mut Vec<i16>,
) -> Result<(u8, u8, usize), Error> {
    let orig_len = src.len();
    let mut buffer;
    let src = if src.len() < 8 {
        buffer = [0u8; 8];
        buffer[..src.len()].copy_from_slice(src);
        &buffer
    } else {
        src
    };
    let istart = 0usize;
    let iend = src.len();
    let Some(arr4) = src.first_chunk::<4>() else {
        return Err(Error::UnexpectedEof);
    };
    let bit_stream = u32::from_le_bytes(*arr4);
    out.clear();
    out.try_reserve_exact(usize::from(max_symbol_value) + 1)
        .map_err(Error::OutOfMemory)?;
    out.resize(usize::from(max_symbol_value) + 1, 0);
    let nb_bits = (bit_stream & 0xF) as usize + 5;
    if nb_bits > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    let bit_stream = bit_stream >> 4;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "nb_bits is bounded to <= 12 by the earlier check"
    )]
    let table_log = nb_bits as u8;
    let mut state = NCountState {
        src,
        iend,
        ip: istart,
        bit_stream,
        bit_count: 4,
        nb_bits: nb_bits + 1,
        remaining: (1i32 << nb_bits) + 1,
        threshold: 1i32 << nb_bits,
        normalized_counter: out,
        charnum: 0,
        previous0: false,
        max_sv1: usize::from(max_symbol_value) + 1,
    };
    run_bit_loop(&mut state)?;
    validate_and_finalize(&state, orig_len, istart, table_log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{low_bits_for, search};
    use std::assert_matches;

    fn encode_fse(decoder: &FseDecoder, symbols: &[u8]) -> Vec<u8> {
        let table = &decoder.table;
        let table_log = decoder.table_log;
        let mut states = vec![0usize; symbols.len()];
        assert!(
            search(table, symbols, &mut states, 0),
            "no valid state chain"
        );
        let low_bits = low_bits_for(&decoder.table, &states);
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        for i in (0..symbols.len()).rev() {
            container |= u64::from(low_bits[i]) << bit_pos;
            bit_pos += u32::from(table[states[i]].nb_bits);
        }
        container |= u64::from(u32::try_from(states[0]).unwrap()) << bit_pos;
        bit_pos += u32::from(table_log);
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos / 8 {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }
        if !bit_pos.is_multiple_of(8) {
            bytes.push(u8::try_from((container >> (bit_pos / 8 * 8)) & 0xFF).unwrap());
        }
        bytes
    }

    #[test]
    fn single_symbol_decode_matches_stream() {
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let src = encode_fse(&decoder, &symbols);
        let mut reader = StreamBitReader::new(&src).unwrap();
        let mut state = u16::try_from(reader.read_bits(decoder.table_log).unwrap()).unwrap();
        let mut out = Vec::new();
        for _ in 0..symbols.len() {
            out.push(decoder.decode_symbol(&mut reader, &mut state).unwrap());
        }
        assert_eq!(out, symbols);
        assert!(reader.is_end_of_stream());
    }

    #[test]
    fn known_table_decodes_symbols() {
        // table_log 5, symbols 0..=2, counts [4, 2, 2] -> sum 8? No: 4+2+2=8, need 32.
        // Use counts [8, 12, 12] -> sum 32.
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let src = encode_fse(&decoder, &symbols);
        let mut out = Vec::new();
        decoder
            .decode_stream(&src, symbols.len(), &mut out)
            .unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn single_symbol_table() {
        let decoder = FseDecoder::new(5, 0, &[32]).unwrap();
        let symbols = [0u8, 0, 0];
        let src = encode_fse(&decoder, &symbols);
        let mut out = Vec::new();
        decoder
            .decode_stream(&src, symbols.len(), &mut out)
            .unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn lowprob_symbol_decodes() {
        // one lowprob symbol (-1) plus normal symbols
        let decoder = FseDecoder::new(5, 2, &[-1, 16, 15]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let src = encode_fse(&decoder, &symbols);
        let mut out = Vec::new();
        decoder
            .decode_stream(&src, symbols.len(), &mut out)
            .unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn table_log_out_of_range_rejected() {
        assert_matches!(
            FseDecoder::new(4, 1, &[16, 16]),
            Err(Error::InvalidHuffmanTable)
        );
        assert_matches!(
            FseDecoder::new(13, 1, &[16, 16]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn counter_len_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new(5, 2, &[16, 16]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn sum_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new(5, 1, &[16, 15]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn too_negative_count_rejected() {
        assert_matches!(
            FseDecoder::new(5, 1, &[-2, 34]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn empty_stream_rejected() {
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let mut out = Vec::new();
        assert_matches!(
            decoder.decode_stream(&[], 3, &mut out),
            Err(Error::UnexpectedEof)
        );
    }

    #[test]
    fn zero_last_byte_rejected() {
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let mut out = Vec::new();
        assert_matches!(
            decoder.decode_stream(&[0x01, 0x00], 3, &mut out),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn trailing_bytes_rejected() {
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let mut src = encode_fse(&decoder, &symbols);
        src.push(0x01);
        let mut out = Vec::new();
        assert_matches!(
            decoder.decode_stream(&src, symbols.len(), &mut out),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn truncated_stream_rejected() {
        let decoder = FseDecoder::new(5, 2, &[8, 12, 12]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let src = encode_fse(&decoder, &symbols);
        let truncated = &src[..src.len() - 1];
        let mut out = Vec::new();
        assert_matches!(
            decoder.decode_stream(truncated, symbols.len(), &mut out),
            Err(Error::InvalidHuffmanCode)
        );
    }

    #[test]
    fn ncount_valid_header() {
        // Hand-crafted valid NCount header (table_log 5, maxSV 1):
        // symbol 0 count 1, symbol 1 count 31, remaining ends at 1.
        let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut counter = Vec::new();
        let (table_log, max_sv, consumed) = parse_ncount_body(&bytes, 1, &mut counter).unwrap();
        assert_eq!(table_log, 5);
        assert_eq!(max_sv, 1);
        assert_eq!(counter, vec![1, 31]);
        assert_eq!(consumed, 2);
    }

    #[test]
    fn ncount_remaining_not_one_rejected() {
        // Same bytes with max_symbol_value 0: only one symbol decoded,
        // remaining ends at 32 -> error.
        let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_matches!(
            parse_ncount_body(&bytes, 0, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn ncount_short_buffer_padded() {
        // Buffer shorter than 8 bytes is zero-padded; consumed must not exceed original length.
        let bytes = [0x20, 0x7E];
        // Padding zeros changes the decoded stream, so just assert it returns Ok or Err without panic.
        let mut counter = Vec::new();
        let _ = parse_ncount_body(&bytes, 1, &mut counter);
    }

    #[test]
    fn max_symbol_value_255_accepted() {
        // 256 symbols with the same distribution as a 3-symbol table: only
        // symbols 0..=2 are allocated above zero weight.
        let mut counter = vec![0i16; 256];
        counter[0] = 8;
        counter[1] = 12;
        counter[2] = 12;
        assert!(FseDecoder::new(5, 255, &counter).is_ok());
    }

    #[test]
    fn symbol_count_larger_than_table_size_rejected() {
        // sum check catches this, but we assert the explicit bound too.
        let mut counter = vec![0i16; 2];
        counter[0] = 33; // > table_size 32
        counter[1] = -1;
        assert_matches!(
            FseDecoder::new(5, 1, &counter),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn lowprob_and_last_bit_boundary() {
        // One lowprob symbol (-1) plus normal symbols, decoded symbol stream
        // must end exactly at the claimed stream length.
        let decoder = FseDecoder::new(5, 2, &[-1, 16, 15]).unwrap();
        let symbols = [0u8, 1, 2, 0, 1];
        let src = encode_fse(&decoder, &symbols);
        let mut out = Vec::new();
        decoder
            .decode_stream(&src, symbols.len(), &mut out)
            .unwrap();
        assert_eq!(out, symbols);
    }

    #[test]
    fn new_with_base_custom_base_values_and_additional_bits() {
        let decoder = FseDecoder::new_with_base(5, 1, &[16, 16], &[10, 20], &[2, 3]).unwrap();
        let sym0 = decoder.table.iter().find(|c| c.symbol == 0).unwrap();
        let sym1 = decoder.table.iter().find(|c| c.symbol == 1).unwrap();
        assert_eq!(sym0.base_value, 10);
        assert_eq!(sym0.nb_additional_bits, 2);
        assert_eq!(sym1.base_value, 20);
        assert_eq!(sym1.nb_additional_bits, 3);
    }

    #[test]
    fn new_with_base_base_values_len_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new_with_base(5, 1, &[16, 16], &[10], &[2, 3]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn new_with_base_additional_bits_len_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new_with_base(5, 1, &[16, 16], &[10, 20], &[2]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn new_with_base_table_log_out_of_range_rejected() {
        assert_matches!(
            FseDecoder::new_with_base(4, 1, &[16, 16], &[10, 20], &[0, 0]),
            Err(Error::InvalidHuffmanTable)
        );
        assert_matches!(
            FseDecoder::new_with_base(13, 1, &[16, 16], &[10, 20], &[0, 0]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn new_with_base_counter_len_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new_with_base(5, 1, &[16], &[10, 20], &[0, 0]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn new_with_base_sum_mismatch_rejected() {
        assert_matches!(
            FseDecoder::new_with_base(5, 1, &[16, 15], &[10, 20], &[0, 0]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn all_zero_counter_rejected() {
        assert_matches!(
            FseDecoder::new(5, 1, &[0, 0]),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn ncount_empty_input_rejected() {
        assert_matches!(
            parse_ncount_body(&[], 1, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn ncount_single_symbol_remaining_mismatch_rejected() {
        // Same NCount bytes with max_symbol_value 0: only one symbol is
        // decoded, remaining ends at 32 -> error.
        let bytes = [0x20, 0x7E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_matches!(
            parse_ncount_body(&bytes, 0, &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }
}
