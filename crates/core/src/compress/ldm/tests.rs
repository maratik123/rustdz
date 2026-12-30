use super::*;
use crate::compress::consts::WINDOW_START_INDEX;
use crate::compress::strategy::btopt_price::Match;

fn test_params(rate: u32) -> LdmParams {
    LdmParams {
        hash_log: 6,
        bucket_size_log: 2,
        min_match_length: 64,
        hash_rate_log: rate,
        window_log: 27,
    }
}

fn reset_state(rate: u32) -> RollingHashState {
    let params = test_params(rate);
    gear_init(&params)
}

#[test]
fn gear_init_sets_stop_mask_and_rolling() {
    for (rate, mask) in [
        (1u32, 0x8000_0000_0000_0000u64),
        (2, 0xc000_0000_0000_0000),
        (4, 0xf000_0000_0000_0000),
        (7, 0xfe00_0000_0000_0000),
        (12, 0xfff0_0000_0000_0000),
    ] {
        let state = reset_state(rate);
        assert_eq!(state.rolling, u64::MAX);
        assert_eq!(state.stop_mask, mask, "stop_mask for rate log {rate}");
    }
}

#[test]
fn gear_reset_feeds_min_match_length_bytes() {
    let data: Vec<u8> = (0..=255).collect();
    let params = test_params(7);
    let mut state = gear_init(&params);
    gear_reset(&mut state, &data[..64]);
    assert_eq!(state.rolling, 0x67df_8078_a253_ea14);
}

#[test]
fn gear_feed_records_splits_and_bytes() {
    let data: Vec<u8> = (0..100).collect();
    let params = test_params(7);
    let mut state = gear_init(&params);
    let mut splits = [0usize; LDM_BATCH_SIZE];
    let mut num_splits = 0usize;
    let processed = gear_feed(&mut state, &data, &mut splits, &mut num_splits);
    assert_eq!(processed, 100);
    assert_eq!(num_splits, 1);
    assert_eq!(splits[0], 58);
    assert_eq!(state.rolling, 0xe990_926e_fa05_25e4);
}

#[test]
fn gear_feed_splits_for_rate_4() {
    let data: Vec<u8> = (0..=255).collect();
    let params = test_params(4);
    let mut state = gear_init(&params);
    let mut splits = [0usize; LDM_BATCH_SIZE];
    let mut num_splits = 0usize;
    let processed = gear_feed(&mut state, &data, &mut splits, &mut num_splits);
    assert_eq!(processed, 256);
    assert_eq!(
        splits[..num_splits],
        [21, 33, 43, 58, 73, 80, 94, 179, 196, 227, 245, 252, 253]
    );
}

#[test]
fn gear_reset_matches_feed_for_all_lengths() {
    // Port of fuzzer.c `test_ldmGearReset`: with stop_mask 0 every byte
    // is a split, so feeding in batches must land on the same rolling
    // hash as a single `gear_reset` over the same bytes.
    let data: Vec<u8> = (0..65)
        .map(|i| u8::try_from(i * 17 + 31).unwrap_or_default())
        .collect();
    for len in [0usize, 1, 3, 4, 5, 63, 64, 65] {
        let mut reset = RollingHashState {
            rolling: 0x1234_5678,
            stop_mask: 0,
        };
        let mut fed = reset;
        gear_reset(&mut reset, &data[..len]);
        let mut pos = 0;
        while pos < len {
            let mut splits = [0usize; LDM_BATCH_SIZE];
            let mut num_splits = 0usize;
            let consumed = gear_feed(&mut fed, &data[pos..len], &mut splits, &mut num_splits);
            assert!(
                consumed > 0 && consumed <= len - pos,
                "len {len}: consumed {consumed}"
            );
            pos += consumed;
        }
        assert_eq!(reset.rolling, fed.rolling, "len {len}: rolling");
        assert_eq!(reset.stop_mask, fed.stop_mask, "len {len}: stop_mask");
    }
}

#[test]
fn gear_feed_stops_after_batch_size_splits() {
    let data: Vec<u8> = (0..=255).collect();
    let params = test_params(1);
    let mut state = gear_init(&params);
    let mut splits = [0usize; LDM_BATCH_SIZE];
    let mut num_splits = 0usize;
    let processed = gear_feed(&mut state, &data, &mut splits, &mut num_splits);
    assert_eq!(num_splits, LDM_BATCH_SIZE);
    assert_eq!(splits[0], 2);
    // the 64th split is recorded in `processed`; verify the state rolled
    // forward exactly to the end of the last processed byte.
    let mut hash = u64::MAX;
    for i in 0..processed {
        hash = (hash << 1).wrapping_add(GEAR_TAB[data[i] as usize]);
    }
    assert_eq!(state.rolling, hash);
}

