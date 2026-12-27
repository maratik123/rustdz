use crate::error::Error;
use std::mem::size_of;

use super::table::{CTable, SymbolTransform};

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
    state.value = state_value_for(state, idx)?;
    Ok(())
}

/// Looks up the state table cell for `idx` and returns `u32::from(state_value)`.
/// Shared by `init_c_state2` and `encode_symbol`.
fn state_value_for(state: &CState, idx: i64) -> Result<u32, Error> {
    if idx < 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let state_value = state
        .state_table
        .get(usize::try_from(idx).map_err(|_| Error::InvalidHuffmanTable)?)
        .copied()
        .ok_or(Error::InvalidHuffmanTable)?;
    Ok(u32::from(state_value))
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
    state.value = state_value_for(state, idx)?;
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
