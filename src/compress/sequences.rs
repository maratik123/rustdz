//! Sequences section encoding (Phase 3, subtask 3.1.3b / 3.1.8.10c).
//!
//! Faithful port of the C reference `ZSTD_seqToCodes` /
//! `ZSTD_buildSequencesStatistics` / `ZSTD_selectEncodingType` /
//! `ZSTD_buildCTable` / `ZSTD_encodeSequences_body` (`MEM_64bits`, no
//! long-offset splits).

use crate::common::{REP_START_LEN, RepStartType, adjusted_repcode, highbit32, repcode_value};
use crate::compress::fse::{
    BitCStream, CState, CTable, bit_cost, build_c_table, encode_symbol, flush_c_state,
    init_c_state, init_c_state2, normalize_count, optimal_table_log, rle_c_table,
    write_ncount_body,
};
use crate::decompress::sequences::{
    LL_BITS, LL_DEFAULT_NORM, ML_BITS, ML_DEFAULT_NORM, OF_DEFAULT_NORM,
};
use crate::error::Error;
use crate::parameters::Strategy;

pub(crate) const MINMATCH: u32 = 3;
pub(crate) const LL_FSE_LOG: u32 = 9;
pub(crate) const ML_FSE_LOG: u32 = 9;
pub(crate) const OF_FSE_LOG: u32 = 8;
pub(crate) const LL_DEFAULT_LOG: u32 = 6;
pub(crate) const OF_DEFAULT_LOG: u32 = 5;
pub(crate) const ML_DEFAULT_LOG: u32 = 6;
pub(crate) const DEFAULTMAXOF: usize = 28;
pub(crate) const LONGNBSEQ: usize = 0x7F00;
const STREAM_ACCUMULATOR_MIN: u32 = 57;
pub(crate) const MAXLL: usize = 35;
pub(crate) const MAXOF: usize = 31;
pub(crate) const MAXML: usize = 52;
const ZSTD_USE_LOW_PROB_COUNT: usize = 2048;

/// -log2(x / 256) lookup table for x in [0, 256).
/// If x == 0: Return 0
/// Else: Return floor(-log2(x / 256) * 256).
const K_INVERSE_PROBABILITY_LOG_256: &[u32; 256] = &[
    0, 2048, 1792, 1642, 1536, 1453, 1386, 1329, 1280, 1236, 1197, 1162, 1130, 1100, 1073, 1047,
    1024, 1001, 980, 960, 941, 923, 906, 889, 874, 859, 844, 830, 817, 804, 791, 779, 768, 756,
    745, 734, 724, 714, 704, 694, 685, 676, 667, 658, 650, 642, 633, 626, 618, 610, 603, 595, 588,
    581, 574, 567, 561, 554, 548, 542, 535, 529, 523, 517, 512, 506, 500, 495, 489, 484, 478, 473,
    468, 463, 458, 453, 448, 443, 438, 434, 429, 424, 420, 415, 411, 407, 402, 398, 394, 390, 386,
    382, 377, 373, 370, 366, 362, 358, 354, 350, 347, 343, 339, 336, 332, 329, 325, 322, 318, 315,
    311, 308, 305, 302, 298, 295, 292, 289, 286, 282, 279, 276, 273, 270, 267, 264, 261, 258, 256,
    253, 250, 247, 244, 241, 239, 236, 233, 230, 228, 225, 222, 220, 217, 215, 212, 209, 207, 204,
    202, 199, 197, 194, 192, 190, 187, 185, 182, 180, 178, 175, 173, 171, 168, 166, 164, 162, 159,
    157, 155, 153, 151, 149, 146, 144, 142, 140, 138, 136, 134, 132, 130, 128, 126, 123, 121, 119,
    117, 115, 114, 112, 110, 108, 106, 104, 102, 100, 98, 96, 94, 93, 91, 89, 87, 85, 83, 82, 80,
    78, 76, 74, 73, 71, 69, 67, 66, 64, 62, 61, 59, 57, 55, 54, 52, 50, 49, 47, 46, 44, 42, 41, 39,
    37, 36, 34, 33, 31, 30, 28, 26, 25, 23, 22, 20, 19, 17, 16, 14, 13, 11, 10, 8, 7, 5, 4, 2, 1,
];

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LongLengthType {
    None,
    LiteralLength,
    MatchLength,
}

