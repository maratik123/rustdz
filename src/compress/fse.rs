//! FSE/tANS table building and bitstream encoding (Phase 3, subtask 3.1.3b).

use crate::common::highbit32;
use crate::error::Error;
use std::mem::size_of;

/// Smallest table log supported by the FSE encoder.
const FSE_MIN_TABLELOG: u8 = 5;
/// Largest table log supported (`FSE_MAX_MEMORY_USAGE` 14 - 2).
const FSE_MAX_TABLELOG: u8 = 12;
/// Default table log (`FSE_DEFAULT_MEMORY_USAGE` 13 - 2).
const FSE_DEFAULT_TABLELOG: u8 = 11;

/// Mirrors C `FSE_TABLESTEP`.
const fn fse_table_step(table_size: u32) -> u32 {
    (table_size >> 1) + (table_size >> 3) + 3
}

/// Mirrors C `FSE_minTableLog`.
fn check_fse_table_log(table_log: u8) -> Result<(), Error> {
    if !(FSE_MIN_TABLELOG..=FSE_MAX_TABLELOG).contains(&table_log) {
        return Err(Error::InvalidHuffmanTable);
    }
    Ok(())
}

fn min_table_log(src_size: usize, max_symbol_value: usize) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "src_size is bounded to u32 by callers"
    )]
    let min_bits_src = highbit32(src_size as u32) + 1;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "max_symbol_value is bounded to u32 by callers"
    )]
    let min_bits_symbols = highbit32(max_symbol_value as u32) + 2;
    min_bits_src.min(min_bits_symbols)
}

/// Mirrors C `FSE_optimalTableLog` (minus = 2).
pub(crate) fn optimal_table_log(
    max_table_log: u32,
    src_size: usize,
    max_symbol_value: usize,
) -> u8 {
    if src_size < 2 {
        return FSE_MIN_TABLELOG;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "src_size is bounded to u32 by callers"
    )]
    let max_bits_src = highbit32(src_size as u32 - 1).saturating_sub(2);
    let mut table_log = max_table_log;
    if table_log == 0 {
        table_log = u32::from(FSE_DEFAULT_TABLELOG);
    }
    let min_bits = min_table_log(src_size, max_symbol_value);
    if max_bits_src < table_log {
        table_log = max_bits_src;
    }
    if min_bits > table_log {
        table_log = min_bits;
    }
    u8::try_from(table_log.clamp(u32::from(FSE_MIN_TABLELOG), u32::from(FSE_MAX_TABLELOG)))
        .unwrap_or(FSE_DEFAULT_TABLELOG)
}

/// Per-symbol transform entry (mirrors C `FSE_symbolCompressionTransform`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SymbolTransform {
    /// Base index into the state table for the lookup.
    pub(crate) delta_find_state: i32,
    /// Packed transform value: `(maxNbBits << 16) - minStatePlus`.
    pub(crate) delta_nb_bits: u32,
}

/// An FSE table (mirrors C `FSE_CTable`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct CTable {
    pub(crate) table_log: u8,
    pub(crate) max_symbol_value: u8,
    /// State table: `state_table[u]` is the next state value (`tableSize + u`).
    pub(crate) state_table: Vec<u16>,
    pub(crate) symbols: Vec<SymbolTransform>,
}