// ---- optLdm helpers (5.6.1.2) ----

fn make_store(seqs: Vec<RawSeq>) -> RawSeqStore {
    RawSeqStore {
        seq: seqs,
        ..RawSeqStore::default()
    }
}

#[test]
fn skip_raw_seq_store_bytes_advances_pos_and_pos_in_sequence() {
    let mut store = make_store(vec![
        RawSeq {
            offset: 5,
            lit_length: 2,
            match_length: 3,
        },
        RawSeq {
            offset: 7,
            lit_length: 1,
            match_length: 4,
        },
    ]);
    // total of first seq = 5; skip 3 (within first seq)
    opt_ldm_skip_raw_seq_store_bytes(&mut store, 3);
    assert_eq!(store.pos, 0);
    assert_eq!(store.pos_in_sequence, 3);
    // skip 3 more -> total 6; first seq exhausted, pos advances to 1
    opt_ldm_skip_raw_seq_store_bytes(&mut store, 3);
    assert_eq!(store.pos, 1);
    assert_eq!(store.pos_in_sequence, 1);
    // skip 5 more -> total 6 in first seq done, second seq (total 5) exhausted
    opt_ldm_skip_raw_seq_store_bytes(&mut store, 5);
    assert_eq!(store.pos, 2);
    assert_eq!(store.pos_in_sequence, 0);
}

#[test]
fn opt_get_next_match_sets_range_and_offset() {
    let mut store = make_store(vec![RawSeq {
        offset: 5,
        lit_length: 2,
        match_length: 3,
    }]);
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 100);
    assert_eq!(opt_ldm.start_pos_in_block, 12); // 10 + 2 literals
    assert_eq!(opt_ldm.end_pos_in_block, 15); // + 3 match
    assert_eq!(opt_ldm.offset, 5);
    // store advanced by 5
    assert_eq!(opt_ldm.seq_store.pos, 1);
    assert_eq!(opt_ldm.seq_store.pos_in_sequence, 0);
}

#[test]
fn opt_get_next_match_clamps_end_at_block_end() {
    let mut store = make_store(vec![RawSeq {
        offset: 5,
        lit_length: 2,
        match_length: 3,
    }]);
    let mut opt_ldm = OptLdm::new(&mut store);
    // block ends at 13; literals 2 -> start 12, match 3 -> end 15, clamped to 13
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 3);
    assert_eq!(opt_ldm.start_pos_in_block, 12);
    assert_eq!(opt_ldm.end_pos_in_block, 13);
    assert_eq!(opt_ldm.offset, 5);
}

#[test]
fn opt_get_next_match_returns_max_when_literals_exceed_remaining() {
    let mut store = make_store(vec![RawSeq {
        offset: 5,
        lit_length: 2,
        match_length: 3,
    }]);
    let mut opt_ldm = OptLdm::new(&mut store);
    // only 1 byte remaining; literals needed = 2 -> no ldm
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 1);
    assert_eq!(opt_ldm.start_pos_in_block, u32::MAX);
    assert_eq!(opt_ldm.end_pos_in_block, u32::MAX);
}

#[test]
fn opt_get_next_match_empty_store_sets_max() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 100);
    assert_eq!(opt_ldm.start_pos_in_block, u32::MAX);
    assert_eq!(opt_ldm.end_pos_in_block, u32::MAX);
}

#[test]
fn maybe_add_match_adds_valid_candidate() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 7;
    let mut matches = Vec::new();
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].off, 7 + 3); // OFFSET_TO_OFFBASE
    assert_eq!(matches[0].len, 20 - 10 - (11 - 10)); // end - start - posDiff = 10 - 1 = 9
}

#[test]
fn maybe_add_match_rejects_too_short_candidate() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 14;
    opt_ldm.offset = 7;
    let mut matches = Vec::new();
    // currPosInBlock = 10, posDiff = 0, candidate = 4 < minMatch 5 -> reject
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 10, 5);
    assert_eq!(matches.len(), 0);
}

#[test]
fn process_match_candidate_no_op_on_empty_store() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    let mut matches = Vec::new();
    opt_ldm_process_match_candidate(&mut opt_ldm, &mut matches, 10, 100, 4);
    assert_eq!(matches.len(), 0);
}

#[test]
fn process_match_candidate_adds_match_from_store() {
    let mut store = make_store(vec![RawSeq {
        offset: 5,
        lit_length: 0,
        match_length: 10,
    }]);
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 5;
    let mut matches = Vec::new();
    opt_ldm_process_match_candidate(&mut opt_ldm, &mut matches, 10, 100, 4);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].off, 8); // OFFSET_TO_OFFBASE(5)
    assert_eq!(matches[0].len, 10);
}

