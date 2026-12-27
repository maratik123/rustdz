//! Sequences section encoding (Phase 3, subtask 3.1.3b / 3.1.8.10c).
//!
//! Faithful port of the C reference `ZSTD_seqToCodes` /
//! `ZSTD_buildSequencesStatistics` / `ZSTD_selectEncodingType` /
//! `ZSTD_buildCTable` / `ZSTD_encodeSequences_body` (`MEM_64bits`, no
//! long-offset splits).

use crate::common::{REP_START_LEN, RepStartType, adjusted_repcode, highbit32, repcode_value};
use crate::compress::consts::{LL_FSE_LOG, MAXLL, MAXML, ML_FSE_LOG, OF_FSE_LOG};
use crate::compress::fse::{BitCStream, CState, encode_symbol, flush_c_state, init_c_state2};
use crate::decompress::sequences::{LL_BITS, ML_BITS};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

pub(crate) mod entropy;
pub(crate) use entropy::{
    EntropyContext, FseEntropy, build_sequences_statistics, build_table, count_codes,
    cross_entropy_cost, demote_offcode_repeat_mode, fse_bit_cost, select_encoding_type,
};

pub(crate) const MINMATCH: u32 = 3;
pub(crate) const LL_DEFAULT_LOG: u32 = 6;
pub(crate) const OF_DEFAULT_LOG: u32 = 5;
pub(crate) const ML_DEFAULT_LOG: u32 = 6;
pub(crate) const DEFAULTMAXOF: usize = 28;
pub(crate) const LONGNBSEQ: usize = 0x7F00;
const STREAM_ACCUMULATOR_MIN: u32 = 57;

/// A sequence ready for encoding: the raw match length equals
/// `mlBase + MINMATCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompressSeq {
    pub literals_length: u32,
    pub off_base: u32,
    pub match_length: u32,
}

impl CompressSeq {
    /// A plain-offset sequence (offBase = offset + 3), mirroring C
    /// `OFFSET_TO_OFFBASE`.
    pub(crate) fn plain(literals: u32, offset: u32, match_len: u32) -> Result<Self, Error> {
        if offset == 0 {
            return Err(Error::InvalidBlock);
        }
        let off_base = offset
            .checked_add(REP_START_LEN)
            .ok_or(Error::InvalidBlock)?;
        Ok(Self {
            literals_length: literals,
            off_base,
            match_length: match_len,
        })
    }
}

/// LL (literals length) codes, mirroring C `LL_Code`.
const LL_CODE: [u8; 64] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 16, 17, 17, 18, 18, 19, 19, 20, 20,
    20, 20, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23, 24, 24,
    24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24,
];

/// ML (match length) codes, mirroring C `ML_Code`.
const ML_CODE: [u8; 128] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 32, 33, 33, 34, 34, 35, 35, 36, 36, 36, 36, 37, 37, 37, 37, 38, 38,
    38, 38, 38, 38, 38, 38, 39, 39, 39, 39, 39, 39, 39, 39, 40, 40, 40, 40, 40, 40, 40, 40, 40, 40,
    40, 40, 40, 40, 40, 40, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 41, 42, 42,
    42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42, 42,
    42, 42, 42, 42, 42, 42,
];

/// Mirrors C `ZSTD_LLcode` (litLength > 63 → highbit32 + 19).
pub(crate) const fn llcode(lit_length: u32) -> u8 {
    if lit_length > 63 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "code is at most 60 by construction"
        )]
        {
            (highbit32(lit_length) + 19) as u8
        }
    } else {
        LL_CODE[lit_length as usize]
    }
}

/// Mirrors C `ZSTD_MLcode` (mlBase > 127 → highbit32 + 36).
pub(crate) const fn mlcode(ml_base: u32) -> u8 {
    if ml_base > 127 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "code is at most 61 by construction"
        )]
        {
            (highbit32(ml_base) + 36) as u8
        }
    } else {
        ML_CODE[ml_base as usize]
    }
}

/// Compressed offset code (`MEM_64bits`, no longOffsets): the FSE code IS the
/// bit count. Mirrors C `ZSTD_highbit32(offBase)`.
pub(crate) const fn ofcode(off_base: u32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "highbit32 output is at most 31"
    )]
    {
        highbit32(off_base) as u8
    }
}