/// Mirrors C `FSE_normalizeCount` (with secondary fallback to `FSE_normalizeM2`).
/// Writes the normalized counts into `normalized` (cleared and resized to
/// `max_symbol_value + 1`).
pub(crate) fn normalize_count(
    normalized: &mut Vec<i16>,
    counts: &[u32],
    max_symbol_value: usize,
    total: u32,
    table_log: u8,
    use_low_prob_count: bool,
) -> Result<(), Error> {
    const RTB_TABLE: [u32; 8] = [
        0, 473_195, 504_333, 520_860, 550_000, 700_000, 750_000, 830_000,
    ];
    check_fse_table_log(table_log)?;
    if u32::from(table_log) < min_table_log(total as usize, max_symbol_value) {
        return Err(Error::InvalidHuffmanTable);
    }

    let low_prob_count: i16 = if use_low_prob_count { -1 } else { 1 };
    let scale = 62 - u32::from(table_log);
    let step = (1u64 << 62) / u64::from(total);
    let v_step = 1u64 << (scale - 20);
    let low_threshold = total >> table_log;

    normalized.clear();
    normalized.resize(max_symbol_value + 1, 0);
    let mut still_to_distribute: i32 = 1 << table_log;
    let mut largest = 0usize;
    let mut largest_p: i16 = 0;

    for s in 0..=max_symbol_value {
        if counts[s] == total {
            // RLE special case: single symbol covers the whole distribution — never
            // reached from the encoder (encoding-type selection picks RLE first).
            return Err(Error::InvalidHuffmanTable);
        }
        if counts[s] == 0 {
            normalized[s] = 0;
            continue;
        }
        if counts[s] <= low_threshold {
            normalized[s] = low_prob_count;
            still_to_distribute -= 1;
        } else {
            let mut proba = i16::try_from((u64::from(counts[s]) * step) >> scale)
                .map_err(|_| Error::InvalidHuffmanTable)?;
            if proba < 8 {
                let rest_to_beat =
                    v_step * u64::from(RTB_TABLE[usize::from(proba.cast_unsigned())]);
                let extra =
                    u64::from(counts[s]) * step - (u64::from(proba.cast_unsigned()) << scale);
                proba += i16::from(extra > rest_to_beat);
            }
            if proba > largest_p {
                largest_p = proba;
                largest = s;
            }
            normalized[s] = proba;
            still_to_distribute -= i32::from(proba);
        }
    }

    if -still_to_distribute >= i32::from(normalized[largest] >> 1) {
        normalize_m2(
            normalized,
            table_log,
            counts,
            total,
            max_symbol_value,
            low_prob_count,
        )?;
    } else {
        normalized[largest] = i16::try_from(i32::from(normalized[largest]) + still_to_distribute)
            .map_err(|_| Error::InvalidHuffmanTable)?;
    }
    Ok(())
}

/// Mirrors C `FSE_normalizeM2`.
fn normalize_m2(
    normalized: &mut [i16],
    table_log: u8,
    counts: &[u32],
    total_in: u32,
    max_symbol_value: usize,
    low_prob_count: i16,
) -> Result<(), Error> {
    const NOT_YET_ASSIGNED: i16 = -2;
    let low_threshold = total_in >> table_log;
    let mut low_one = (total_in * 3) >> (u32::from(table_log) + 1);
    let mut distributed = 0u32;
    let mut total = total_in;

    for s in 0..=max_symbol_value {
        if counts[s] == 0 {
            normalized[s] = 0;
            continue;
        }
        if counts[s] <= low_threshold {
            normalized[s] = low_prob_count;
            distributed += 1;
            total -= counts[s];
            continue;
        }
        if counts[s] <= low_one {
            normalized[s] = 1;
            distributed += 1;
            total -= counts[s];
            continue;
        }
        normalized[s] = NOT_YET_ASSIGNED;
    }
    let mut to_distribute = (1u32 << table_log) - distributed;
    if to_distribute == 0 {
        return Ok(());
    }
    if total / to_distribute > low_one {
        low_one = (total * 3) / (to_distribute * 2);
        for s in 0..=max_symbol_value {
            if normalized[s] == NOT_YET_ASSIGNED && counts[s] <= low_one {
                normalized[s] = 1;
                distributed += 1;
                total -= counts[s];
            }
        }
        to_distribute = (1u32 << table_log) - distributed;
    }

    if distributed == u32::try_from(max_symbol_value).map_err(|_| Error::InvalidHuffmanTable)? + 1 {
        // All values are poor: give all remaining cells to the max symbol.
        let mut max_v = 0usize;
        let mut max_c = 0u32;
        for (s, &c) in counts.iter().enumerate().take(max_symbol_value + 1) {
            if c > max_c {
                max_v = s;
                max_c = c;
            }
        }
        normalized[max_v] = i16::try_from(
            i32::from(normalized[max_v])
                + i32::try_from(to_distribute).map_err(|_| Error::InvalidHuffmanTable)?,
        )
        .map_err(|_| Error::InvalidHuffmanTable)?;
        return Ok(());
    }

    if total == 0 {
        // Distribute remaining cells over symbols with positive norm.
        let max_sv1 = max_symbol_value + 1;
        let mut s = 0usize;
        loop {
            if to_distribute == 0 {
                return Ok(());
            }
            if normalized[s] > 0 {
                to_distribute -= 1;
                normalized[s] += 1;
            }
            s = (s + 1) % max_sv1;
        }
    }

    let v_step_log = 62 - u32::from(table_log);
    let mid = (1u64 << (v_step_log - 1)) - 1;
    let r_step = ((1u64 << v_step_log) * u64::from(to_distribute) + mid) / u64::from(total);
    let mut tmp_total = mid;
    for s in 0..=max_symbol_value {
        if normalized[s] == NOT_YET_ASSIGNED {
            let end = tmp_total + u64::from(counts[s]) * r_step;
            let s_start =
                u32::try_from(tmp_total >> v_step_log).map_err(|_| Error::InvalidHuffmanTable)?;
            let s_end = u32::try_from(end >> v_step_log).map_err(|_| Error::InvalidHuffmanTable)?;
            let weight = s_end - s_start;
            if weight < 1 {
                return Err(Error::InvalidHuffmanTable);
            }
            normalized[s] = i16::try_from(weight).map_err(|_| Error::InvalidHuffmanTable)?;
            tmp_total = end;
        }
    }
    Ok(())
}

