//! Typed-buffer workspace architecture for zero-allocation work.
//!
//! This module is crate-internal (not re-exported yet). Buffers are owned by
//! the workspace and reused across calls; `clear()` retains capacities so
//! subsequent frames do not reallocate. No unsafe code.

use crate::compress::fse::CTable;
use crate::compress::ldm::RawSeqStore;
use crate::compress::sequences::{CompressSeq, SeqStore};
use crate::compress::strategy::btopt_price::Match;
use crate::compress::strategy::btopt_price::Stretch;
use crate::decompress::literals::Sequence;

/// Entropy-coding scratch: FSE tables, Huffman buffers, bitstream.
#[derive(Debug, Default)]
pub struct EntropyScratch {
    pub(crate) fse_normalized: Vec<i16>,
    pub(crate) fse_cumul: Vec<u16>,
    pub(crate) fse_cumul_copy: Vec<u16>,
    pub(crate) fse_table_symbol: Vec<u8>,
    /// Table built during header emission (reused across probe iterations).
    pub(crate) fse_ct: CTable,
    pub(crate) huf_header_buf: Vec<u8>,
    pub(crate) huf_stream_buf: Vec<u8>,
    /// Intermediate stream buffer for the 4-stream Huffman jump table.
    pub(crate) huf_stream_temp: Vec<u8>,
    pub(crate) bitstream_buf: Vec<u8>,
}

/// Sequence store and header scratch.
#[derive(Debug, Default)]
pub struct SequenceScratch {
    pub(crate) seq_store: SeqStore,
}

/// Match-finder scratch: hash tables, matches, raw sequences, splits.
#[derive(Debug, Default)]
pub struct MatchFinderScratch {
    /// Greedy/Lazy/Lazy2/BtLazy2 table pair (one strategy runs per frame).
    pub(crate) hash_table: Vec<u32>,
    pub(crate) chain_table: Vec<u32>,
    /// Row matchfinder tag table (persisted per job; allocated zeroed only on first use).
    pub(crate) tag_table: Vec<u8>,
    /// Row matchfinder 8-entry hash cache (persisted per job).
    pub(crate) hash_cache: [u32; 8],
    /// Row `dictMatchState` hash/tag tables (attachDict only; salt 0).
    pub(crate) row_dict_hash: Vec<u32>,
    pub(crate) row_dict_tag: Vec<u8>,
    /// Chain `dictMatchState` hash/chain tables (attachDict only).
    pub(crate) dict_hash: Vec<u32>,
    pub(crate) dict_chain: Vec<u32>,
    /// Fast-matchfinder history table.
    pub(crate) hash_fast: Vec<u32>,
    /// `DoubleFast` history tables.
    pub(crate) hash_long: Vec<u32>,
    pub(crate) hash_small: Vec<u32>,
    /// `DoubleFast` dict tables (attachDict only).
    pub(crate) dict_long: Vec<u32>,
    pub(crate) dict_small: Vec<u32>,
    /// Output literal bytes (strategies write here).
    pub(crate) literals_buf: Vec<u8>,
    /// Output sequences (strategies write here).
    pub(crate) seqs: Vec<CompressSeq>,
    /// btopt forward-pass match candidate list.
    pub(crate) matches: Vec<Match>,
    pub(crate) raw_seq_store: RawSeqStore,
    /// btopt price table stretches (`OPT_SIZE`).
    pub(crate) stretches: Vec<Stretch>,
    pub(crate) literal_offsets: Vec<usize>,
    pub(crate) splits: Vec<usize>,
}

impl MatchFinderScratch {
    /// Clears the per-block output buffers while retaining capacity and the
    /// persistent hash tables (which persist across blocks within a frame).
    pub(crate) fn clear_outputs(&mut self) {
        self.literals_buf.clear();
        self.seqs.clear();
        self.matches.clear();
        self.raw_seq_store.clear_keep_capacity();
        self.stretches.clear();
        self.literal_offsets.clear();
        self.splits.clear();
    }
}

/// Block assembly scratch.
#[derive(Debug, Default)]
pub struct BlockScratch {
    pub(crate) block_body: Vec<u8>,
    pub(crate) probe_body: Vec<u8>,
    /// Repaired sequence list for a split partition (repcodes resolved twice).
    pub(crate) repaired_seqs: Vec<CompressSeq>,
}

/// Create-and-reuse compress workspace.
#[derive(Debug, Default)]
pub struct CompressWorkspace {
    pub(crate) entropy: EntropyScratch,
    pub(crate) sequences: SequenceScratch,
    pub(crate) block: BlockScratch,
    /// CCtx-level row hash salt (`matchState.hashSalt`). Persisted across
    /// frames on a reused workspace, mirroring the C `CCtx` object: each
    /// frame/job begin advances it from the previous salt and the
    /// accumulated entropy. `clear()` deliberately does not reset it.
    pub(crate) row_hash_salt: u64,
    /// CCtx-level accumulated row hash-salt entropy (`hashSaltEntropy`).
    /// Persisted across frames; MT jobs seed it from the MT salt pool.
    pub(crate) row_hash_salt_entropy: u32,
}