/// A sequences store mirroring C `SeqStore_t`.
#[derive(Debug, Clone)]
pub(crate) struct SeqStore {
    pub sequences: Vec<CompressSeq>,
    pub ll_code: Vec<u8>,
    pub of_code: Vec<u8>,
    pub ml_code: Vec<u8>,
    pub long_length_type: LongLengthType,
    pub long_length_pos: usize,
}

impl SeqStore {
    pub(crate) const fn nb_seq(&self) -> usize {
        self.sequences.len()
    }
}

/// Mirrors C `ZSTD_seqToCodes` (`MEM_64bits` — longOffsets always 0).
fn seq_to_codes(store: &mut SeqStore) -> Result<(), Error> {
    let nb_seq = store.sequences.len();
    if store.ll_code.len() != nb_seq {
        store.ll_code = vec![0u8; nb_seq];
        store.of_code = vec![0u8; nb_seq];
        store.ml_code = vec![0u8; nb_seq];
    }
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

/// Mirrors C `ZSTD_useLowProbCount`.
const fn use_low_prob_count(nb_seq: usize) -> bool {
    nb_seq >= ZSTD_USE_LOW_PROB_COUNT
}

/// Mirrors C `ZSTD_entropyCost` (bits; caller multiplies by 8 for bytes).
fn entropy_cost(count: &[u32], max: usize, total: usize) -> usize {
    let total = total as u64;
    let mut cost = 0u64;
    for &count_s in count.iter().take(max + 1) {
        let norm_raw = 256 * u64::from(count_s) / total;
        let norm = u32::try_from(norm_raw).unwrap_or(0);
        let norm = if count_s != 0 && norm == 0 { 1 } else { norm };
        cost += u64::from(count_s) * u64::from(K_INVERSE_PROBABILITY_LOG_256[norm as usize]);
    }
    (cost >> 8) as usize
}

/// Mirrors C `ZSTD_crossEntropyCost`.
pub(crate) fn cross_entropy_cost(
    norm: &[i16],
    accuracy_log: u32,
    count: &[u32],
    max: usize,
) -> usize {
    let shift = 8 - accuracy_log;
    let mut cost = 0u64;
    for (&norm_s, &count_s) in norm.iter().zip(count.iter()).take(max + 1) {
        let norm_acc = if norm_s == -1 {
            1u32
        } else {
            u32::try_from(norm_s).unwrap_or(0)
        };
        let norm_256 = norm_acc << shift;
        cost += u64::from(count_s)
            * u64::from(K_INVERSE_PROBABILITY_LOG_256[(norm_256 & 0xFF) as usize]);
    }
    (cost >> 8) as usize
}

/// Mirrors C `ZSTD_fseBitCost`. Returns `Err` when the repeat table cannot
/// represent the distribution (mirrors C GENERIC error).
pub(crate) fn fse_bit_cost(ct: &CTable, count: &[u32], max: usize) -> Result<usize, Error> {
    const K_ACCURACY_LOG: u32 = 8;
    if usize::from(ct.max_symbol_value) < max {
        return Err(Error::InvalidHuffmanTable);
    }
    let mut state = CState::default();
    init_c_state(&mut state, ct);
    let table_log = u32::from(state.table_log);
    let mut cost = 0u64;
    for (s, &count_s) in count.iter().take(max + 1).enumerate() {
        if count_s == 0 {
            continue;
        }
        let s32 = u32::try_from(s).map_err(|_| Error::InvalidHuffmanTable)?;
        let bad_cost = (table_log + 1) << K_ACCURACY_LOG;
        let bit_cost_val = bit_cost(ct, table_log, s32, K_ACCURACY_LOG);
        if bit_cost_val >= bad_cost {
            return Err(Error::InvalidHuffmanTable);
        }
        cost += u64::from(count_s) * u64::from(bit_cost_val);
    }
    Ok((cost >> K_ACCURACY_LOG) as usize)
}

/// Mirrors C `ZSTD_NCountCost` (bit cost of the `NCount` header, in bits).
fn n_count_cost(count: &[u32], max: usize, nb_seq: usize, fse_log: u32) -> Result<usize, Error> {
    let table_log = optimal_table_log(fse_log, nb_seq, max);
    let use_low_prob = use_low_prob_count(nb_seq);
    let nb_seq32 = u32::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?;
    let norm = normalize_count(count, max, nb_seq32, table_log, use_low_prob)?;
    let wksp = write_ncount_body(&norm, max, table_log)?;
    Ok(wksp.len())
}

/// Mirrors C `HIST_countFast_wksp` (fast path): counts codes in `codes`,
/// trims `maxSymbolValue` down to the highest present symbol, returns the
/// counts [0..=max], the trimmed max, and the largest count (most frequent).
pub(crate) fn count_codes(codes: &[u8], max_symbol_value: usize) -> (Vec<u32>, usize, usize) {
    let mut count = vec![0u32; max_symbol_value + 1];
    if codes.is_empty() {
        return (count, 0, 0);
    }
    let mut max = max_symbol_value;
    for &c in codes {
        let c = usize::from(c);
        if c <= max_symbol_value {
            count[c] += 1;
        }
    }
    while max > 0 && count[max] == 0 {
        max -= 1;
    }
    let most_frequent = count.iter().copied().max().unwrap_or(0) as usize;
    (count, max, most_frequent)
}

/// Shared entropy-context args for the LL/OF/ML table construction
/// (counts, table bounds, FSE log, previous table and default metadata).
pub(crate) struct EntropyContext<'a> {
    pub count: &'a [u32],
    pub max: usize,
    pub nb_seq: usize,
    pub fse_log: u32,
    pub prev_ctable: &'a CTable,
    pub default_norm: &'a [i16],
    pub default_log: u32,
}