/// Mirrors C `FSE_buildCTable`.
///
/// Writes the state table and symbol transforms into `target` (owned), using
/// `cumul`/`table_symbol`/`cumul_copy` for temporaries.
pub(crate) fn build_c_table(
    normalized: &[i16],
    max_symbol_value: usize,
    table_log: u8,
    target: &mut CTable,
    cumul: &mut Vec<u16>,
    table_symbol: &mut Vec<u8>,
    cumul_copy: &mut Vec<u16>,
) -> Result<(), Error> {
    if normalized.len() != max_symbol_value + 1 {
        return Err(Error::InvalidHuffmanTable);
    }
    let table_size = 1u32 << table_log;
    let table_mask = table_size - 1;
    let max_sv1 = max_symbol_value + 1;
    let step = fse_table_step(table_size);

    // Symbol start positions (low-probability symbols are placed at the top).
    cumul.clear();
    cumul.resize(max_sv1 + 1, 0);
    table_symbol.clear();
    table_symbol.resize(table_size as usize, 0);
    let mut high_threshold = table_size - 1;

    for s in 0..max_sv1 {
        match normalized[s] {
            -1 => {
                cumul[s + 1] = cumul[s] + 1;
                table_symbol[high_threshold as usize] =
                    u8::try_from(s).map_err(|_| Error::InvalidHuffmanTable)?;
                high_threshold -= 1;
            }
            ..0 => {
                return Err(Error::InvalidHuffmanTable);
            }
            c => {
                cumul[s + 1] = cumul[s].saturating_add(c.cast_unsigned());
            }
        }
    }
    cumul[max_sv1] = u16::try_from(table_size + 1).map_err(|_| Error::InvalidHuffmanTable)?;

    // Spread symbols across the table (scalar path; unrolled path is pure optimization).
    let mut position = 0u32;
    for (symbol, &norm) in normalized.iter().enumerate().take(max_sv1) {
        let freq = i32::from(norm);
        for _ in 0..freq {
            table_symbol[position as usize] =
                u8::try_from(symbol).map_err(|_| Error::InvalidHuffmanTable)?;
            position = (position + step) & table_mask;
            while position > high_threshold {
                position = (position + step) & table_mask;
            }
        }
    }
    if position != 0 {
        return Err(Error::InvalidHuffmanTable);
    }

    // Build the state table: cell u stores (tableSize + u) sorted by symbol order.
    cumul_copy.clear();
    cumul_copy.extend_from_slice(cumul);
    target.state_table.clear();
    target.state_table.resize(table_size as usize, 0);
    for (u, symbol) in table_symbol.iter().enumerate() {
        let s = *symbol as usize;
        let idx = cumul_copy[s] as usize;
        target.state_table[idx] = u16::try_from(
            table_size.saturating_add(u32::try_from(u).map_err(|_| Error::InvalidHuffmanTable)?),
        )
        .map_err(|_| Error::InvalidHuffmanTable)?;
        cumul_copy[s] = cumul_copy[s].saturating_add(1);
    }

    // Build the symbol transformation table.
    let mut total = 0u32;
    target.symbols.clear();
    target.symbols.reserve(max_sv1);
    for &c in normalized.iter().take(max_symbol_value + 1) {
        if c == 0 {
            // Fill-in, for compatibility with FSE_getMaxNbBits() (max bits out).
            target.symbols.push(SymbolTransform {
                delta_nb_bits: ((u32::from(table_log) + 1) << 16) - (1 << table_log),
                ..SymbolTransform::default()
            });
        } else if c == -1 || c == 1 {
            target.symbols.push(SymbolTransform {
                delta_find_state: total.cast_signed() - 1,
                delta_nb_bits: (u32::from(table_log) << 16) - (1 << table_log),
            });
            total += 1;
        } else {
            let count = u32::from(c.cast_unsigned());
            let max_bits_out = u32::from(table_log) - highbit32(count.saturating_sub(1));
            let min_state_plus = count << max_bits_out;
            target.symbols.push(SymbolTransform {
                delta_find_state: total.cast_signed() - count.cast_signed(),
                delta_nb_bits: (max_bits_out << 16) - min_state_plus,
            });
            total += count;
        }
    }

    target.table_log = table_log;
    target.max_symbol_value =
        u8::try_from(max_symbol_value).map_err(|_| Error::InvalidHuffmanTable)?;
    Ok(())
}

