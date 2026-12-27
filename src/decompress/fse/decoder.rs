//! FSE decoder table and decode paths.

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
