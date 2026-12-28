//! Sequences section encoding (Phase 3, subtask 3.1.3b / 3.1.8.10c).
//!
//! Faithful port of the C reference `ZSTD_seqToCodes` /
//! `ZSTD_buildSequencesStatistics` / `ZSTD_selectEncodingType` /
//! `ZSTD_buildCTable` / `ZSTD_encodeSequences_body` (`MEM_64bits`, no
//! long-offset splits).

pub(crate) mod encode;
pub(crate) mod entropy;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal external-sequence entry points used only by tests until the public surface is decided"
    )
)]
pub(crate) mod external;
pub(crate) mod seq_store;

pub(crate) use encode::{encode_sequences_body, encode_sequences_section};
pub(crate) use entropy::{
    EntropyContext, FseEntropy, build_sequences_statistics, build_table, count_codes,
    cross_entropy_cost, demote_offcode_repeat_mode, fse_bit_cost, select_encoding_type,
};
pub(crate) use seq_store::{
    CompressSeq, DEFAULTMAXOF, LL_DEFAULT_LOG, LONGNBSEQ, LongLengthType, MINMATCH, ML_DEFAULT_LOG,
    OF_DEFAULT_LOG, RepeatMode, SeqStore, SymbolEncodingType, llcode, mlcode, ofcode,
    resolve_off_codes, resolve_repcode_to_raw_offset, seq_to_codes, update_rep,
};

#[cfg(test)]
mod tests;