/// Mirrors C `FSE_buildCTable_rle`: fake table for a single symbol.
pub(crate) fn rle_c_table(symbol: u8) -> CTable {
    let symbols = vec![SymbolTransform::default(); usize::from(symbol) + 1];
    CTable {
        max_symbol_value: symbol,
        state_table: vec![0u16; 2],
        symbols,
        ..Default::default()
    }
}

/// Mirrors C `FSE_writeNCount_generic` (safe path).
/// Writes the low 16 bits of `bit_stream` as 2 little-endian bytes to `out`
/// and clears them. Caller checks `bit_count > 16` first.
fn flush_low_16_bits(
    out: &mut Vec<u8>,
    bit_stream: &mut u32,
    bit_count: &mut i32,
) -> Result<(), Error> {
    out.push(u8::try_from(*bit_stream & 0xFF).map_err(|_| Error::InvalidHuffmanTable)?);
    out.push(u8::try_from((*bit_stream >> 8) & 0xFF).map_err(|_| Error::InvalidHuffmanTable)?);
    *bit_stream >>= 16;
    *bit_count -= 16;
    Ok(())
}

pub(crate) fn write_ncount_body(
    out: &mut Vec<u8>,
    normalized: &[i16],
    max_symbol_value: usize,
    table_log: u8,
) -> Result<(), Error> {
    check_fse_table_log(table_log)?;
    if normalized.len() != max_symbol_value + 1 {
        return Err(Error::InvalidHuffmanTable);
    }

    out.clear();
    let alphabet_size = max_symbol_value + 1;
    let mut bit_stream: u32 = 0;
    let mut bit_count: i32 = 0;
    let mut symbol = 0usize;
    let mut previous_is_0 = false;
    let mut remaining = (1i32 << table_log) + 1;
    let mut threshold = 1i32 << table_log;
    let mut nb_bits = i32::from(table_log) + 1;

    bit_stream += (u32::from(table_log) - u32::from(FSE_MIN_TABLELOG)) << bit_count;
    bit_count += 4;

    while symbol < alphabet_size && remaining > 1 {
        if previous_is_0 {
            let mut start = symbol;
            while symbol < alphabet_size && normalized[symbol] == 0 {
                symbol += 1;
            }
            if symbol == alphabet_size {
                break; // incorrect distribution
            }
            while symbol >= start + 24 {
                start += 24;
                bit_stream = bit_stream.wrapping_add(0xFFFF_u32 << bit_count);
                out.push(u8::try_from(bit_stream & 0xFF).map_err(|_| Error::InvalidHuffmanTable)?);
                out.push(
                    u8::try_from((bit_stream >> 8) & 0xFF)
                        .map_err(|_| Error::InvalidHuffmanTable)?,
                );
                bit_stream >>= 16;
            }
            while symbol >= start + 3 {
                start += 3;
                bit_stream = bit_stream.wrapping_add(3u32 << bit_count);
                bit_count += 2;
            }
            bit_stream = bit_stream.wrapping_add(
                u32::try_from(symbol - start).map_err(|_| Error::InvalidHuffmanTable)? << bit_count,
            );
            bit_count += 2;
            if bit_count > 16 {
                flush_low_16_bits(out, &mut bit_stream, &mut bit_count)?;
            }
        }

        let raw_count = normalized[symbol];
        let max = (2 * threshold - 1) - remaining;
        remaining -= if raw_count < 0 {
            -i32::from(raw_count)
        } else {
            i32::from(raw_count)
        };
        let mut count = i32::from(raw_count) + 1;
        if count >= threshold {
            count += max;
        }
        bit_stream = bit_stream.wrapping_add(count.cast_unsigned() << bit_count);
        bit_count += nb_bits;
        bit_count -= i32::from(count < max);
        previous_is_0 = count == 1;
        symbol += 1;
        if remaining < 1 {
            return Err(Error::InvalidHuffmanTable);
        }
        while remaining < threshold {
            nb_bits -= 1;
            threshold >>= 1;
        }
        if bit_count > 16 {
            flush_low_16_bits(out, &mut bit_stream, &mut bit_count)?;
        }
    }

    if remaining != 1 {
        return Err(Error::InvalidHuffmanTable);
    }

    // Flush remaining bitStream.
    out.push(u8::try_from(bit_stream & 0xFF).map_err(|_| Error::InvalidHuffmanTable)?);
    out.push(u8::try_from((bit_stream >> 8) & 0xFF).map_err(|_| Error::InvalidHuffmanTable)?);
    let advanced = (bit_count + 7) / 8;
    let expected = out.len().saturating_sub(2)
        + usize::try_from(advanced).map_err(|_| Error::InvalidHuffmanTable)?;
    out.truncate(expected);

    Ok(())
}