/// Symbol encoding types (mirror C `SymbolEncodingType_e`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum SymbolEncodingType {
    Basic = 0,
    Rle = 1,
    Compressed = 2,
    Repeat = 3,
}

/// Repeat mode (mirror C `FSE_repeat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RepeatMode {
    #[default]
    None,
    Valid,
    Check,
}

/// Long-length type (mirror C `ZSTD_llt_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LongLengthType {
    #[default]
    None,
    LiteralLength,
    MatchLength,
}

/// A sequences store mirroring C `SeqStore_t`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SeqStore {
    pub sequences: Vec<CompressSeq>,
    pub ll_code: Vec<u8>,
    pub of_code: Vec<u8>,
    pub ml_code: Vec<u8>,
    pub long_length_type: LongLengthType,
    pub long_length_pos: usize,
}

impl SeqStore {
    pub(crate) const fn new() -> Self {
        Self {
            sequences: Vec::new(),
            ll_code: Vec::new(),
            of_code: Vec::new(),
            ml_code: Vec::new(),
            long_length_type: LongLengthType::None,
            long_length_pos: 0,
        }
    }

    pub(crate) const fn nb_seq(&self) -> usize {
        self.sequences.len()
    }

    pub(crate) fn clear_keep_capacity(&mut self) {
        self.sequences.clear();
        self.ll_code.clear();
        self.of_code.clear();
        self.ml_code.clear();
        self.long_length_type = LongLengthType::None;
        self.long_length_pos = 0;
    }
}

/// Mirrors C `ZSTD_seqToCodes` (`MEM_64bits` — longOffsets always 0).
pub(crate) fn seq_to_codes(store: &mut SeqStore) -> Result<(), Error> {
    let nb_seq = store.sequences.len();
    store.ll_code.clear();
    store.of_code.clear();
    store.ml_code.clear();
    store.ll_code.resize(nb_seq, 0);
    store.of_code.resize(nb_seq, 0);
    store.ml_code.resize(nb_seq, 0);
    for (u, seq) in store.sequences.iter().enumerate() {
        let llv = seq.literals_length;
        let of_code = ofcode(seq.off_base);
        let mlv = seq.match_length.saturating_sub(MINMATCH);
        store.ll_code[u] = llcode(llv);
        store.of_code[u] = of_code;
        store.ml_code[u] = mlcode(mlv);
        if highbit32(seq.off_base) >= STREAM_ACCUMULATOR_MIN {
            return Err(Error::InvalidBlock);
        }
    }
    if store.long_length_type == LongLengthType::LiteralLength {
        let code = u8::try_from(MAXLL).map_err(|_| Error::InvalidBlock)?;
        store.ll_code[store.long_length_pos] = code;
    }
    if store.long_length_type == LongLengthType::MatchLength {
        let code = u8::try_from(MAXML).map_err(|_| Error::InvalidBlock)?;
        store.ml_code[store.long_length_pos] = code;
    }
    Ok(())
}

/// Slice-of-code views of a sequence store (used by the first-sequence and
/// loop-seq encoders).
struct SeqCodes<'a> {
    nb_seq: usize,
    ll_codes: &'a [u8],
    of_codes: &'a [u8],
    ml_codes: &'a [u8],
    sequences: &'a [CompressSeq],
}

fn seq_codes(store: &SeqStore) -> SeqCodes<'_> {
    SeqCodes {
        nb_seq: store.nb_seq(),
        ll_codes: &store.ll_code,
        of_codes: &store.of_code,
        ml_codes: &store.ml_code,
        sequences: &store.sequences,
    }
}

