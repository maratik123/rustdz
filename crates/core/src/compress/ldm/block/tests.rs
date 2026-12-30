use crate::common::RepHistory;
use crate::compress::block::{BlockPipelineCtx, FrameShared, build_sequences};
use crate::compress::ldm::generate::{RawSeq, RawSeqStore};
use crate::compress::params::CParams;
use crate::compress::params::MinMatch::MinMatch5;
use crate::compress::sequences::CompressSeq;
use crate::parameters::Strategy;
use crate::workspace::CompressWorkspace;

/// TDD: the MT+LDM wrapper (external-sequence store) must be dispatched for
/// column-based strategies (Greedy/Lazy/Lazy2/BtLazy2), not only Fast/DFast.
/// Before the fix, `build_sequences` ignores the external store for Greedy and
/// falls through to the plain greedy path (store.pos stays 0).
#[test]
fn build_sequences_dispatches_greedy_with_external_seqs() {
    let frame: Vec<u8> = (0..4096usize)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

    // Fabricated external store: one literal/match pair covering bytes 0..40.
    let mut store = RawSeqStore::default();
    store.seq.push(RawSeq {
        offset: 1000,
        lit_length: 8,
        match_length: 32,
    });
    store.capacity = 1;

    let mut shared = FrameShared {
        ldm_rep: RepHistory::new(),
        ..FrameShared::default()
    };

    let mut workspace = CompressWorkspace::new();
    build_sequences(BlockPipelineCtx {
        frame: &frame,
        block_start: 0,
        block_end: frame.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: Some(&mut store),
    })
    .expect("greedy + external seqs must succeed");

    assert!(
        store.pos > 0,
        "external sequence store must be consumed by the LDM wrapper"
    );
    assert_ne!(
        shared.matcher.seqs,
        Vec::<CompressSeq>::new(),
        "LDM wrapper must push the LDM match sequence"
    );
}

// 6.8.8.7d: W17 auto-mode greedy in the LDM wrapper must dispatch the
// row-based compressor and produce output covering the segment.
#[test]
fn ldm_w17_auto_dispatches_row_greedy_and_covers_segment() {
    let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Greedy);

    let mut store = RawSeqStore::default();
    store.seq.push(RawSeq {
        offset: 1000,
        lit_length: 8,
        match_length: 32,
    });
    store.capacity = 1;

    let mut shared = FrameShared {
        ldm_rep: RepHistory::new(),
        ..FrameShared::default()
    };

    let mut workspace = CompressWorkspace::new();
    build_sequences(BlockPipelineCtx {
        frame: &frame,
        block_start: 0,
        block_end: frame.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: Some(&mut store),
    })
    .expect("LDM W17 auto-mode greedy must succeed");

    assert!(store.pos > 0, "external sequence store must be consumed");
    let lit_bytes: usize = shared.matcher.literals_buf.len();
    let match_bytes: usize = shared
        .matcher
        .seqs
        .iter()
        .map(|s| s.match_length as usize)
        .sum();
    assert!(
        lit_bytes + match_bytes >= frame.len() - 8,
        "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
        len = frame.len()
    );
}

// 6.8.8.8d: W17 auto-mode Lazy and Lazy2 in the LDM wrapper must dispatch
// the row-based compressors and produce output covering the segment.
#[test]
fn ldm_w17_auto_dispatches_row_lazy_and_covers_segment() {
    let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy);

    let mut store = RawSeqStore::default();
    store.seq.push(RawSeq {
        offset: 1000,
        lit_length: 8,
        match_length: 32,
    });
    store.capacity = 1;

    let mut shared = FrameShared {
        ldm_rep: RepHistory::new(),
        ..FrameShared::default()
    };

    let mut workspace = CompressWorkspace::new();
    build_sequences(BlockPipelineCtx {
        frame: &frame,
        block_start: 0,
        block_end: frame.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: Some(&mut store),
    })
    .expect("LDM W17 auto-mode Lazy must succeed");

    assert!(store.pos > 0, "external sequence store must be consumed");
    let lit_bytes: usize = shared.matcher.literals_buf.len();
    let match_bytes: usize = shared
        .matcher
        .seqs
        .iter()
        .map(|s| s.match_length as usize)
        .sum();
    assert!(
        lit_bytes + match_bytes >= frame.len() - 8,
        "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
        len = frame.len()
    );
}

#[test]
fn ldm_w17_auto_dispatches_row_lazy2_and_covers_segment() {
    let frame: Vec<u8> = crate::compress::parity_fixtures::fill_deterministic(4096);
    let params = CParams::new(17, 15, 16, 2, MinMatch5, 0, Strategy::Lazy2);

    let mut store = RawSeqStore::default();
    store.seq.push(RawSeq {
        offset: 1000,
        lit_length: 8,
        match_length: 32,
    });
    store.capacity = 1;

    let mut shared = FrameShared {
        ldm_rep: RepHistory::new(),
        ..FrameShared::default()
    };

    let mut workspace = CompressWorkspace::new();
    build_sequences(BlockPipelineCtx {
        frame: &frame,
        block_start: 0,
        block_end: frame.len(),
        params,
        shared: &mut shared,
        workspace: &mut workspace,
        max_block_size: 1 << 17,
        external_seqs: Some(&mut store),
    })
    .expect("LDM W17 auto-mode Lazy2 must succeed");

    assert!(store.pos > 0, "external sequence store must be consumed");
    let lit_bytes: usize = shared.matcher.literals_buf.len();
    let match_bytes: usize = shared
        .matcher
        .seqs
        .iter()
        .map(|s| s.match_length as usize)
        .sum();
    assert!(
        lit_bytes + match_bytes >= frame.len() - 8,
        "row output must cover the segment (lit {lit_bytes} + match {match_bytes} vs {len})",
        len = frame.len()
    );
}