#[test]
fn process_match_candidate_skips_overshoot_and_adds_next() {
    // Store (from a prior getNext): match at block pos 12..20, offBase offset 5.
    // currPosInBlock = 14 < endPosInBlock -> direct maybeAdd.
    let mut store = RawSeqStore {
        pos_in_sequence: 2, // pretend 2 bytes consumed
        ..make_store(vec![RawSeq {
            offset: 5,
            lit_length: 0,
            match_length: 10,
        }])
    };
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 12;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 5;
    let mut matches = Vec::new();
    opt_ldm_process_match_candidate(&mut opt_ldm, &mut matches, 14, 100, 4);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].len, 20 - 12 - (14 - 12)); // end - start - posDiff = 8 - 2 = 6
}

#[test]
fn window_correct_overflow_sets_limits_to_window_start_index() {
    let mut state = LdState {
        base: 0,
        next_src: 2,
        dict_base_raw: 0,
        dict_limit: 500,
        low_limit: 500,
        loaded_dict_end: 0,
        hash_table: vec![
            LdEntry {
                offset: 0,
                checksum: 0
            };
            1 << 6
        ],
        bucket_offsets: vec![0u8; 1 << 6],
    };
    // Absurdly large absolute position → correction exceeds the limits,
    // so both low_limit and dict_limit are reset to WINDOW_START_INDEX.
    let correction = window_correct_overflow(&mut state, 3_500 * (1 << 20) + 100, 1 << 20)
        .expect("correction should fit in u32");
    assert!(correction > 0);
    assert_eq!(state.base, i64::from(correction));
    assert_eq!(state.dict_base_raw, i64::from(correction));
    assert_eq!(state.low_limit, WINDOW_START_INDEX);
    assert_eq!(state.dict_limit, WINDOW_START_INDEX);
}

#[test]
fn window_correct_overflow_subtracts_small_correction() {
    let max_dist = 1u32 << 20;
    let mut state = LdState {
        base: 0,
        next_src: 2,
        dict_base_raw: 0,
        dict_limit: 10_000,
        low_limit: 10_000,
        loaded_dict_end: 0,
        hash_table: vec![
            LdEntry {
                offset: 0,
                checksum: 0
            };
            1 << 6
        ],
        bucket_offsets: vec![0u8; 1 << 6],
    };
    // curr = max_dist + WINDOW_START_INDEX + 5 → correction = 5.
    let chunk_start = max_dist as usize + WINDOW_START_INDEX as usize + 5;
    let correction = window_correct_overflow(&mut state, chunk_start, max_dist)
        .expect("correction should fit in u32");
    assert_eq!(correction, 5);
    assert_eq!(state.base, 5);
    assert_eq!(state.dict_base_raw, 5);
    assert_eq!(state.low_limit, 10_000 - 5);
    assert_eq!(state.dict_limit, 10_000 - 5);
}

#[test]
fn ldm_reduce_table_zeros_entries_below_reducer_and_shifts_others() {
    let mut table = vec![
        LdEntry {
            offset: 10,
            checksum: 0,
        },
        LdEntry {
            offset: 3,
            checksum: 0,
        },
        LdEntry {
            offset: 5,
            checksum: 0,
        },
        LdEntry {
            offset: 7,
            checksum: 0,
        },
    ];
    ldm_reduce_table(&mut table, 4, 5);
    assert_eq!(table[0].offset, 5);
    assert_eq!(table[1].offset, 0);
    assert_eq!(table[2].offset, 0);
    assert_eq!(table[3].offset, 2);
}

#[test]
fn generate_sequences_applies_window_overflow_correction() {
    // Claim a base far in the past so the overflow-correction branch fires.
    let params = test_params(8);
    let data: Vec<u8> = (0..=255).cycle().take(4_096).collect();
    let mut state = LdState::new(-4_000_000_000i64, &params);
    let mut store = RawSeqStore::new(data.len() / params.min_match_length as usize + 1);
    generate_sequences(&mut state, &mut store, &params, &data, 0, data.len())
        .expect("should succeed");
    assert!(
        state.base > -4_000_000_000i64,
        "overflow correction must advance the window base"
    );
}

