//! Typed-buffer workspace architecture for zero-allocation work.
//!
//! This module is crate-internal (not re-exported yet). Buffers are owned by
//! the workspace and reused across calls; `clear()` retains capacities so
//! subsequent frames do not reallocate. No unsafe code.

use crate::compress::fse::{CTable, SymbolTransform};
use crate::compress::ldm::{LdEntry, RawSeq};
use crate::compress::sequences::SeqStore;
use crate::compress::strategy::FoundMatch;
use crate::compress::strategy::btopt_price::Stretch;
use crate::decompress::literals::Sequence;

/// Entropy-coding scratch: FSE tables, Huffman buffers, bitstream.
#[derive(Debug, Default)]
pub(crate) struct EntropyScratch {
    pub fse_normalized: Vec<i16>,
    pub fse_cumul: Vec<u16>,
    pub fse_cumul_copy: Vec<u16>,
    pub fse_table_symbol: Vec<u8>,
    pub fse_state_table: Vec<u16>,
    pub fse_symbols: Vec<SymbolTransform>,
    /// Table built during header emission (reused across probe iterations).
    pub fse_ct: CTable,
    pub huf_header_buf: Vec<u8>,
    pub huf_stream_buf: Vec<u8>,
    /// Intermediate stream buffer for the 4-stream Huffman jump table.
    pub huf_stream_temp: Vec<u8>,
    pub bitstream_buf: Vec<u8>,
}

impl EntropyScratch {
    /// Clears all buffers while retaining capacity.
    pub(crate) fn clear(&mut self) {
        self.fse_normalized.clear();
        self.fse_cumul.clear();
        self.fse_cumul_copy.clear();
        self.fse_table_symbol.clear();
        self.fse_state_table.clear();
        self.fse_symbols.clear();
        self.fse_ct.state_table.clear();
        self.fse_ct.symbols.clear();
        self.fse_ct.table_log = 0;
        self.fse_ct.max_symbol_value = 0;
        self.huf_header_buf.clear();
        self.huf_stream_buf.clear();
        self.huf_stream_temp.clear();
        self.bitstream_buf.clear();
    }
}

/// Sequence store and header scratch.
#[derive(Debug, Default)]
pub(crate) struct SequenceScratch {
    pub seq_store: SeqStore,
    pub seq_header_buf: Vec<u8>,
}

impl SequenceScratch {
    /// Clears all buffers while retaining capacity.
    pub(crate) fn clear(&mut self) {
        self.seq_store.clear_keep_capacity();
        self.seq_header_buf.clear();
    }
}

/// Match-finder scratch: hash tables, matches, raw sequences, splits.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.3-8.3.4"
    )
)]
#[derive(Debug, Default)]
pub(crate) struct MatchFinderScratch {
    pub hash_table: Vec<u32>,
    pub chain_table: Vec<u32>,
    pub literals_buf: Vec<u8>,
    pub matches: Vec<FoundMatch>,
    pub raw_sequences: Vec<RawSeq>,
    pub stretches: Vec<Stretch>,
    pub ldm_hash: Vec<LdEntry>,
    pub ldm_buckets: Vec<u8>,
    pub splits: Vec<usize>,
    pub literal_offsets: Vec<usize>,
}

/// Block assembly scratch.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.3-8.3.4"
    )
)]
#[derive(Debug, Default)]
pub(crate) struct BlockScratch {
    pub block_body: Vec<u8>,
    pub raw_literals: Vec<u8>,
    pub repaired_body: Vec<u8>,
}

/// Create-and-reuse compress workspace.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.3-8.3.5"
    )
)]
#[derive(Debug, Default)]
pub(crate) struct CompressWorkspace {
    pub entropy: EntropyScratch,
    pub sequences: SequenceScratch,
    pub matcher: MatchFinderScratch,
    pub block: BlockScratch,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.3-8.3.5"
    )
)]
impl CompressWorkspace {
    pub(crate) const fn new() -> Self {
        Self {
            entropy: EntropyScratch {
                fse_normalized: Vec::new(),
                fse_cumul: Vec::new(),
                fse_cumul_copy: Vec::new(),
                fse_table_symbol: Vec::new(),
                fse_state_table: Vec::new(),
                fse_symbols: Vec::new(),
                fse_ct: CTable {
                    table_log: 0,
                    max_symbol_value: 0,
                    state_table: Vec::new(),
                    symbols: Vec::new(),
                },
                huf_header_buf: Vec::new(),
                huf_stream_buf: Vec::new(),
                huf_stream_temp: Vec::new(),
                bitstream_buf: Vec::new(),
            },
            sequences: SequenceScratch {
                seq_store: SeqStore::new(),
                seq_header_buf: Vec::new(),
            },
            matcher: MatchFinderScratch {
                hash_table: Vec::new(),
                chain_table: Vec::new(),
                literals_buf: Vec::new(),
                matches: Vec::new(),
                raw_sequences: Vec::new(),
                stretches: Vec::new(),
                ldm_hash: Vec::new(),
                ldm_buckets: Vec::new(),
                splits: Vec::new(),
                literal_offsets: Vec::new(),
            },
            block: BlockScratch {
                block_body: Vec::new(),
                raw_literals: Vec::new(),
                repaired_body: Vec::new(),
            },
        }
    }

