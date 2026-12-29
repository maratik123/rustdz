//! Sequence store: `CompressSeq`, code tables, `SeqStore`, and repcode helpers.

use crate::common::{REP_START_LEN, RepStartType, adjusted_repcode, highbit32, repcode_value};
use crate::compress::consts::{MAXLL, MAXML};
use crate::error::Error;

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
pub struct CompressSeq {
    /// Number of literal bytes before the match.
    pub literals_length: u32,
    /// Offset encoded as `offset + 3`, or a repcode.
    pub off_base: u32,
    /// Match length, including the minimum-match base.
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
#[must_use]
pub const fn llcode(lit_length: u32) -> u8 {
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
#[must_use]
pub const fn mlcode(ml_base: u32) -> u8 {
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
#[must_use]
pub const fn ofcode(off_base: u32) -> u8 {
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
pub enum LongLengthType {
    #[default]
    /// No long length in this store.
    None,
    /// The long length is a literal length.
    LiteralLength,
    /// The long length is a match length.
    MatchLength,
}

/// A sequences store mirroring C `SeqStore_t`.
#[derive(Debug, Clone, Default)]
pub struct SeqStore {
    /// Stored sequences in order.
    pub sequences: Vec<CompressSeq>,
    /// Literal-length codes, one per sequence.
    pub ll_code: Vec<u8>,
    /// Offset codes, one per sequence.
    pub of_code: Vec<u8>,
    /// Match-length codes, one per sequence.
    pub ml_code: Vec<u8>,
    /// Kind of the single long length, if any.
    pub long_length_type: LongLengthType,
    /// Index of the sequence holding the long length.
    pub long_length_pos: usize,
}

impl SeqStore {
    /// Creates an empty store.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            sequences: Vec::new(),
            ll_code: Vec::new(),
            of_code: Vec::new(),
            ml_code: Vec::new(),
            long_length_type: LongLengthType::None,
            long_length_pos: 0,
        }
    }

    /// Number of stored sequences.
    #[must_use]
    pub const fn nb_seq(&self) -> usize {
        self.sequences.len()
    }

    /// Clears all buffers while retaining their capacity.
    pub fn clear_keep_capacity(&mut self) {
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

// ---------------------------------------------------------------------------
// Decode simulation + repcode repair (Phase 3.4.5).
//
// Mirrors C `ZSTD_seqStore_resolveOffCodes` + `ZSTD_updateRep` +
// `ZSTD_resolveRepcodeToRawOffset` (`zstd_compress.c`).
// ---------------------------------------------------------------------------

/// Mirrors C `ZSTD_updateRep`.
pub const fn update_rep(rep: &mut RepStartType, off_base: u32, ll0: u32) {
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
#[must_use]
pub const fn resolve_repcode_to_raw_offset(rep: &RepStartType, off_base: u32, ll0: u32) -> u32 {
    repcode_value(rep, adjusted_repcode(off_base, ll0))
}

/// Mirrors C `ZSTD_seqStore_resolveOffCodes`. Mutates `sequences` in place:
///
/// for each repcode whose decode-simulated raw offset diverges from the
/// compression-simulated raw offset, replaces `off_base` with
/// `OFFSET_TO_OFFBASE(cRawOffset)`. Updates the two simulated histories as in C
/// (decode history uses the replacement value, compression history the original).
/// Returns the decode-simulated history (dRep) after the block.
pub fn resolve_off_codes(sequences: &mut [CompressSeq], initial: RepStartType) -> RepStartType {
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