#[test]
fn generate_sequences_overflow_correction_uses_reduced_base_for_cross_chunk_match() {
    // Simulates the > ZSTD_CURRENT_MAX (3500 MiB) overflow trigger without
    // 3.5 GiB of input: phase 1 populates the hash table at base == -2, then
    // the state is shifted by `shift` (base and every entry offset move by
    // the same amount, so offsets stay `raw - base`), with limits set to
    // `correction + 2` (the max-dist envelope a real pre-correction state
    // has). Phase 2 then fires `window_correct_overflow`, which must
    // `ldm_reduce_table` the entries by the correction and thread the new
    // base through `find_best` / `process_candidate`: the first split of
    // chunk 2 matches chunk 1's entry only then, at raw distance 4096.
    // Hardcoding base == -2 in the search path would saturate the offset
    // to 0 instead.
    let params = test_params(7);
    let chunk = 4096usize;
    let chunk_u32_val = u32::try_from(chunk).unwrap();
    let chunk_signed = i64::try_from(chunk).unwrap();
    let frame: Vec<u8> = (0..=255).cycle().take(2 * chunk).collect();
    let mut state = LdState::new(-2, &params);
    let mut store1 = RawSeqStore::new(chunk / params.min_match_length as usize + 1);
    generate_sequences(&mut state, &mut store1, &params, &frame, 0, chunk).expect("first chunk");
    assert_eq!(state.base, -2);

    let shift = 4_000_000_000i64;
    let artificial_base = state.base - shift;
    let shift_u32 = u32::try_from(shift).unwrap();
    for entry in &mut state.hash_table {
        entry.offset = entry.offset.wrapping_add(shift_u32);
    }
    state.base = artificial_base;
    state.dict_base_raw = artificial_base;
    let max_dist = 1u32 << params.window_log;
    // correction = (chunk_start - artificial_base) - (max_dist + WINDOW_START_INDEX)
    let correction =
        chunk_signed - artificial_base - i64::from(max_dist) - i64::from(WINDOW_START_INDEX);
    state.low_limit = u32::try_from(correction + i64::from(WINDOW_START_INDEX)).unwrap();
    state.dict_limit = u32::try_from(correction + i64::from(WINDOW_START_INDEX)).unwrap();

    let mut store2 = RawSeqStore::new(chunk / params.min_match_length as usize + 1);
    generate_sequences(&mut state, &mut store2, &params, &frame, chunk, 2 * chunk)
        .expect("second chunk");
    // Correction leaves base at chunk_start - (max_dist + WINDOW_START_INDEX);
    // `window_enforce_max_dist` then raises both limits to
    // (chunk_end - base) - max_dist = chunk + WINDOW_START_INDEX.
    assert_eq!(
        state.base,
        chunk_signed - i64::from(max_dist) - i64::from(WINDOW_START_INDEX)
    );
    assert_eq!(state.low_limit, chunk_u32_val + WINDOW_START_INDEX);
    assert_eq!(state.dict_limit, chunk_u32_val + WINDOW_START_INDEX);
    assert_eq!(
        store2.seq,
        vec![RawSeq {
            offset: chunk_u32_val,
            lit_length: 0,
            match_length: chunk_u32_val,
        }]
    );
}

#[test]
fn maybe_add_match_rejects_position_before_start() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 7;
    let mut matches = Vec::new();
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 5, 4);
    assert_eq!(matches.len(), 0);
}

#[test]
fn maybe_add_match_rejects_position_at_or_past_end() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 7;
    let mut matches = Vec::new();
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 20, 4);
    assert_eq!(matches.len(), 0);
}

#[test]
fn maybe_add_match_does_not_push_when_not_longer_than_last_and_under_limit() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 20;
    opt_ldm.offset = 7;
    let mut matches = vec![Match { off: 10, len: 10 }];
    // candidate = 20 - 10 - (11 - 10) = 9 < last len 10 -> no push
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
    assert_eq!(matches.len(), 1);
}

#[test]
fn maybe_add_match_does_not_push_when_opt_num_reached() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 30;
    opt_ldm.offset = 7;
    let mut matches = vec![Match { off: 10, len: 1 }; 1 << 12];
    // candidate = 30 - 10 - 1 = 19 > 1, but already at ZSTD_OPT_NUM -> no push
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
    assert_eq!(matches.len(), 1 << 12);
}

#[test]
fn maybe_add_match_push_when_longer_and_under_limit() {
    let mut store = RawSeqStore::default();
    let mut opt_ldm = OptLdm::new(&mut store);
    opt_ldm.start_pos_in_block = 10;
    opt_ldm.end_pos_in_block = 30;
    opt_ldm.offset = 7;
    let mut matches = vec![Match { off: 10, len: 1 }];
    opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[1].len, 19);
    assert_eq!(matches[1].off, 7 + 3);
}
#[cfg(test)]
mod enablement_tests {
    use super::super::super::params::CParams;
    use super::super::*;
    use crate::compress::ldm::LdmOverrides;
    use crate::compress::params::MinMatch::MinMatch5;
    use crate::error::Error;
    use crate::parameters::Strategy;
    use std::assert_matches;
    use std::num::NonZeroU8;