impl CompressWorkspace {
    pub(crate) const fn new() -> Self {
        Self {
            entropy: EntropyScratch {
                fse_normalized: Vec::new(),
                fse_cumul: Vec::new(),
                fse_cumul_copy: Vec::new(),
                fse_table_symbol: Vec::new(),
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
            },
            block: BlockScratch {
                block_body: Vec::new(),
                probe_body: Vec::new(),
                repaired_seqs: Vec::new(),
            },
            row_hash_salt: 0,
            row_hash_salt_entropy: 0,
        }
    }

    /// Sum of `Vec::capacity()` over all buffers in this workspace.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.entropy.fse_normalized.capacity()
            + self.entropy.fse_cumul.capacity()
            + self.entropy.fse_cumul_copy.capacity()
            + self.entropy.fse_table_symbol.capacity()
            + self.entropy.fse_ct.state_table.capacity()
            + self.entropy.fse_ct.symbols.capacity()
            + self.entropy.huf_header_buf.capacity()
            + self.entropy.huf_stream_buf.capacity()
            + self.entropy.huf_stream_temp.capacity()
            + self.entropy.bitstream_buf.capacity()
            + self.sequences.seq_store.sequences.capacity()
            + self.sequences.seq_store.ll_code.capacity()
            + self.sequences.seq_store.of_code.capacity()
            + self.sequences.seq_store.ml_code.capacity()
            + self.block.block_body.capacity()
            + self.block.probe_body.capacity()
            + self.block.repaired_seqs.capacity()
    }

    /// Clears all per-job output buffers while retaining capacity. Safe to call
    /// before each frame/job dispatch. The persistent matcher tables live in
    /// `FrameShared` (not in the workspace), so reusing this workspace across
    /// jobs does not leak stale matcher state into a fresh job.
    pub(crate) fn clear(&mut self) {
        self.entropy.fse_normalized.clear();
        self.entropy.fse_cumul.clear();
        self.entropy.fse_cumul_copy.clear();
        self.entropy.fse_table_symbol.clear();
        self.entropy.fse_ct.table_log = 0;
        self.entropy.fse_ct.max_symbol_value = 0;
        self.entropy.fse_ct.state_table.clear();
        self.entropy.fse_ct.symbols.clear();
        self.entropy.huf_header_buf.clear();
        self.entropy.huf_stream_buf.clear();
        self.entropy.huf_stream_temp.clear();
        self.entropy.bitstream_buf.clear();
        self.sequences.seq_store.clear_keep_capacity();
        self.block.block_body.clear();
        self.block.probe_body.clear();
        self.block.repaired_seqs.clear();
    }
}

/// Decompress-side workspace: reusable scratch buffers for one frame decode.
#[derive(Debug, Default)]
pub struct DecompressWorkspace {
    /// FSE normalized-counter table (`parse_ncount_body` out-param).
    pub(crate) fse_normalized: Vec<i16>,
    /// Huffman tree weights from the last compressed block (reused by treeless blocks).
    pub(crate) huf_weights: Vec<u8>,
    /// Decoded literals of the current block.
    pub(crate) literals_buf: Vec<u8>,
    /// Decoded sequences of the current block.
    pub(crate) sequences: Vec<Sequence>,
    /// Small byte scratch (e.g. partial match copies).
    pub(crate) scratch_u8: Vec<u8>,
    /// Reference window (dictionary prefix plus decoded output) for one frame.
    pub(crate) window: Vec<u8>,
}

impl DecompressWorkspace {
    pub(crate) const fn new() -> Self {
        Self {
            fse_normalized: Vec::new(),
            huf_weights: Vec::new(),
            literals_buf: Vec::new(),
            sequences: Vec::new(),
            scratch_u8: Vec::new(),
            window: Vec::new(),
        }
    }

    /// Sum of `Vec::capacity()` over all buffers in this workspace.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.fse_normalized.capacity()
            + self.huf_weights.capacity()
            + self.literals_buf.capacity()
            + self.sequences.capacity()
            + self.scratch_u8.capacity()
            + self.window.capacity()
    }

    pub(crate) fn clear(&mut self) {
        self.fse_normalized.clear();
        self.huf_weights.clear();
        self.literals_buf.clear();
        self.sequences.clear();
        self.scratch_u8.clear();
        self.window.clear();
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
        assert_eq!(ws.sequences.seq_store.sequences, Vec::<CompressSeq>::new());
        assert_eq!(ws.block.repaired_seqs, Vec::<CompressSeq>::new());

        ws.entropy.fse_normalized.push(1);
        ws.entropy.fse_normalized.reserve(64);
        ws.sequences
            .seq_store
            .sequences
            .push(CompressSeq::plain(1, 1, 3).unwrap());

        let cap = ws.entropy.fse_normalized.capacity();
        ws.entropy.fse_normalized.clear();
        ws.sequences.seq_store.clear_keep_capacity();
        assert_eq!(ws.entropy.fse_normalized, Vec::<i16>::new());
        assert_eq!(ws.entropy.fse_normalized.capacity(), cap);
        assert_eq!(ws.sequences.seq_store.sequences, Vec::<CompressSeq>::new());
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

    #[test]
    fn decompress_workspace_window_clear_keeps_capacity() {
        let mut ws = DecompressWorkspace::new();
        ws.window.extend_from_slice(b"previous frame");
        ws.window.reserve(32);
        let cap = ws.window.capacity();
        ws.clear();
        assert_eq!(ws.window, Vec::<u8>::new());
        assert_eq!(ws.window.capacity(), cap);
    }
}