/// An FSE encoder state (mirrors C `FSE_CState_t`).
#[derive(Debug, Default)]
pub(crate) struct CState {
    pub(crate) value: u32,
    pub(crate) state_table: Vec<u16>,
    pub(crate) symbols: Vec<SymbolTransform>,
    pub(crate) table_log: u8,
}

/// Mirrors C `FSE_initCState`.
pub(crate) fn init_c_state(state: &mut CState, ct: &CTable) {
    state.value = 1u32 << ct.table_log;
    state.state_table.clone_from(&ct.state_table);
    state.symbols.clone_from(&ct.symbols);
    state.table_log = ct.table_log;
}

/// Mirrors C `FSE_initCState2` (state initialized with the last symbol).
pub(crate) fn init_c_state2(state: &mut CState, ct: &CTable, symbol: u32) -> Result<(), Error> {
    init_c_state(state, ct);
    let symbol_tt = ct
        .symbols
        .get(symbol as usize)
        .copied()
        .ok_or(Error::InvalidHuffmanTable)?;
    let nb_bits_out = (symbol_tt.delta_nb_bits + (1 << 15)) >> 16;
    let value = (nb_bits_out << 16) - symbol_tt.delta_nb_bits;
    let idx = i64::from(value >> nb_bits_out) + i64::from(symbol_tt.delta_find_state);
    if idx < 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let state_value = state
        .state_table
        .get(usize::try_from(idx).map_err(|_| Error::InvalidHuffmanTable)?)
        .copied()
        .ok_or(Error::InvalidHuffmanTable)?;
    state.value = u32::from(state_value);
    Ok(())
}