/// Initialize the three C states from the last sequence and emit its bit payload.
fn encode_first_seq(
    stream: &mut BitCStream,
    next: &FseEntropy,
    store: &SeqStore,
) -> Result<(CState, CState, CState), Error> {
    let seq = seq_codes(store);
    let nb_seq = seq.nb_seq;
    let ll_codes = seq.ll_codes;
    let of_codes = seq.of_codes;
    let ml_codes = seq.ml_codes;
    let sequences = seq.sequences;
    let mut ml_state = CState::default();
    let mut of_state = CState::default();
    let mut ll_state = CState::default();

    init_c_state2(
        &mut ml_state,
        &next.matchlength_c_table,
        u32::from(ml_codes[nb_seq - 1]),
    )?;
    init_c_state2(
        &mut of_state,
        &next.offcode_c_table,
        u32::from(of_codes[nb_seq - 1]),
    )?;
    init_c_state2(
        &mut ll_state,
        &next.litlength_c_table,
        u32::from(ll_codes[nb_seq - 1]),
    )?;

    let ll_bits_first = u32::from(LL_BITS[ll_codes[nb_seq - 1] as usize]);
    let ml_bits_first = u32::from(ML_BITS[ml_codes[nb_seq - 1] as usize]);

    stream.add_bits(sequences[nb_seq - 1].literals_length, ll_bits_first);
    stream.add_bits(
        sequences[nb_seq - 1].match_length.saturating_sub(MINMATCH),
        ml_bits_first,
    );
    stream.add_bits(
        sequences[nb_seq - 1].off_base,
        u32::from(of_codes[nb_seq - 1]),
    );
    stream.flush_bits();

    Ok((ml_state, of_state, ll_state))
}

/// Emit the remaining sequences (reversed order).
fn encode_loop_seq(
    stream: &mut BitCStream,
    store: &SeqStore,
    ml_state: &mut CState,
    of_state: &mut CState,
    ll_state: &mut CState,
) -> Result<(), Error> {
    let seq = seq_codes(store);
    let nb_seq = seq.nb_seq;
    let ll_codes = seq.ll_codes;
    let of_codes = seq.of_codes;
    let ml_codes = seq.ml_codes;
    let sequences = seq.sequences;
    for n in (0..nb_seq - 1).rev() {
        let ll_c = u32::from(ll_codes[n]);
        let of_c = of_codes[n];
        let ml_c = u32::from(ml_codes[n]);
        let ll_bits = u32::from(LL_BITS[ll_c as usize]);
        let of_bits = u32::from(of_c);
        let ml_bits = u32::from(ML_BITS[ml_c as usize]);
        encode_symbol(stream, of_state, u32::from(of_c))?;
        encode_symbol(stream, ml_state, ml_c)?;
        encode_symbol(stream, ll_state, ll_c)?;
        if of_bits + ml_bits + ll_bits >= 64 - 7 - (LL_FSE_LOG + ML_FSE_LOG + OF_FSE_LOG) {
            stream.flush_bits();
        }
        stream.add_bits(sequences[n].literals_length, ll_bits);
        stream.add_bits(sequences[n].match_length.saturating_sub(MINMATCH), ml_bits);
        if of_bits + ml_bits + ll_bits > 56 {
            stream.flush_bits();
        }
        stream.add_bits(sequences[n].off_base, of_bits);
        stream.flush_bits();
    }
    Ok(())
}

/// Mirrors C `ZSTD_encodeSequences_body` (`MEM_64bits`, no longOffsets).
pub(crate) fn encode_sequences_body(
    store: &SeqStore,
    next: &FseEntropy,
    out: &mut Vec<u8>,
    entropy: &mut EntropyScratch,
) -> Result<usize, Error> {
    let nb_seq = store.nb_seq();
    let bound = nb_seq * 3 + 4096;
    let mut stream = BitCStream::new(&mut entropy.bitstream_buf, bound)?;

    let (mut ml_state, mut of_state, mut ll_state) = encode_first_seq(&mut stream, next, store)?;

    encode_loop_seq(
        &mut stream,
        store,
        &mut ml_state,
        &mut of_state,
        &mut ll_state,
    )?;

    flush_c_state(&mut stream, &ml_state);
    flush_c_state(&mut stream, &of_state);
    flush_c_state(&mut stream, &ll_state);
    let total_size = stream.close_stream()?;
    let bytes = stream.bytes();
    if bytes.len() < total_size {
        return Err(Error::DestinationTooSmall);
    }
    out.extend_from_slice(&bytes[..total_size]);
    Ok(total_size)
}