/// Mirrors C `ZSTD_selectEncodingType`.
pub(crate) fn select_encoding_type(
    ctx: &EntropyContext<'_>,
    repeat_mode: &mut RepeatMode,
    most_frequent: usize,
    default_allowed: bool,
    strategy: Strategy,
) -> Result<SymbolEncodingType, Error> {
    let count = ctx.count;
    let max = ctx.max;
    let nb_seq = ctx.nb_seq;
    let fse_log = ctx.fse_log;
    let prev_ctable = ctx.prev_ctable;
    let default_norm = ctx.default_norm;
    let default_log = ctx.default_log;
    if most_frequent == nb_seq {
        *repeat_mode = RepeatMode::None;
        if default_allowed && nb_seq <= 2 {
            return Ok(SymbolEncodingType::Basic);
        }
        return Ok(SymbolEncodingType::Rle);
    }
    if strategy < Strategy::Lazy
    /* ZSTD_lazy */
    {
        if default_allowed {
            const STATIC_FSE_NB_SEQ_MAX: usize = 1000;
            const BASE_LOG: usize = 3;
            let mult =
                9usize - usize::try_from(strategy as u32).map_err(|_| Error::InvalidBlock)?;
            let dynamic_fse_nb_seq_min = ((1usize << default_log) * mult) >> BASE_LOG;
            if *repeat_mode == RepeatMode::Valid && nb_seq < STATIC_FSE_NB_SEQ_MAX {
                return Ok(SymbolEncodingType::Repeat);
            }
            if nb_seq < dynamic_fse_nb_seq_min || most_frequent < (nb_seq >> (default_log - 1)) {
                *repeat_mode = RepeatMode::None;
                return Ok(SymbolEncodingType::Basic);
            }
        }
    } else {
        let basic_cost = if default_allowed {
            cross_entropy_cost(default_norm, default_log, count, max)
        } else {
            usize::MAX
        };
        let repeat_cost = if *repeat_mode == RepeatMode::None {
            usize::MAX
        } else {
            let rc = fse_bit_cost(prev_ctable, count, max);
            rc.unwrap_or(usize::MAX)
        };
        let n_count_cost_val = n_count_cost(count, max, nb_seq, fse_log)?;
        let compressed_cost =
            (n_count_cost_val << 3).saturating_add(entropy_cost(count, max, nb_seq));

        if basic_cost <= repeat_cost && basic_cost <= compressed_cost {
            *repeat_mode = RepeatMode::None;
            return Ok(SymbolEncodingType::Basic);
        }
        if repeat_cost <= compressed_cost {
            return Ok(SymbolEncodingType::Repeat);
        }
    }
    *repeat_mode = RepeatMode::Check;
    Ok(SymbolEncodingType::Compressed)
}