    /// Clears all buffers while retaining capacity.
    pub(crate) fn clear(&mut self) {
        self.entropy.clear();
        self.sequences.clear();
        self.matcher.hash_table.clear();
        self.matcher.chain_table.clear();
        self.matcher.literals_buf.clear();
        self.matcher.matches.clear();
        self.matcher.raw_sequences.clear();
        self.matcher.stretches.clear();
        self.matcher.ldm_hash.clear();
        self.matcher.ldm_buckets.clear();
        self.matcher.splits.clear();
        self.matcher.literal_offsets.clear();
        self.block.block_body.clear();
        self.block.raw_literals.clear();
        self.block.repaired_body.clear();
    }
}

/// Decompress-side workspace.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.5"
    )
)]
#[derive(Debug, Default)]
pub(crate) struct DecompressWorkspace {
    pub fse_normalized: Vec<i16>,
    pub huf_weights: Vec<u8>,
    pub huf_order: Vec<u8>,
    pub literals_buf: Vec<u8>,
    pub sequences: Vec<Sequence>,
    pub dict_prefix_buf: Vec<u8>,
    pub scratch_u8: Vec<u8>,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "8.3.1 creates the workspace framework; consumers arrive in 8.3.5"
    )
)]
impl DecompressWorkspace {
    pub(crate) const fn new() -> Self {
        Self {
            fse_normalized: Vec::new(),
            huf_weights: Vec::new(),
            huf_order: Vec::new(),
            literals_buf: Vec::new(),
            sequences: Vec::new(),
            dict_prefix_buf: Vec::new(),
            scratch_u8: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.fse_normalized.clear();
        self.huf_weights.clear();
        self.huf_order.clear();
        self.literals_buf.clear();
        self.sequences.clear();
        self.dict_prefix_buf.clear();
        self.scratch_u8.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_workspace_new_and_clear_keeps_capacity() {
        let mut ws = CompressWorkspace::new();
        assert_eq!(ws.entropy.fse_normalized, Vec::<i16>::new());
        assert_eq!(ws.entropy.huf_stream_buf, Vec::<u8>::new());
        assert_eq!(
            ws.sequences.seq_store.sequences,
            Vec::<crate::compress::sequences::CompressSeq>::new()
        );
        assert_eq!(ws.matcher.matches, Vec::<FoundMatch>::new());
        assert_eq!(ws.block.repaired_body, Vec::<u8>::new());

        ws.entropy.fse_normalized.push(1);
        ws.entropy.fse_normalized.reserve(64);
        ws.matcher.matches.push(FoundMatch { off: 0, len: 3 });
        ws.sequences
            .seq_store
            .sequences
            .push(crate::compress::sequences::CompressSeq::plain(1, 1, 3).unwrap());

        let cap = ws.entropy.fse_normalized.capacity();
        ws.clear();
        assert_eq!(ws.entropy.fse_normalized, Vec::<i16>::new());
        assert_eq!(ws.entropy.fse_normalized.capacity(), cap);
        assert_eq!(ws.matcher.matches, Vec::<FoundMatch>::new());
        assert_eq!(
            ws.sequences.seq_store.sequences,
            Vec::<crate::compress::sequences::CompressSeq>::new()
        );
    }

    #[test]
    fn decompress_workspace_new_and_clear_keeps_capacity() {
        let mut ws = DecompressWorkspace::new();
        ws.sequences.push(Sequence {
            literals_length: 0,
            offset_value: 0,
            match_length: 0,
        });
        ws.literals_buf.reserve(32);
        let cap = ws.literals_buf.capacity();
        ws.clear();
        assert_eq!(ws.literals_buf, Vec::<u8>::new());
        assert_eq!(ws.literals_buf.capacity(), cap);
        assert_eq!(ws.sequences, Vec::<Sequence>::new());
    }
}