/// Mirrors C `ZSTD_entropyCompressSeqStore_internal` sequences section:
/// nbSeq header + seqHead + per-type table bodies + bitstream.
///
/// Returns (`bytes_written`, `lastCountSize`).
pub(crate) fn encode_sequences_section(
    store: &mut SeqStore,
    // note: `store` is mutated via `seq_to_codes` below
    prev: &FseEntropy,
    next: &mut FseEntropy,
    strategy: Strategy,
    out: &mut Vec<u8>,
    entropy: &mut EntropyScratch,
) -> Result<(usize, usize), Error> {
    let nb_seq = store.nb_seq();
    if nb_seq < 128 {
        out.push(u8::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?);
    } else if nb_seq < LONGNBSEQ {
        out.push(u8::try_from((nb_seq >> 8) + 0x80).map_err(|_| Error::InvalidBlock)?);
        out.push(u8::try_from(nb_seq & 0xFF).map_err(|_| Error::InvalidBlock)?);
    } else {
        out.push(0xFF);
        let low = u16::try_from(nb_seq - LONGNBSEQ).map_err(|_| Error::InvalidBlock)?;
        out.push(low.to_le_bytes()[0]);
        out.push(low.to_le_bytes()[1]);
    }
    if nb_seq == 0 {
        // C: keep the nbSeq header, reuse prev tables, return (nbSeq bytes, 0).
        *next = prev.clone();
        return Ok((out.len(), 0));
    }

    seq_to_codes(store)?;

    let seq_head_pos = out.len();
    out.push(0); // seqHead placeholder

    let (ll_type, of_type, ml_type, last_count_size) =
        build_sequences_statistics(store, nb_seq, prev, next, strategy, out, entropy)?;

    let seq_head = ((ll_type as u8) << 6) | ((of_type as u8) << 4) | ((ml_type as u8) << 2);
    out[seq_head_pos] = seq_head;

    let _bitstream_size = encode_sequences_body(store, next, out, entropy)?;

    Ok((out.len(), last_count_size))
}

// ---------------------------------------------------------------------------
// Decode simulation + repcode repair (Phase 3.4.5).
//
// Mirrors C `ZSTD_seqStore_resolveOffCodes` + `ZSTD_updateRep` +
// `ZSTD_resolveRepcodeToRawOffset` (`zstd_compress.c`).
// ---------------------------------------------------------------------------

/// Mirrors C `ZSTD_updateRep`.
pub(crate) const fn update_rep(rep: &mut RepStartType, off_base: u32, ll0: u32) {
    if off_base > REP_START_LEN {
        // plain offset (OFFBASE_IS_OFFSET)
        rep[2] = rep[1];
        rep[1] = rep[0];
        rep[0] = off_base - REP_START_LEN;
        return;
    }
    let rep_code = adjusted_repcode(off_base, ll0);
    if rep_code == 0 {
        return; // nothing to do
    }
    let current_offset = repcode_value(rep, rep_code);
    if rep_code >= 2 {
        rep[2] = rep[1];
    }
    rep[1] = rep[0];
    rep[0] = current_offset;
}

/// Mirrors C `ZSTD_resolveRepcodeToRawOffset`.
pub(crate) const fn resolve_repcode_to_raw_offset(
    rep: &RepStartType,
    off_base: u32,
    ll0: u32,
) -> u32 {
    repcode_value(rep, adjusted_repcode(off_base, ll0))
}

/// Mirrors C `ZSTD_seqStore_resolveOffCodes`. Mutates `sequences` in place:
/// for each repcode whose decode-simulated raw offset diverges from the
/// compression-simulated raw offset, replaces `off_base` with
/// `OFFSET_TO_OFFBASE(cRawOffset)`. Updates the two simulated histories as in C
/// (decode history uses the replacement value, compression history the original).
/// Returns the decode-simulated history (dRep) after the block.
pub(crate) fn resolve_off_codes(
    sequences: &mut [CompressSeq],
    initial: RepStartType,
) -> RepStartType {
    let mut d_rep = initial;
    let mut c_rep = initial;
    for seq in sequences.iter_mut() {
        let ll0 = u32::from(seq.literals_length == 0);
        let off_base = seq.off_base;
        if off_base < REP_START_LEN + 1 {
            let d_raw = resolve_repcode_to_raw_offset(&d_rep, off_base, ll0);
            let c_raw = resolve_repcode_to_raw_offset(&c_rep, off_base, ll0);
            if d_raw != c_raw {
                seq.off_base = c_raw.saturating_add(REP_START_LEN);
            }
        }
        update_rep(&mut d_rep, seq.off_base, ll0);
        update_rep(&mut c_rep, off_base, ll0);
    }
    d_rep
}

#[cfg(test)]
mod tests;