/// Mirrors C `ZSTD_buildCTable` (`set_rle` / `set_basic` / `set_repeat` / `set_compressed`).
///
/// On success, `next` holds the table and `header` is appended with the serialized
/// table description (1 byte for `set_rle`, 0 bytes for basic/repeat, the
/// `NCount` header for `set_compressed`).
pub(crate) fn build_table(
    ctx: &EntropyContext<'_>,
    type_: SymbolEncodingType,
    code_table: &[u8],
    default_max: usize,
    next: &mut CTable,
    header: &mut Vec<u8>,
) -> Result<usize, Error> {
    let count = ctx.count;
    let max = ctx.max;
    let nb_seq = ctx.nb_seq;
    let fse_log = ctx.fse_log;
    let prev_ctable = ctx.prev_ctable;
    let default_norm = ctx.default_norm;
    let default_log = ctx.default_log;
    match type_ {
        SymbolEncodingType::Rle => {
            let table = rle_c_table(u8::try_from(max).map_err(|_| Error::InvalidBlock)?);
            *next = table;
            if code_table.is_empty() {
                return Err(Error::InvalidBlock);
            }
            header.clear();
            header.push(code_table[0]);
            Ok(1)
        }
        SymbolEncodingType::Basic => {
            let table = build_c_table(
                default_norm,
                default_max,
                u8::try_from(default_log).map_err(|_| Error::InvalidBlock)?,
            )?;
            *next = table;
            header.clear();
            Ok(0)
        }
        SymbolEncodingType::Repeat => {
            *next = prev_ctable.clone();
            header.clear();
            Ok(0)
        }
        SymbolEncodingType::Compressed => {
            if nb_seq == 0 {
                return Err(Error::InvalidBlock);
            }
            let code_last = code_table[nb_seq - 1] as usize;
            let mut count_work = count.to_vec();
            let mut nb_seq_1 = nb_seq;
            if count_work[code_last] > 1 {
                count_work[code_last] -= 1;
                nb_seq_1 -= 1;
            }
            if nb_seq_1 < 2 {
                return Err(Error::InvalidHuffmanTable);
            }
            let table_log = optimal_table_log(fse_log, nb_seq, max);
            let use_low_prob = use_low_prob_count(nb_seq_1);
            let norm = normalize_count(
                &count_work,
                max,
                u32::try_from(nb_seq_1).map_err(|_| Error::InvalidBlock)?,
                table_log,
                use_low_prob,
            )?;
            let ncount = write_ncount_body(&norm, max, table_log)?;
            let table = build_c_table(&norm, max, table_log)?;
            *next = table;
            header.clear();
            header.extend_from_slice(&ncount);
            Ok(ncount.len())
        }
    }
}

struct TableJob<'a> {
    codes: &'a [u8],
    count_max: usize,
    default_max: usize,
    nb_seq: usize,
    fse_log: u32,
    default_norm: &'a [i16],
    default_log: u32,
    prev_table: &'a CTable,
    next_table: &'a mut CTable,
    repeat_mode: RepeatMode,
    default_allowed: Option<bool>,
    strategy: Strategy,
}