/// Mirrors C `FSE_encodeSymbol`.
pub(crate) fn encode_symbol(
    bit_stream: &mut BitCStream,
    state: &mut CState,
    symbol: u32,
) -> Result<(), Error> {
    let symbol_tt = state
        .symbols
        .get(symbol as usize)
        .copied()
        .ok_or(Error::InvalidHuffmanTable)?;
    let nb_bits_out = (state.value + symbol_tt.delta_nb_bits) >> 16;
    bit_stream.add_bits(state.value, nb_bits_out);
    let idx = i64::from(state.value >> nb_bits_out) + i64::from(symbol_tt.delta_find_state);
    if idx < 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let state_value = state
        .state_table
        .get(usize::try_from(idx).map_err(|_| Error::InvalidHuffmanTable)?)
        .copied()
        .ok_or(Error::InvalidHuffmanTable)?;
    state.value = u32::from(state_value);
    Ok(())
}

/// Mirrors C `FSE_flushCState`.
pub(crate) fn flush_c_state(bit_stream: &mut BitCStream, state: &CState) {
    bit_stream.add_bits(state.value, u32::from(state.table_log));
    bit_stream.flush_bits();
}

/// The C-style bit writer over a 64-bit accumulator (mirrors 64-bit `BIT_CStream_t`).
///
/// Writes into the caller-provided `out` buffer (resized to `capacity`, capacity
/// retained between calls).
#[derive(Debug)]
pub(crate) struct BitCStream<'a> {
    out: &'a mut Vec<u8>,
    container: u64,
    bit_pos: u8,
    ptr: usize,
    end_ptr: usize,
}

impl<'a> BitCStream<'a> {
    /// Mirrors C `BIT_initCStream`.
    pub(crate) fn new(out: &'a mut Vec<u8>, capacity: usize) -> Result<Self, Error> {
        if capacity <= size_of::<u64>() {
            return Err(Error::InvalidArgument(
                "buffer capacity does not fit a 64-bit container",
            ));
        }
        out.clear();
        out.resize(capacity, 0u8);
        Ok(Self {
            out,
            container: 0,
            bit_pos: 0,
            ptr: 0,
            end_ptr: capacity - size_of::<u64>(),
        })
    }

    /// Mirrors C `BIT_addBits` (safe variant, masks to `nb_bits`).
    pub(crate) fn add_bits(&mut self, value: u32, nb_bits: u32) {
        let mask = if nb_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << nb_bits) - 1
        };
        let value = u64::from(value) & mask;
        self.container |= value << self.bit_pos;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "nb_bits is at most 32, bit_pos stays < 64"
        )]
        {
            self.bit_pos += nb_bits as u8;
        }
    }

    /// Mirrors C `BIT_flushBits`: writes the full 8-byte container, advances
    /// `ptr` by the number of committed full bytes, and keeps any remaining
    /// bits in the local register.
    pub(crate) fn flush_bits(&mut self) {
        let nb_bytes = (usize::from(self.bit_pos)) >> 3;
        let end = self.end_ptr;
        let bytes = self.container.to_le_bytes();
        self.out[self.ptr..self.ptr + 8].copy_from_slice(&bytes);
        self.ptr += nb_bytes;
        if self.ptr > end {
            self.ptr = end;
        }
        self.bit_pos = u8::try_from(usize::from(self.bit_pos) - nb_bytes * 8).unwrap_or(0);
        self.container >>= nb_bytes * 8;
    }

    /// Mirrors C `BIT_flushBitsFast`: like `flush_bits`, but does not clamp
    /// `ptr` to `end_ptr` (used when the buffer bound is already proven).
    pub(crate) fn flush_bits_unchecked(&mut self) {
        let nb_bytes = (usize::from(self.bit_pos)) >> 3;
        let bytes = self.container.to_le_bytes();
        self.out[self.ptr..self.ptr + 8].copy_from_slice(&bytes);
        self.ptr += nb_bytes;
        self.bit_pos = u8::try_from(usize::from(self.bit_pos) - nb_bytes * 8).unwrap_or(0);
        self.container >>= nb_bytes * 8;
    }

    /// Mirrors C `BIT_closeCStream`, returning the stream size in bytes.
    ///
    /// Mirrors C overflow semantics: returns `Error::DestinationTooSmall` when the
    /// stream would not fit into the caller's buffer.
    pub(crate) fn close_stream(&mut self) -> Result<usize, Error> {
        self.add_bits(1, 1); // endMark
        self.flush_bits();
        if self.ptr >= self.end_ptr {
            return Err(Error::DestinationTooSmall);
        }
        Ok(self.ptr + usize::from(self.bit_pos > 0))
    }

    /// The committed bytes (`ptr` worth of stream data).
    /// The committed bytes: `ptr` committed full bytes, plus the final partial
    /// byte (uncommitted bits, including the endMark) when present.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.out[..self.ptr + usize::from(self.bit_pos > 0)]
    }
}

