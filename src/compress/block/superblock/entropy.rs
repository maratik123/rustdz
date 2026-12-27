//! Entropy-table handling for super-blocks.

use crate::compress::consts::BLOCKSIZE_MAX;
use crate::compress::histogram::histogram;
use crate::compress::huffman::{
    HuffmanTable, estimate_compressed_size, optimal_huff_log, validate_c_table, write_header,
};
use crate::compress::sequences::{
    FseEntropy, RepeatMode, SeqStore, SymbolEncodingType, build_sequences_statistics,
};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

// Mirrors C `ZSTD_entropyCTables_t`: the entropy table set written once per
// frame into the first sub-block.
#[derive(Debug, Clone)]
pub(crate) struct EntropyCTables {
    pub huf: HuffmanTable,
    pub fse: FseEntropy,
}

// Mirrors C `ZSTD_hufCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct HufMetadata {
    // set_basic / set_rle / set_compressed / set_repeat.
    pub h_type: SymbolEncodingType,
    pub des_size: usize,
    pub des_buffer: Vec<u8>,
}

// Mirrors C `ZSTD_fseCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct FseMetadata {
    pub ll_type: SymbolEncodingType,
    pub of_type: SymbolEncodingType,
    pub ml_type: SymbolEncodingType,
    pub fse_tables_size: usize,
    pub fse_tables_buffer: Vec<u8>,
    pub last_count_size: usize,
}

// Mirrors C `ZSTD_entropyCTablesMetadata_t`.
#[derive(Debug, Clone)]
pub(crate) struct EntropyMetadata {
    pub huf: HufMetadata,
    pub fse: FseMetadata,
}

// Mirrors C `ZSTD_needSequenceEntropyTables`.
pub(crate) const fn needs_sequence_entropy_tables(meta: &FseMetadata) -> bool {
    matches!(
        meta.ll_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    ) || matches!(
        meta.ml_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    ) || matches!(
        meta.of_type,
        SymbolEncodingType::Compressed | SymbolEncodingType::Rle
    )
}

// --- Stage 6.8.7b1: entropy stats + next-table build (mirrors
// --- C `ZSTD_buildBlockEntropyStats_literals` / `ZSTD_buildBlockEntropyStats_sequences`).
// --- Pure port; not wired into the encode path in this stage.

/// Minimum literals size worth attempting Huffman compression: 6 when the
/// previous table was confirmed (`repeatMode == Valid`), else 63 (mirrors
/// `COMPRESS_LITERALS_SIZE_MIN`).
const COMPRESS_LITERALS_SIZE_MIN: usize = 63;

/// `LitHufLog` in C (max Huffman table log for literals).
const LIT_HUF_LOG: u8 = 11;

/// Literal-size header flag: `3 + (litSize >= 1 KB) + (litSize >= 16 KB)` lives
/// in the non-superblock `ZSTD_estimateBlockSize_literal`. The superblock path
/// hard-codes a 3-byte header (`literalSectionHeaderSize = 3` in
/// `zstd_compress_superblock.c`) — do NOT use the 1 KB/16 KB formula here.
const HUF_SYMBOL_VALUES: usize = 256;

// Mirrors C `HIST_count_wksp` (literals literal-set counting): returns the
// per-symbol histogram, the highest present symbol, and the largest count.
fn count_literal_histogram(literals: &[u8]) -> ([u32; HUF_SYMBOL_VALUES], usize, u32) {
    let counts = histogram(literals);
    let mut max = 255usize;
    while max > 0 && counts[max] == 0 {
        max -= 1;
    }
    let largest = counts.iter().copied().max().unwrap_or(0);
    (counts, max, largest)
}

// Mirrors C `ZSTD_buildBlockEntropyStats_literals`.
//
// Returns the next Huffman table, the entropy metadata (hType + serialized
// header), and the next `repeatMode` for the table carried by `EntropyCTables`.
// The metadata's `des_buffer`/`des_size` are only populated for `set_compressed`;
// all other outcomes return 0-byte headers (C: `return 0`).
/// Metadata with no serialized header (basic/RLE/repeat outcomes).
const fn no_des_metadata(h_type: SymbolEncodingType) -> HufMetadata {
    HufMetadata {
        h_type,
        des_size: 0,
        des_buffer: Vec::new(),
    }
}