/// Mirrors one LL/OF/ML table construction: count, encode type selection,
/// table build, header append, and the `last_count_size` bookkeeping.
fn build_one_table(
    job: &mut TableJob<'_>,
    out: &mut Vec<u8>,
    last_count_size: &mut usize,
) -> Result<SymbolEncodingType, Error> {
    let (count, max, most_frequent) = count_codes(job.codes, job.count_max);
    let default_allowed = job.default_allowed.unwrap_or(max <= DEFAULTMAXOF);
    let ctx = EntropyContext {
        count: &count,
        max,
        nb_seq: job.nb_seq,
        fse_log: job.fse_log,
        prev_ctable: job.prev_table,
        default_norm: job.default_norm,
        default_log: job.default_log,
    };
    let type_ = select_encoding_type(
        &ctx,
        &mut job.repeat_mode,
        most_frequent,
        default_allowed,
        job.strategy,
    )?;
    let mut header = Vec::new();
    let size = build_table(
        &ctx,
        type_,
        job.codes,
        job.default_max,
        job.next_table,
        &mut header,
    )?;
    if type_ == SymbolEncodingType::Compressed {
        *last_count_size = size;
    }
    out.extend_from_slice(&header);
    Ok(type_)
}

/// Mirrors C `ZSTD_buildSequencesStatistics` (`MEM_64bits`; writes LL/OF/ML table
/// bodies into `out` and updates `next` tables + repeat modes).
fn build_sequences_statistics(
    store: &SeqStore,
    nb_seq: usize,
    prev: &FseEntropy,
    next: &mut FseEntropy,
    strategy: Strategy,
    out: &mut Vec<u8>,
) -> Result<
    (
        SymbolEncodingType,
        SymbolEncodingType,
        SymbolEncodingType,
        usize,
    ),
    Error,
> {
    let ll_codes = &store.ll_code;
    let of_codes = &store.of_code;
    let ml_codes = &store.ml_code;

    let mut last_count_size = 0usize;

    // Literal length
    let mut job = TableJob {
        codes: ll_codes,
        count_max: MAXLL,
        default_max: MAXLL,
        nb_seq,
        fse_log: LL_FSE_LOG,
        default_norm: LL_DEFAULT_NORM,
        default_log: LL_DEFAULT_LOG,
        default_allowed: Some(true),
        prev_table: &prev.litlength_c_table,
        next_table: &mut next.litlength_c_table,
        repeat_mode: prev.litlength_repeat_mode,
        strategy,
    };
    let ll_type = build_one_table(&mut job, out, &mut last_count_size)?;
    next.litlength_repeat_mode = job.repeat_mode;

    // Offset bits
    let mut job = TableJob {
        codes: of_codes,
        count_max: MAXOF,
        default_max: DEFAULTMAXOF,
        nb_seq,
        fse_log: OF_FSE_LOG,
        default_norm: OF_DEFAULT_NORM,
        default_log: OF_DEFAULT_LOG,
        default_allowed: None,
        prev_table: &prev.offcode_c_table,
        next_table: &mut next.offcode_c_table,
        repeat_mode: prev.offcode_repeat_mode,
        strategy,
    };
    let of_type = build_one_table(&mut job, out, &mut last_count_size)?;
    next.offcode_repeat_mode = job.repeat_mode;

    // Match length
    let mut job = TableJob {
        codes: ml_codes,
        count_max: MAXML,
        default_max: MAXML,
        nb_seq,
        fse_log: ML_FSE_LOG,
        default_norm: ML_DEFAULT_NORM,
        default_log: ML_DEFAULT_LOG,
        default_allowed: Some(true),
        prev_table: &prev.matchlength_c_table,
        next_table: &mut next.matchlength_c_table,
        repeat_mode: prev.matchlength_repeat_mode,
        strategy,
    };
    let ml_type = build_one_table(&mut job, out, &mut last_count_size)?;
    next.matchlength_repeat_mode = job.repeat_mode;

    Ok((ll_type, of_type, ml_type, last_count_size))
}

/// FSE tables state (mirror C `ZSTD_fseCTables_t`).
#[derive(Debug, Clone, Default)]
pub(crate) struct FseEntropy {
    pub litlength_repeat_mode: RepeatMode,
    pub offcode_repeat_mode: RepeatMode,
    pub matchlength_repeat_mode: RepeatMode,
    pub litlength_c_table: CTable,
    pub offcode_c_table: CTable,
    pub matchlength_c_table: CTable,
}