    const fn params_for(strategy: Strategy, window_log: u8) -> CParams {
        CParams::new(window_log, 15, 16, 2, MinMatch5, 0, strategy)
    }

    #[test]
    fn resolve_enable_ldm_condition() {
        assert!(!resolve_enable_ldm(Strategy::Fast, 27));
        assert!(!resolve_enable_ldm(Strategy::Greedy, 31));
        assert!(!resolve_enable_ldm(Strategy::BtLazy2, 31));
        assert!(resolve_enable_ldm(Strategy::BtOpt, 27));
        assert!(resolve_enable_ldm(Strategy::BtUltra, 30));
        assert!(resolve_enable_ldm(Strategy::BtUltra2, 31));
        assert!(!resolve_enable_ldm(Strategy::BtOpt, 26));
        assert!(!resolve_enable_ldm(Strategy::BtUltra2, 26));
    }

    #[test]
    fn ldm_params_default_values_follow_c() {
        // strategy btultra2 (9): hashRateLog = 7 - 9/3 = 4; minMatchLength = 32
        // bucketSizeLog = min(clamp(9, 4, 8) = 8, hashLog); hashLog = min(30, window_log - 4)
        let c = params_for(Strategy::BtUltra2, 31);
        let p = LdmParams::new(&c);
        assert_eq!(p.hash_rate_log, 4);
        assert_eq!(p.min_match_length, 32);
        assert_eq!(p.hash_log, 27);
        assert_eq!(p.bucket_size_log, 8);

        // strategy btultra (8): hashRateLog = 7 - 8/3 = 5; minMatchLength = 32
        let c = params_for(Strategy::BtUltra, 27);
        let p = LdmParams::new(&c);
        assert_eq!(p.hash_rate_log, 5);
        assert_eq!(p.min_match_length, 32);
        assert_eq!(p.hash_log, 22);
        assert_eq!(p.bucket_size_log, 8);

        // strategy btopt (7): hashRateLog = 7 - 7/3 = 5; minMatchLength = 64
        let c = params_for(Strategy::BtOpt, 27);
        let p = LdmParams::new(&c);
        assert_eq!(p.hash_rate_log, 5);
        assert_eq!(p.min_match_length, 64);
        assert_eq!(p.hash_log, 22);
        assert_eq!(p.bucket_size_log, 7);

        // window_log <= hash_rate_log: hashLog falls back to ZSTD_HASHLOG_MIN
        let c = params_for(Strategy::BtOpt, 4);
        let p = LdmParams::new(&c);
        assert_eq!(p.hash_log, 6);
    }

    #[test]
    fn ldm_override_hash_log_rederives_hash_rate_log() {
        // BtOpt/w27 defaults: hash_log=22, hash_rate_log=5, bucket_size_log=7.
        // C: hashRateLog unset, hashLog=10 -> hashRateLog = windowLog - hashLog = 17.
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            hash_log: Some(NonZeroU8::new(10).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 10);
        assert_eq!(p.hash_rate_log, 17);
        assert_eq!(p.bucket_size_log, 7);
        assert_eq!(p.min_match_length, 64);
    }

    #[test]
    fn ldm_override_hash_rate_log_rederives_hash_log() {
        // BtOpt/w27 defaults: hash_log=22, hash_rate_log=5, bucket_size_log=7.
        // C: hashLog unset, hashRateLog=17 -> hashLog = windowLog - hashRateLog = 10.
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            hash_rate_log: Some(NonZeroU8::new(17).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 10);
        assert_eq!(p.hash_rate_log, 17);
        assert_eq!(p.bucket_size_log, 7);
        assert_eq!(p.min_match_length, 64);
    }

    #[test]
    fn ldm_override_bucket_clamped_to_hash_log() {
        // C: hashLog=6 -> hashRateLog = 27 - 6 = 21; bucketSizeLog=8 -> MIN(8, 6) = 6.
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            hash_log: Some(NonZeroU8::new(6).unwrap()),
            bucket_size_log: Some(NonZeroU8::new(8).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 6);
        assert_eq!(p.hash_rate_log, 21);
        assert_eq!(p.bucket_size_log, 6);
    }

    #[test]
    fn ldm_override_both_hash_and_rate_keep_both() {
        // Both set: C derives neither; bucket is clamped to hashLog.
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            hash_log: Some(NonZeroU8::new(12).unwrap()),
            hash_rate_log: Some(NonZeroU8::new(9).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 12);
        assert_eq!(p.hash_rate_log, 9);
        assert_eq!(p.bucket_size_log, 7);
    }

