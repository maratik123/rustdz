//! External-sequence and `SeqStore` round-trip tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]

use std::assert_matches;

use rustdz::Error;
use rustdz::compress::{CParams, ParamOverrides, params_for_level_and_size};
use zstd_c_compat::{
    BlockSummary, ExternalCompressParams, ExternalSequence, RepHistory, SeqStore, SequenceFlags,
    compress_sequences, compress_sequences_and_literals, convert_block_sequences,
    get1_block_summary,
};

fn ext(offset: u32, lit_length: u32, match_length: u32) -> ExternalSequence {
    ExternalSequence {
        offset,
        lit_length,
        match_length,
        rep: 0,
    }
}

fn params_for(src_len: usize) -> CParams {
    params_for_level_and_size(3, src_len as u64, None, None, 0, ParamOverrides::default()).unwrap()
}

fn external_params(params: CParams) -> ExternalCompressParams {
    ExternalCompressParams {
        params,
        block_size_max: 0,
        sequence_flags: SequenceFlags {
            explicit_delimiters: true,
            validate_sequences: false,
            repcode_resolution: false,
        },
        dict_size: 0,
        checksum: false,
    }
}

#[test]
fn compress_sequences_round_trip() {
    let pattern = b"abcdefgh";
    let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
    let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
    let frame = compress_sequences(&seqs, &src, external_params(params_for(src.len()))).unwrap();
    assert_eq!(rustdz::bulk::decompress(&frame, src.len()).unwrap(), src);
}

#[test]
fn compress_sequences_and_literals_round_trip() {
    let pattern = b"abcdefgh";
    let src: Vec<u8> = pattern.iter().copied().cycle().take(160).collect();
    let literals: Vec<u8> = src[..8].to_vec();
    let seqs = vec![ext(8, 8, 152), ext(0, 0, 0)];
    let frame = compress_sequences_and_literals(
        &seqs,
        &literals,
        src.len(),
        external_params(params_for(src.len())),
    )
    .unwrap();
    assert_eq!(rustdz::bulk::decompress(&frame, src.len()).unwrap(), src);
}

#[test]
fn get1_block_summary_terminator_cases() {
    let summary = get1_block_summary(&[ext(2, 2, 5), ext(0, 3, 0), ext(1, 9, 9)]).unwrap();
    assert_eq!(
        summary,
        BlockSummary {
            nb_sequences: 2,
            block_size: 10,
            lit_size: 5,
        }
    );
    let first = get1_block_summary(&[ext(0, 4, 0)]).unwrap();
    assert_eq!(
        first,
        BlockSummary {
            nb_sequences: 1,
            block_size: 4,
            lit_size: 4,
        }
    );
    assert_matches!(
        get1_block_summary(&[ext(1, 1, 3), ext(1, 1, 3)]),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string() == "invalid argument: external sequences invalid: no block delimiter"
    );
    assert_matches!(
        get1_block_summary(&[ext(1, 1, 3), ext(5, 1, 0)]),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string()
                == "invalid argument: external sequences invalid: delimiter offset must be 0"
    );
}

#[test]
fn convert_block_sequences_rebuilds_rep_history() {
    let mut store = SeqStore::new();
    let seqs = vec![
        ext(10, 1, 3),
        ext(20, 1, 3),
        ext(30, 1, 3),
        ext(40, 1, 3),
        ext(0, 0, 0),
    ];
    let next_rep =
        convert_block_sequences(&mut store, &seqs, RepHistory::new(), false, 1024).unwrap();
    assert_eq!(store.nb_seq(), 4);
    assert_eq!(store.sequences[0].off_base, 13);
    assert_eq!(next_rep, RepHistory { arr: [40, 30, 20] });
    assert_matches!(
        convert_block_sequences(&mut store, &[ext(1, 1, 3), ext(1, 1, 3)], RepHistory::new(), false, 1024),
        Err(e) if matches!(e, Error::InvalidArgument(_))
            && e.to_string()
                == "invalid argument: external sequences invalid: last sequence is not a block delimiter"
    );
}