/// Mirrors C `FSE_compress_usingCTable_generic` (`sizeof(bitContainer)*8`
/// is 64 on this target, so the 4-encoding and join-to-mod-4 branches are
/// always taken; the safe/unchecked flush writer is selected by `fast`).
///
/// Returns the compressed byte stream; 0 bytes when `src.len() <= 2` (as in C).
pub(crate) fn compress_using_c_table(
    src: &[u8],
    ct: &CTable,
    fast: bool,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
    let src_size = src.len();
    if src_size <= 2 {
        out.clear();
        return Ok(0);
    }
    // Mirrors C `FSE_BLOCKBOUND(srcSize)`.
    let bound = src_size + (src_size >> 7) + 4 + 8;
    let mut stream = BitCStream::new(out, bound)?;
    let mut c_state1 = CState::default();
    let mut c_state2 = CState::default();

    let mut ip = src_size; // index of the next symbol to consume (from the back)
    let mut init_c_state_fn = |c_state1, c_state2| -> Result<(), Error> {
        ip -= 1;
        init_c_state2(c_state1, ct, u32::from(src[ip]))?;
        ip -= 1;
        init_c_state2(c_state2, ct, u32::from(src[ip]))?;
        Ok(())
    };
    if src_size & 1 != 0 {
        init_c_state_fn(&mut c_state1, &mut c_state2)?;
        ip -= 1;
        encode_symbol(&mut stream, &mut c_state1, u32::from(src[ip]))?;
        flush_stream(&mut stream, fast);
    } else {
        init_c_state_fn(&mut c_state2, &mut c_state1)?;
    }

    let src_size_remaining = src_size - 2;
    if src_size_remaining & 2 != 0 {
        // JOIN-to-mod-4 block (64-bit always true).
        encode_symbol(&mut stream, &mut c_state2, u32::from(src[ip - 1]))?;
        ip -= 1;
        encode_symbol(&mut stream, &mut c_state1, u32::from(src[ip - 1]))?;
        ip -= 1;
        flush_stream(&mut stream, fast);
    }

    while ip > 0 {
        encode_symbol(&mut stream, &mut c_state2, u32::from(src[ip - 1]))?;
        ip -= 1;
        encode_symbol(&mut stream, &mut c_state1, u32::from(src[ip - 1]))?;
        ip -= 1;
        encode_symbol(&mut stream, &mut c_state2, u32::from(src[ip - 1]))?;
        ip -= 1;
        encode_symbol(&mut stream, &mut c_state1, u32::from(src[ip - 1]))?;
        ip -= 1;
        flush_stream(&mut stream, fast);
    }

    flush_c_state(&mut stream, &c_state2);
    flush_c_state(&mut stream, &c_state1);
    let total_size = stream.close_stream()?;
    Ok(total_size)
}

fn flush_stream(stream: &mut BitCStream, fast: bool) {
    if fast {
        stream.flush_bits_unchecked();
    } else {
        stream.flush_bits();
    }
}