/// Confirm entropy tables after a successful compressed block (C reference
/// `confirmRepcodesAndEntropyTables`): demote offcode Valid->Check, promote
/// litlength/matchlength Check->Valid.
impl FseEntropy {
    pub(crate) fn confirm_after_block(&mut self) {
        if self.offcode_repeat_mode == RepeatMode::Valid {
            self.offcode_repeat_mode = RepeatMode::Check;
        }
        if self.litlength_repeat_mode == RepeatMode::Check {
            self.litlength_repeat_mode = RepeatMode::Valid;
        }
        if self.matchlength_repeat_mode == RepeatMode::Check {
            self.matchlength_repeat_mode = RepeatMode::Valid;
        }
    }
}

/// Initialize the three C states from the last sequence and emit its bit payload.
fn encode_first_seq(
    stream: &mut BitCStream,
    next: &FseEntropy,
    store: &SeqStore,
) -> Result<(CState, CState, CState), Error> {
    let nb_seq = store.nb_seq();
    let ll_codes = &store.ll_code;
    let of_codes = &store.of_code;
    let ml_codes = &store.ml_code;
    let sequences = &store.sequences;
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
    let nb_seq = store.nb_seq();
    let ll_codes = &store.ll_code;
    let of_codes = &store.of_code;
    let ml_codes = &store.ml_code;
    let sequences = &store.sequences;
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
fn encode_sequences_body(
    store: &SeqStore,
    next: &FseEntropy,
    out: &mut Vec<u8>,
) -> Result<usize, Error> {
    let nb_seq = store.nb_seq();
    let bound = nb_seq * 3 + 4096;
    let mut stream = BitCStream::new(bound)?;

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
        build_sequences_statistics(store, nb_seq, prev, next, strategy, out)?;

    let seq_head = ((ll_type as u8) << 6) | ((of_type as u8) << 4) | ((ml_type as u8) << 2);
    out[seq_head_pos] = seq_head;

    let _bitstream_size = encode_sequences_body(store, next, out)?;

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
mod tests {
    use super::*;

    fn seq(literals: u32, off_base: u32, match_len: u32) -> CompressSeq {
        CompressSeq {
            literals_length: literals,
            off_base,
            match_length: match_len,
        }
    }

    fn store(
        seqs: Vec<CompressSeq>,
        ll: Vec<u8>,
        of: Vec<u8>,
        ml: Vec<u8>,
        lt: LongLengthType,
        pos: usize,
    ) -> SeqStore {
        SeqStore {
            sequences: seqs,
            ll_code: ll,
            of_code: of,
            ml_code: ml,
            long_length_type: lt,
            long_length_pos: pos,
        }
    }

    #[test]
    fn seq_to_codes_reallocs_code_vecs_when_mismatched() {
        let mut s = store(
            vec![seq(0, 5, 3), seq(1, 6, 4)],
            vec![],
            vec![],
            vec![],
            LongLengthType::None,
            0,
        );
        seq_to_codes(&mut s).expect("codes");
        assert_eq!(s.ll_code.len(), 2);
        assert_eq!(s.of_code.len(), 2);
        assert_eq!(s.ml_code.len(), 2);
        assert_eq!(s.ll_code[0], llcode(0));
        assert_eq!(s.of_code[0], ofcode(5));
        assert_eq!(s.ml_code[0], mlcode(0));
    }

    #[test]
    fn seq_to_codes_keeps_matching_code_vecs() {
        let mut s = store(
            vec![seq(0, 5, 3)],
            vec![0],
            vec![0],
            vec![0],
            LongLengthType::None,
            0,
        );
        seq_to_codes(&mut s).expect("codes");
        assert_eq!(s.ll_code.len(), 1);
        assert_eq!(s.ml_code[0], mlcode(0));
    }

    #[test]
    fn seq_to_codes_long_literal_length_overwrite() {
        let mut s = store(
            vec![seq(0, 5, 3)],
            vec![0],
            vec![0],
            vec![0],
            LongLengthType::LiteralLength,
            0,
        );
        seq_to_codes(&mut s).expect("codes");
        assert_eq!(s.ll_code[0], u8::try_from(MAXLL).unwrap());
    }

    #[test]
    fn seq_to_codes_long_match_length_overwrite() {
        let mut s = store(
            vec![seq(0, 5, 3)],
            vec![0],
            vec![0],
            vec![0],
            LongLengthType::MatchLength,
            0,
        );
        seq_to_codes(&mut s).expect("codes");
        assert_eq!(s.ml_code[0], u8::try_from(MAXML).unwrap());
    }

    #[test]
    fn build_table_basic_success() {
        let count = vec![2u32, 1u32];
        let ctx = EntropyContext {
            count: &count,
            max: 1,
            nb_seq: 3,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let size = build_table(
            &ctx,
            SymbolEncodingType::Basic,
            &[0u8, 1],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect("basic table");
        assert_eq!(size, 0);
        assert_eq!(header, []);
        assert!(next.max_symbol_value <= 35);
    }

    #[test]
    fn build_table_rle_success() {
        let count = vec![5u32];
        let ctx = EntropyContext {
            count: &count,
            max: 0,
            nb_seq: 5,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let size = build_table(
            &ctx,
            SymbolEncodingType::Rle,
            &[7u8],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect("rle table");
        assert_eq!(size, 1);
        assert_eq!(header, vec![7u8]);
    }

    #[test]
    fn build_table_rle_empty_code_table_fails() {
        let count = vec![5u32];
        let ctx = EntropyContext {
            count: &count,
            max: 0,
            nb_seq: 5,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let err = build_table(
            &ctx,
            SymbolEncodingType::Rle,
            &[],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect_err("empty code table");
        assert!(matches!(err, Error::InvalidBlock));
    }

    #[test]
    fn build_table_repeat_clones_prev() {
        let prev = CTable {
            table_log: 5,
            max_symbol_value: 10,
            state_table: vec![1u16, 2, 3],
            symbols: Vec::new(),
        };
        let count = vec![3u32, 1u32];
        let ctx = EntropyContext {
            count: &count,
            max: 1,
            nb_seq: 4,
            fse_log: LL_FSE_LOG,
            prev_ctable: &prev,
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let size = build_table(
            &ctx,
            SymbolEncodingType::Repeat,
            &[0u8, 1],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect("repeat table");
        assert_eq!(size, 0);
        assert_eq!(header, []);
        assert_eq!(next.table_log, 5);
        assert_eq!(next.max_symbol_value, 10);
    }

    #[test]
    fn build_table_compressed_zero_nb_seq_fails() {
        let count = vec![0u32];
        let ctx = EntropyContext {
            count: &count,
            max: 0,
            nb_seq: 0,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let err = build_table(
            &ctx,
            SymbolEncodingType::Compressed,
            &[],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect_err("zero nb_seq");
        assert!(matches!(err, Error::InvalidBlock));
    }

    #[test]
    fn build_table_compressed_fails_when_nb_seq_1_lt_2() {
        // count[last_code] > 1 triggers decrement, leaving nb_seq_1 = 1
        let count = vec![5u32, 2u32];
        let ctx = EntropyContext {
            count: &count,
            max: 1,
            nb_seq: 2,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let err = build_table(
            &ctx,
            SymbolEncodingType::Compressed,
            &[0u8, 1],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect_err("nb_seq_1 < 2");
        assert!(matches!(err, Error::InvalidHuffmanTable));
    }

    #[test]
    fn build_table_compressed_success() {
        // nb_seq = 3, last code = 1 with count 2 -> decrement to 1, nb_seq_1 = 2
        // count_work sums to nb_seq_1 after the decrement of the last code
        let count = vec![1u32, 2u32];
        let ctx = EntropyContext {
            count: &count,
            max: 1,
            nb_seq: 3,
            fse_log: LL_FSE_LOG,
            prev_ctable: &CTable::default(),
            default_norm: LL_DEFAULT_NORM,
            default_log: LL_DEFAULT_LOG,
        };
        let mut next = CTable::default();
        let mut header = Vec::new();
        let size = build_table(
            &ctx,
            SymbolEncodingType::Compressed,
            &[0u8, 1, 1],
            MAXLL,
            &mut next,
            &mut header,
        )
        .expect("compressed table");
        assert!(size > 0);
        assert_eq!(header.len(), size);
    }
}