pub(crate) fn build_entropy_stats_literals(
    src: &[u8],
    prev_huf: &HuffmanTable,
    prev_repeat_mode: RepeatMode,
    literals_compression_disabled: bool,
    optimal_depth: bool,
    scratch: &mut EntropyScratch,
) -> Result<(HuffmanTable, HufMetadata, RepeatMode), Error> {
    let mut next_huf = prev_huf.clone();
    let src_size = src.len();

    if literals_compression_disabled {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let min_lit_size = if prev_repeat_mode == RepeatMode::Valid {
        6
    } else {
        COMPRESS_LITERALS_SIZE_MIN
    };
    if src_size <= min_lit_size {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let (counts, max_symbol_value, largest) = count_literal_histogram(src);
    if largest as usize == src_size {
        // Only one distinct literal symbol -> RLE.
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Rle),
            prev_repeat_mode,
        ));
    }
    if largest as usize <= (src_size >> 7) + 4 {
        // Heuristic: not compressible.
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    // Validate the previous Huffman table against the current histogram.
    let mut repeat = prev_repeat_mode;
    if repeat == RepeatMode::Check && !validate_c_table(prev_huf, &counts, max_symbol_value) {
        repeat = RepeatMode::None;
    }

    // Build the new Huffman table.
    let huff_log = optimal_huff_log(
        &counts,
        max_symbol_value,
        src_size,
        LIT_HUF_LOG,
        optimal_depth,
        scratch,
    );
    let new_table = crate::compress::huffman::build_table(&counts, huff_log)?;
    let new_c_size = estimate_compressed_size(&new_table, &counts, max_symbol_value);

    // Build and serialize the CTable description.
    write_header(&new_table, BLOCKSIZE_MAX as usize, scratch)?;
    let h_size = scratch.huf_header_buf.len();

    // Repeat check: is the old table smaller?
    if repeat != RepeatMode::None {
        let old_c_size = estimate_compressed_size(prev_huf, &counts, max_symbol_value);
        if old_c_size < src_size && (old_c_size <= h_size + new_c_size || h_size + 12 >= src_size) {
            return Ok((
                next_huf,
                HufMetadata {
                    h_type: SymbolEncodingType::Repeat,
                    des_size: 0,
                    des_buffer: Vec::new(),
                },
                prev_repeat_mode,
            ));
        }
    }

    // No gain?
    if new_c_size + h_size >= src_size {
        return Ok((
            next_huf,
            no_des_metadata(SymbolEncodingType::Basic),
            prev_repeat_mode,
        ));
    }

    let des_buffer = scratch.huf_header_buf.clone();
    next_huf = new_table;
    Ok((
        next_huf,
        HufMetadata {
            h_type: SymbolEncodingType::Compressed,
            des_size: h_size,
            des_buffer,
        },
        RepeatMode::Check,
    ))
}

// Mirrors C `ZSTD_buildBlockEntropyStats_sequences`: reuses the plain-path
// `build_sequences_statistics` (same LL/OF/ML construction flows) and wraps the
// result in `FseMetadata`. Writes the table bodies into the returned metadata's
// `fse_tables_buffer`.
pub(crate) fn build_entropy_stats_sequences(
    store: &SeqStore,
    prev: &FseEntropy,
    strategy: Strategy,
    scratch: &mut EntropyScratch,
) -> Result<(FseEntropy, FseMetadata), Error> {
    let nb_seq = store.nb_seq();
    let mut next = FseEntropy::default();
    let mut out = Vec::new();
    let (ll_type, of_type, ml_type, last_count_size) =
        build_sequences_statistics(store, nb_seq, prev, &mut next, strategy, &mut out, scratch)?;
    let meta = FseMetadata {
        ll_type,
        of_type,
        ml_type,
        fse_tables_size: out.len(),
        fse_tables_buffer: out,
        last_count_size,
    };
    Ok((next, meta))
}

/// The full entropy build for a super-block: literals entropy plus sequences
/// entropy. Mirrors C `ZSTD_buildBlockEntropyStats`. Returns the metadata
/// (headers to write into the first sub-block) and the next table sets
/// (`huf`/`fse`) used for repeat-mode tracking later.
pub(crate) struct EntropyBuild {
    pub metadata: EntropyMetadata,
    pub huf: HuffmanTable,
    pub huf_repeat_mode: RepeatMode,
    pub fse: FseEntropy,
}

/// Inputs for `ZSTD_buildBlockEntropyStats`.
pub(crate) struct EntropyBuildInput<'a> {
    pub literals: &'a [u8],
    pub store: &'a SeqStore,
    pub prev_huf: &'a HuffmanTable,
    pub prev_huf_repeat_mode: RepeatMode,
    pub prev_fse: &'a FseEntropy,
    pub strategy: Strategy,
    pub literals_compression_disabled: bool,
    pub optimal_depth: bool,
    pub scratch: &'a mut EntropyScratch,
}

// Mirrors C `ZSTD_buildBlockEntropyStats`.
pub(crate) fn build_entropy_metadata(input: EntropyBuildInput<'_>) -> Result<EntropyBuild, Error> {
    let EntropyBuildInput {
        literals,
        store,
        prev_huf,
        prev_huf_repeat_mode,
        prev_fse,
        strategy,
        literals_compression_disabled,
        optimal_depth,
        scratch,
    } = input;
    let (huf, huf_meta, huf_repeat_mode) = build_entropy_stats_literals(
        literals,
        prev_huf,
        prev_huf_repeat_mode,
        literals_compression_disabled,
        optimal_depth,
        scratch,
    )?;
    let (fse, fse_meta) = build_entropy_stats_sequences(store, prev_fse, strategy, scratch)?;
    let metadata = EntropyMetadata {
        huf: huf_meta,
        fse: fse_meta,
    };
    Ok(EntropyBuild {
        metadata,
        huf,
        huf_repeat_mode,
        fse,
    })
}