/// Mirrors C `FSE_bitCost` (fixed-point cost of a symbol, in units of
/// `1 << accuracyLog`).
pub(crate) fn bit_cost(ct: &CTable, table_log: u32, symbol_value: u32, accuracy_log: u32) -> u32 {
    let Some(tt) = ct.symbols.get(symbol_value as usize) else {
        return 0;
    };
    let min_nb_bits = tt.delta_nb_bits >> 16;
    let threshold = (min_nb_bits + 1) << 16;
    let table_size = 1u32 << table_log;
    let delta_from_threshold = threshold - (tt.delta_nb_bits + table_size);
    let normalized_delta = (delta_from_threshold << accuracy_log) >> table_log;
    let bit_multiplier = 1u32 << accuracy_log;
    (min_nb_bits + 1) * bit_multiplier - normalized_delta
}

#[cfg(test)]
mod tests {
    use super::normalize_m2;

    fn norm(
        counts: &[u32],
        table_log: u8,
        max: usize,
        low_prob_count: i16,
    ) -> Result<Vec<i16>, crate::error::Error> {
        let total: u32 = counts.iter().sum();
        let mut normalized = vec![0i16; max + 1];
        normalize_m2(
            &mut normalized,
            table_log,
            counts,
            total,
            max,
            low_prob_count,
        )?;
        Ok(normalized)
    }

    #[test]
    fn zero_count_symbols_stay_zero() {
        // counts[0] == 0 → normalized[0] = 0, rest computed.
        let n = norm(&[0, 5], 3, 1, 1).unwrap();
        assert_eq!(n[0], 0);
        assert!(n[1] >= 1);
    }

    #[test]
    fn low_threshold_symbols_get_low_prob_count() {
        // table_log=1, total=4 → low_threshold=2, low_one=3.
        // counts[0]=1 <= threshold → low_prob; counts[1]=3 <= low_one → 1.
        // to_distribute = 2-2 = 0 → early return.
        let n = norm(&[1, 3], 1, 1, 7).unwrap();
        assert_eq!(n[0], 7);
        assert_eq!(n[1], 1);
    }

    #[test]
    fn normal_path_assigns_weights_to_remaining_symbols() {
        let n = norm(&[1, 3], 3, 1, 1).unwrap();
        assert!(n[0] >= 1);
        assert!(n[1] >= 1);
    }

    #[test]
    fn all_symbols_poor_gives_remaining_to_max() {
        // table_log=2, total=12, low_threshold=3, low_one=4.
        // counts[0]=counts[1]=counts[2]=4: > threshold but <= low_one → all get 1.
        // distributed=3 == max+1, to_distribute=4-3=1 → all-poor branch.
        // max symbol (0) accumulates to_distribute.
        let n = norm(&[4, 4, 4], 2, 2, 3).unwrap();
        assert_eq!(n[0], 1 + 1);
        assert_eq!(n[1], 1);
        assert_eq!(n[2], 1);
    }

    #[test]
    fn renormalize_branch_reassigns_symbols_below_new_threshold() {
        // table_log=1, total=34, low_threshold=17, low_one=25.
        // counts[0]=30: not low_prob (>17), not <= low_one (>25) → NOT_YET.
        // counts[1]=4 <= threshold → low_prob. distributed=1, total=30, to_distribute=1.
        // total/to_distribute (30) > low_one (25) → renormalize fires.
        // low_one = 90/(1*2)=45; counts[0]=30 <= 45 → normalized[0]=1, total=0.
        // distributed=2 = max+1 → all-poor branch: max(0) gets to_distribute(0).
        let n = norm(&[30, 4], 1, 1, 2).unwrap();
        assert_eq!(n[1], 2);
        assert!(n[0] >= 1);
    }

    #[test]
    fn non_not_yet_assigned_counts_are_skipped() {
        // Ensure a zero-count symbol with normalized explicitly 0 is skipped in the final loop.
        let n = norm(&[0, 1, 3], 2, 2, 1).unwrap();
        assert_eq!(n[0], 0);
        assert!(n[1] >= 1);
        assert!(n[2] >= 1);
    }
}