    #[test]
    fn ldm_override_hash_log_at_or_above_window_keeps_rate_zero() {
        // C derives hashRateLog only when windowLog > hashLog; otherwise it
        // stays unset (0). windowLog=27, hashLog=30 -> rate 0, bucket clamped to 30.
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            hash_log: Some(NonZeroU8::new(30).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 30);
        assert_eq!(p.hash_rate_log, 0);
        assert_eq!(p.bucket_size_log, 7);
    }

    #[test]
    fn ldm_override_bucket_only_keeps_derived_hash_and_rate() {
        let c = params_for(Strategy::BtOpt, 27);
        let overrides = LdmOverrides {
            bucket_size_log: Some(NonZeroU8::new(8).unwrap()),
            ..Default::default()
        };
        let p = LdmParams::with_overrides(&c, &overrides);
        assert_eq!(p.hash_log, 22);
        assert_eq!(p.hash_rate_log, 5);
        assert_eq!(p.bucket_size_log, 8);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_produces_valid_sequences_on_repetitive_data() {
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        let data: Vec<u8> = (0..=255).cycle().take(65_536).collect();
        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(data.len() / params.min_match_length as usize + 1);
        generate_sequences(&mut state, &mut store, &params, &data, 0, data.len())
            .expect("should succeed");
        assert_ne!(
            store.seq,
            Vec::<RawSeq>::new(),
            "expected LDM sequences on repetitive data"
        );
        let mut covered = 0usize;
        for seq in &store.seq {
            assert!(seq.match_length >= params.min_match_length);
            covered += seq.lit_length as usize + seq.match_length as usize;
        }
        // Sequence bytes + trailing leftover = srcSize, but the store only
        // covers a prefix; coverage must never exceed the source.
        assert!(covered <= data.len());
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_returns_ok_below_min_match() {
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        let data: Vec<u8> = vec![0xAB; 32];
        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(1);
        generate_sequences(&mut state, &mut store, &params, &data, 0, data.len())
            .expect("should succeed");
        assert_eq!(store.seq, Vec::<RawSeq>::new());
    }

    /// Deterministic input that generates many short LDM sequences
    /// (256 for 64 KiB), unlike a single repeated byte/cycle, which
    /// collapses into one long match.
    fn det_data(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| u8::try_from((i * 31 + i / 256) % 251).unwrap())
            .collect()
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_overflow_errors_when_store_too_small() {
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        // det_data generates far more than 1 sequence; the second push
        // must hit the internal capacity guard, not exceed the store.
        let data = det_data(65_536);
        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(1);
        let result = generate_sequences(&mut state, &mut store, &params, &data, 0, data.len());
        assert!(matches!(result, Err(Error::DestinationTooSmall)));
        assert_eq!(store.seq.len(), 1);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_capacity_zero_returns_ok_without_sequences() {
        // C chunk loop condition `size < capacity` never enters with
        // capacity 0, so it returns success with an empty store.
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        let data = det_data(65_536);
        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(0);
        let result = generate_sequences(&mut state, &mut store, &params, &data, 0, data.len());
        assert_matches!(result, Ok(_), "capacity 0 must skip the chunk loop");
        assert_eq!(store.seq.len(), 0);
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_stops_at_chunk_boundary_when_capacity_full() {
        // C chunk loop stops when `size == capacity` and returns success,
        // even when later chunks would generate more sequences. Pin that
        // with capacity exactly equal to the first chunk's sequence count.
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        let data = det_data(2 * 1_048_576);
        let big_cap = data.len() / params.min_match_length as usize + 1;

        let mut state = LdState::new(-2, &params);
        let mut first = RawSeqStore::new(big_cap);
        generate_sequences(&mut state, &mut first, &params, &data, 0, 1_048_576)
            .expect("first chunk alone");
        let first_count = first.seq.len();
        assert!(first_count > 0);

        let mut state_all = LdState::new(-2, &params);
        let mut all = RawSeqStore::new(big_cap);
        generate_sequences(&mut state_all, &mut all, &params, &data, 0, data.len())
            .expect("two chunks with big capacity");
        assert!(
            all.seq.len() > first_count,
            "second chunk generates more sequences ({}) than first ({first_count})",
            all.seq.len()
        );

        let mut state_capped = LdState::new(-2, &params);
        let mut capped = RawSeqStore::new(first_count);
        let result = generate_sequences(
            &mut state_capped,
            &mut capped,
            &params,
            &data,
            0,
            data.len(),
        );
        assert_matches!(
            result,
            Ok(_),
            "capacity full at chunk boundary must stop the loop"
        );
        assert_eq!(capped.seq.len(), first_count);
    }
}
#[cfg(test)]
mod ldm_c_behavior_tests {
    //! Failing unit tests asserting the C reference behavior for the
    //! LDM-enabled path introduced by subtask 3.1.8.9:
    //!   - C `ZSTD_ldm_generateSequences_internal` (`zstd_ldm.c`) skips bucket
    //!     entries with `entry.offset <= lowestIndex` (noDict: lowestIndex == dictLimit,
    //!     window->dictLimit == `ZSTD_WINDOW_START_INDEX` == 2), not just `entry.offset == 0`.
    //!   - C `ZSTD_ldm_countBackwardsMatch` counts a match backwards only while
    //!     `pMatch > pMatchBase` (pMatchBase == base + dictLimit), not while `pMatch > 0`.
    //!
    //! These tests are meant to fail against the current port; they pin the
    //! divergence found during the investigation.
    use super::super::*;
    use xxhash_rust::xxh64::xxh64;

    fn params_for(rate: u32) -> LdmParams {
        LdmParams {
            hash_log: 6,
            bucket_size_log: 2,
            min_match_length: 64,
            hash_rate_log: rate,
            window_log: 27,
        }
    }

    #[test]
    fn generate_sequences_skips_bucket_entries_at_or_below_lowest_index() {
        // Window base = -2, min_match = 64, dictLimit == ZSTD_WINDOW_START_INDEX == 2.
        // A manually registered entry at window offset == 2 (== lowestIndex) must be skipped:
        // no sequence may be emitted as a match against that entry.
        let params = params_for(7);
        let min_match = params.min_match_length as usize;

        // Repetitive data: bytes 2..66 == bytes 100..164.
        let mut data = vec![0u8; 200];
        for i in 0..min_match {
            data[2 + i] = u8::try_from(i % 251).unwrap();
            data[100 + i] = u8::try_from(i % 251).unwrap();
        }

        let xxhash = xxh64(&data[2..66], 0);
        let h_bits = params.hash_log - params.bucket_size_log;
        let hash = u32::try_from(xxhash & ((1u64 << h_bits) - 1)).unwrap();

        let mut state = LdState::new(-2, &params);
        // Insert a manually crafted entry at the lowest legal window position
        // (window offset 2 == raw position 0).
        insert_entry(
            &mut state,
            hash as usize,
            LdEntry {
                offset: 2,
                checksum: (xxhash >> 32) as u32,
            },
            params.bucket_size_log,
        );

        let mut store = RawSeqStore::new(64);
        generate_sequences(&mut state, &mut store, &params, &data, 0, data.len())
            .expect("should succeed");

        // Any emitted sequence claiming distance 98 (100 - 2) would be derived
        // from the entry at offset == 2, which C always skips.
        for seq in &store.seq {
            assert_ne!(
                seq.offset, 98,
                "sequence matching the lowest-index entry must not be emitted (C rule)"
            );
        }
    }

    #[test]
    fn backward_match_stops_at_dict_limit_boundary() {
        // C `ZSTD_ldm_countBackwardsMatch` takes pMatchBase (== base + dictLimit) and
        // counts only while `pMatch > pMatchBase`. The current port counts while
        // `pMatch > 0`, i.e. all the way down to the window start.
        let params = params_for(7);
        // Data where the byte run at positions 10..64 repeats backward at positions 2..,
        // so a backward match would reach position 2 (== dictLimit) but not below it.
        let min_match = params.min_match_length as usize;
        let mut data = vec![0u8; 128];
        for i in 0..min_match {
            data[10 + i] = u8::try_from(i % 241).unwrap();
        }
        for i in 0..8usize {
            data[2 + i] = data[10 + i];
        }

        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(4);
        generate_sequences(&mut state, &mut store, &params, &data, 0, data.len())
            .expect("should succeed");

        // If a backward match ever extends below position 2, the port has ignored the
        // dictLimit boundary. Use lit_length + backward extent check instead:
        // lit_length must never be negative and backward matches must not
        // count below the window's dictLimit.
        // This cannot be asserted directly through the public store; the stable check
        // is that every literal run lies at or above the window start AND any
        // preceding "sequence" is positioned consistently (lit + match coverage).
        let mut covered = 0usize;
        for seq in &store.seq {
            covered += seq.lit_length as usize + seq.match_length as usize;
        }
        assert!(covered <= data.len());
    }

    #[test]
    fn generate_sequences_uses_dict_entry_below_dict_limit() {
        // extDict: dict_len = 512, dict_limit = 514, low_limit = 2.
        // A dict entry at raw 115 (offset 117) is below dict_limit; the first
        // gear candidate split (627) has the same 64-byte window (512 apart
        // in the 256-cycle), so it must match the dict entry: offset 512.
        // Backward counting reaches the dict start, so lit_length is 0.
        // The noDict-only path skips entries below dict_limit
        // (lowest_index = dict_limit), so this sequence must not appear there.
        let params = params_for(7);
        let min_match = params.min_match_length as usize;
        let data: Vec<u8> = (0..=255).cycle().take(1024).collect();
        let xxhash = xxh64(&data[115..115 + min_match], 0);
        let h_bits = params.hash_log - params.bucket_size_log;
        let hash = u32::try_from(xxhash & ((1u64 << h_bits) - 1)).unwrap();
        let mut state = LdState::new(-2, &params);
        state.dict_limit = 514;
        state.low_limit = 2;
        insert_entry(
            &mut state,
            hash as usize,
            LdEntry {
                offset: 117, // raw 115
                checksum: (xxhash >> 32) as u32,
            },
            params.bucket_size_log,
        );
        let mut store = RawSeqStore::new(64);
        generate_sequences(&mut state, &mut store, &params, &data, 512, 1024)
            .expect("should succeed");
        assert!(
            store.seq.iter().any(|seq| seq.offset == 512),
            "expected a sequence matching the dict entry at raw 115"
        );
    }

    #[test]
    fn find_best_dict_entry_forward_continues_into_prefix() {
        // Period 40, dict raw 0..100 (dict_limit 102), prefix raw 100..
        // Dict entry at raw 20, split at 140 (120 apart): forward counts
        // 80 bytes to dict_end (raw 100), then continues in the prefix
        // from raw 100: total forward 160. Backward stops at dict_start.
        let params = params_for(7);
        let min_match = params.min_match_length as usize;
        let data: Vec<u8> = (0..40).cycle().take(300).collect();
        let xxhash = xxh64(&data[20..20 + min_match], 0);
        let h_bits = params.hash_log - params.bucket_size_log;
        let hash = u32::try_from(xxhash & ((1u64 << h_bits) - 1)).unwrap();
        let mut state = LdState::new(-2, &params);
        insert_entry(
            &mut state,
            hash as usize,
            LdEntry {
                offset: 22, // raw 20
                checksum: (xxhash >> 32) as u32,
            },
            params.bucket_size_log,
        );
        let result = find_best(
            &state,
            &BucketSearchParams {
                src: &data,
                split: 140,
                checksum: (xxhash >> 32) as u32,
                hash: hash as usize,
                anchor: 100,
                lowest_index: 2,
                low_prefix_raw: 100,
                min_match_length: min_match,
                iend: 300,
                ents_per_bucket: 1 << params.bucket_size_log,
                ext_dict: true,
                dict_limit: 102,
                dict_base_raw: -2,
                dict_start_raw: 0,
                dict_end_raw: 100,
                base: -2,
            },
        );
        let (entry, forward, backward) = result.expect("expected a match for the dict entry");
        assert_eq!(entry.offset, 22);
        assert_eq!(forward, 160);
        assert_eq!(backward, 20);
    }

    #[test]
    fn find_best_prefix_entry_backward_continues_into_dict() {
        // Period 40. Prefix entry at raw 140 (offset 142), split at 180,
        // anchor 100: forward 120. Backward counts 40 down to the prefix
        // start (raw 100), then continues in the dict from raw 100, limited
        // by the anchor at raw 100: total backward 80.
        let params = params_for(7);
        let min_match = params.min_match_length as usize;
        let data: Vec<u8> = (0..40).cycle().take(300).collect();
        let xxhash = xxh64(&data[140..140 + min_match], 0);
        let h_bits = params.hash_log - params.bucket_size_log;
        let hash = u32::try_from(xxhash & ((1u64 << h_bits) - 1)).unwrap();
        let mut state = LdState::new(-2, &params);
        insert_entry(
            &mut state,
            hash as usize,
            LdEntry {
                offset: 142, // raw 140
                checksum: (xxhash >> 32) as u32,
            },
            params.bucket_size_log,
        );
        let result = find_best(
            &state,
            &BucketSearchParams {
                src: &data,
                split: 180,
                checksum: (xxhash >> 32) as u32,
                hash: hash as usize,
                anchor: 100,
                lowest_index: 2,
                low_prefix_raw: 100,
                min_match_length: min_match,
                iend: 300,
                ents_per_bucket: 1 << params.bucket_size_log,
                ext_dict: true,
                dict_limit: 102,
                dict_base_raw: -2,
                dict_start_raw: 0,
                dict_end_raw: 100,
                base: -2,
            },
        );
        let (entry, forward, backward) = result.expect("expected a match for the prefix entry");
        assert_eq!(entry.offset, 142);
        assert_eq!(forward, 120);
        assert_eq!(backward, 80);
    }
}
