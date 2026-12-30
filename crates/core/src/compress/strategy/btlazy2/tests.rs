use crate::common::RepHistory;
use crate::test_util::{
    ColumnStrategy, assert_expected_literals, assert_literal_coverage, assert_seqs_match,
    assert_stored_literals, parse_fixture, run_column_segment,
};

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/data/btlazy2/btlazy2-w17.txt"
));

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn btlazy2_matches_c_reference_fixture() {
    let data = crate::compress::parity_fixtures::fill_deterministic(131_072);

    let parsed = parse_fixture(FIXTURE);

    let mut rep = RepHistory::new();
    let mut next_to_update = 0usize;
    let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        &data,
        0,
        data.len(),
        0,
        &mut rep,
        &mut next_to_update,
    );

    assert_seqs_match(&sequences, &parsed.expected_seqs);

    assert_expected_literals(&literals, &parsed.litbytes, &parsed.lastlitbytes);
    assert_stored_literals(&sequences, &parsed.litbytes);
}

#[test]
fn btlazy2_tiny_block_returns_literals_only() {
    let data = b"abcdefghij";
    let mut rep = RepHistory::new();
    let mut next_to_update = 0usize;
    let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        data,
        0,
        data.len(),
        0,
        &mut rep,
        &mut next_to_update,
    );
    assert_eq!(literals, data, "tiny block → all literals");
    assert_eq!(sequences, []);
}

/// TDD (6.8.8.5): the LDM btlazy2 path must seed the DUBT tables for the
/// prefix region before the first search (mirrors C
/// `ZSTD_loadDictionaryContent`'s btlazy2 chain path), so chunk positions can
/// match into the prefix. Verified by the tables holding a prefix-position
/// entry after the call.
#[test]
fn btlazy2_prefix_seeding_fills_tables_for_prefix() {
    let frame = crate::compress::parity_fixtures::fill_deterministic(128 + 200);
    let prefix_len = 128usize;
    let mut rep = RepHistory::zero();
    let mut next_to_update = prefix_len;
    let (_literals, _sequences, hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        &frame,
        prefix_len,
        frame.len(),
        prefix_len,
        &mut rep,
        &mut next_to_update,
    );
    let has_prefix_entry = hash_table
        .iter()
        .any(|&v| v > 0 && (v as usize) < prefix_len);
    assert!(
        has_prefix_entry,
        "prefix positions must be inserted into the tables (C loadDictionaryContent semantics)"
    );
}

/// TDD (6.8.8.5): literals + match bytes cover the segment exactly — the
/// same accounting the LDM wrapper uses for its trailing literal run
/// (`appended - internal_literal_sum`).
#[test]
fn btlazy2_literal_accounting_covers_segment() {
    let data = crate::compress::parity_fixtures::fill_deterministic(131_072);
    let mut rep = RepHistory::new();
    let mut next_to_update = 0usize;
    let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        &data,
        0,
        data.len(),
        0,
        &mut rep,
        &mut next_to_update,
    );
    assert_literal_coverage(&literals, &sequences, data.len());
}

/// TDD (6.8.8.5): C keys the ip start off `dictAndPrefixLength == 0` — only
/// the FIRST segment of a job skips one byte. For later segments
/// (start > `prefix_len`) ip must start at `start`, not `start + 1`.
/// Verified by literal accounting covering exactly the segment.
#[test]
fn btlazy2_ip_start_not_skipped_for_later_segment() {
    let data = crate::compress::parity_fixtures::fill_deterministic(4096);
    let prefix_len = 128usize;
    let mut rep = RepHistory::new();
    let mut next_to_update = prefix_len;
    let (literals, sequences, _hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        &data,
        prefix_len,
        data.len(),
        prefix_len,
        &mut rep,
        &mut next_to_update,
    );
    assert_literal_coverage(&literals, &sequences, data.len() - prefix_len);
}

/// TDD (6.8.8.5): C's init clamp (noDict) saves the pre-clamp rep offsets
/// that fall outside the window, then nulls them; on write-back, when the
/// saved offset-1 became valid, the rotation swaps saved offsets. If the
/// clamped offset never became valid, the saved value must be written back
/// (not zeroed).
#[test]
fn btlazy2_init_clamp_saves_offsets() {
    let data = crate::compress::parity_fixtures::fill_deterministic(64);
    let mut rep = RepHistory {
        arr: [10000, 10000, 8],
    };
    let mut next_to_update = 0usize;
    let (_literals, _sequences, _hash_table, _chain_table) = run_column_segment(
        ColumnStrategy::BtLazy2,
        &data,
        0,
        data.len(),
        0,
        &mut rep,
        &mut next_to_update,
    );
    assert_eq!(
        rep.arr[0], 10000,
        "clamped offset_1 must be saved and written back"
    );
    assert_eq!(
        rep.arr[1], 10000,
        "clamped offset_2 must be saved and written back"
    );
}
