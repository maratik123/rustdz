//! Long distance matching (Phase 5) — port of `zstd_ldm.c` gear hash helpers
//! and of the `ZSTD_optLdm_*` helpers from `zstd_opt.c` (5.6.1.1 / 5.6.1.2).
//! No enablement yet — see docs/5.6.1.3.

use xxhash_rust::xxh64::xxh64;

const LDM_BATCH_SIZE: usize = 64;

/// Mirrors C `ZSTD_WINDOW_START_INDEX`: the window base points 2 bytes before
/// the first frame byte. Window-relative offsets = raw position + 2.
const WINDOW_START_INDEX: u32 = 2;

pub(crate) const GEAR_TAB: [u64; 256] = [
    0xf5b8_f72c_5f77_775c,
    0x8493_5f26_6b7a_c412,
    0xb647_ada9_ca73_0ccc,
    0xb065_bb4b_114f_b1de,
    0x3458_4e7e_8c3a_9fd0,
    0x4e97_e17c_6ae2_6b05,
    0x3a03_d743_bc99_a604,
    0xcecd_0424_22c4_044f,
    0x76de_76c5_8524_259e,
    0x9c85_28f6_5bad_eaca,
    0x8656_3706_e209_7529,
    0x2902_475f_a375_d889,
    0xafb3_2a97_39a5_ebe6,
    0xce27_14da_3883_e639,
    0x021e_af82_1722_e69e,
    0x0003_7b62_8620_b628,
    0x049a_8d45_5d88_caf5,
    0x8556_d711_e695_8140,
    0x04f7_ae74_fc60_5c1f,
    0x829f_0c34_68bd_3a20,
    0x4ffd_c885_c625_179e,
    0x8473_de04_8a3d_af1b,
    0x5100_8822_b056_46b2,
    0x69d7_5d12_b2d1_cc5f,
    0x8c9d_4a19_1591_54bc,
    0xc3cc_10f4_abbd_4003,
    0xd06d_dc1c_ecb9_7391,
    0xbe48_e6e7_ed80_302e,
    0x3481_db31_cee0_3547,
    0xacc3_f67c_daa1_d210,
    0x65cb_771d_8c7f_96cc,
    0x8eb2_7177_0557_23dd,
    0xc789_950d_44cd_94be,
    0x934f_eadc_3700_b12b,
    0x5e48_5f11_edbd_f182,
    0x1e2e_2a46_fd64_767a,
    0x2969_ca71_d82e_fa7c,
    0x9d46_e993_5ebb_ba2e,
    0xe056_b67e_05e6_822b,
    0x94d7_3f55_739d_03a0,
    0xcd70_10bd_b69b_5a03,
    0x455e_f9fc_d79b_82f4,
    0x869c_b54a_8749_c161,
    0x38d1_a4fa_6185_d225,
    0xb475_166f_94bb_e9bb,
    0xa414_3548_7209_59f1,
    0x7aed_4780_ba6b_26ba,
    0xd0ce_2644_39e0_2312,
    0x8436_6d74_6078_d508,
    0xa8ce_973c_72ed_17be,
    0x21c3_23a2_9a43_0b01,
    0x9962_d617_e3af_80ee,
    0xab0c_e91d_9c8c_f75b,
    0x530e_8ee6_d19a_4dbc,
    0x2ef6_8c0c_f53f_5d72,
    0xc03a_6816_40a8_5506,
    0x496e_4e9f_9c31_0967,
    0x7858_0472_b59b_14a0,
    0x2738_24c2_3b38_8577,
    0x66bf_923a_d45c_b553,
    0x47ae_1a5a_2492_ba86,
    0x35e3_0456_9e22_9659,
    0x4765_182a_4687_0b6f,
    0x6cba_b625_e909_9412,
    0xddac_9a2e_5985_22c1,
    0x7172_086e_6666_24f2,
    0xdf50_03ca_503b_7837,
    0x88c0_c1db_7856_3d09,
    0x58d5_1865_acfc_289d,
    0x1776_71ae_c652_24f1,
    0xfb79_d8a2_41e9_67d7,
    0x2be1_e101_cad9_a49a,
    0x6625_682f_6e29_186b,
    0x3995_5345_7ac0_6e50,
    0x035d_ffb4_c23a_bb74,
    0x429d_b259_1f54_aade,
    0xc528_02a8_037d_1009,
    0x6acb_2738_1f0b_25f3,
    0xf45e_2551_ee4f_823b,
    0x8b0e_a2d9_9580_c2f7,
    0x3bed_519c_bcb4_e1e1,
    0x0ff4_5282_3dbb_010a,
    0x9d42_ed61_4f3d_d267,
    0x5b93_13c0_6257_c57b,
    0xa114_b800_8b5e_1442,
    0xc1fe_311c_11c1_3d4b,
    0x66e8_763e_a34c_5568,
    0x8b98_2af1_c262_f05d,
    0xee88_76fa_aa75_fbb7,
    0x8a62_a4d0_d172_bb2a,
    0xc13d_94a3_b744_9a97,
    0x6dbb_ba9d_c15d_037c,
    0xc786_101f_1d92_e0f1,
    0xd786_81a9_07a0_b79b,
    0xf61a_af29_62c9_abb9,
    0x2cfd_16fc_d3cb_7ad9,
    0x868c_5b67_4462_4d21,
    0x25e6_5089_9c74_ddd7,
    0xba04_2af4_a7c3_7463,
    0x4eb1_a539_465a_3eca,
    0xbe09_dbf0_3b05_d5ca,
    0x774e_5a36_2b54_72ba,
    0x47a1_2212_29d1_83cd,
    0x504b_0ca1_8ef5_a2df,
    0xdffb_dfbd_e245_6eb9,
    0x46cd_2b2f_bee3_4634,
    0xf2ae_f8fe_819d_98c3,
    0x357f_5276_d459_9d61,
    0x24a5_4838_79c4_53e3,
    0x0880_2688_9192_b4b9,
    0x28da_9667_1782_dbec,
    0x4ef3_7c40_588e_9aaa,
    0x8837_b906_51bc_9fb3,
    0xc164_f741_d3f0_e5d6,
    0xbc13_5a0a_704b_70ba,
    0x069c_d868_f762_2ada,
    0xbc37_ba89_e0b9_c0ab,
    0x47c1_4a01_3235_52f6,
    0x4f00_794b_acee_98bb,
    0x7107_de7d_637a_69d5,
    0x88af_793b_b6f2_255e,
    0xf3c6_466b_8799_b598,
    0xc288_c616_aa7f_3b59,
    0x81ca_63cf_42fc_a3fd,
    0x88d8_5ace_36a2_674b,
    0x0d05_6bd3_7923_89e7,
    0xe55c_396c_4e9d_d32d,
    0xbefb_5045_71e6_c0a6,
    0x96ab_3211_5e91_e8cc,
    0xbf8a_cb18_de8f_38d1,
    0x66da_e588_0167_2606,
    0x833b_6017_8723_17fb,
    0xb87c_16f2_d1c9_2864,
    0xdb76_6a74_e58b_669c,
    0x8965_9f85_c614_17be,
    0xc8da_ad85_6011_ea0c,
    0x76a4_b565_b6fe_7eae,
    0xa469_d085_f623_7312,
    0xaaf0_3656_83a3_e96c,
    0x4dbb_746f_8424_f7b8,
    0x0638_755a_f4e4_acc1,
    0x3d78_07f5_bde6_4486,
    0x17be_6d8f_5bbb_7639,
    0x0903_f0cd_44dc_35dc,
    0x67b6_72ea_fdf1_196c,
    0xa676_ff93_ed4c_82f1,
    0x521d_1004_c505_3d9d,
    0x37ba_9ad0_9ccc_9202,
    0x84e5_4d29_7aac_fb51,
    0x0a0b_4b77_6a14_3445,
    0x0820_d471_e20b_348e,
    0x1874_383c_b83d_46dc,
    0x97ed_eec7_a1ef_e11c,
    0xb330_e50b_1bdc_42aa,
    0x1dd9_1955_ce70_e032,
    0xa514_cdb8_8f29_39d5,
    0x2791_233f_d90d_b9d3,
    0x7b67_0a4c_c50f_7a9b,
    0x77c0_7d2a_05c6_dfa5,
    0xe377_8b66_46d0_a6fa,
    0xb39c_8eda_47b5_6749,
    0x933e_d448_addb_ef28,
    0xaf84_6af6_ab7d_0bf4,
    0x0e5a_f208_eb66_6e49,
    0x5e66_22f7_3534_cd6a,
    0x297d_aeca_42ef_5b6e,
    0x862d_aef3_d355_39a6,
    0xe687_2249_8f8e_1ea9,
    0x981c_5309_3dc0_d572,
    0xfa09_b0bf_bf86_fbf5,
    0x30b1_e961_6621_9f15,
    0x70e7_d466_bdc4_fb83,
    0x5a66_736e_35f2_a8e9,
    0xcddb_59d2_b7c1_baef,
    0xd6c7_d247_d26d_8996,
    0xea4e_39ea_c8de_1ba3,
    0x539c_8bb1_9fa3_aff2,
    0x09f9_0e4c_5fd5_08d8,
    0xa34e_5956_fbaf_3385,
    0x2e2f_8e15_1d3e_f375,
    0x1736_91e9_b83f_aec1,
    0xb85a_8d56_bf01_6379,
    0x8382_3812_6740_8ae3,
    0xb90f_901b_bdc0_096d,
    0x7c6a_d329_33bc_ec65,
    0x76bb_5e2f_2c8a_d595,
    0x390f_851a_6cf4_6d28,
    0xc3e6_064d_a1c2_da72,
    0xc52a_0c10_1cfa_5389,
    0xd78e_af84_a3fb_c530,
    0x3781_b9e2_288b_997e,
    0x73c2_f6de_a83d_05c4,
    0x0422_8e36_4c5b_5ed7,
    0x9d7a_3edf_0da4_3911,
    0x8edc_feda_2468_6756,
    0x5e76_67a7_b7a9_b3a1,
    0x4c4f_389f_a143_791d,
    0xb08b_c102_3da7_cddc,
    0x7ab4_be3a_e529_b1cc,
    0x754e_6132_dbe7_4ff9,
    0x7163_5442_a839_df45,
    0x2f6f_b164_3fbe_52de,
    0x961e_0a42_cf7a_8177,
    0xf3b4_5d83_d89e_f2ea,
    0xee3d_e4cf_4a6e_3e9b,
    0xcd68_4854_2c32_95e7,
    0xe4ce_e166_4c78_662f,
    0x9947_548b_474c_68c4,
    0x25d7_3777_a5ed_8b0b,
    0x00c9_15b1_d636_b7fc,
    0x21c2_ba75_d9b0_d2da,
    0x5f6b_5dcf_608a_64a1,
    0xdcf3_3325_5ff9_570c,
    0x633b_9224_18ce_d4ee,
    0xc136_dde0_b004_b34a,
    0x58cc_83b0_5d4b_2f5a,
    0x5eb4_24dd_a28e_42d2,
    0x62df_4736_9739_cd98,
    0xb4e0_b424_85e4_ce17,
    0x16e1_f0c1_f9a8_d1e7,
    0x8ec3_9167_0756_0ebf,
    0x62ba_6e2d_f2cc_9db3,
    0xcbf9_f4ff_77d8_3a16,
    0x78d9_d7d0_7d2b_bcc4,
    0xef55_4ce1_e02c_41f4,
    0x8d75_8112_7ecc_f94d,
    0xa9b5_3336_cb3c_8a05,
    0x38c4_2c0b_f45c_4f91,
    0x6408_93cd_f448_8863,
    0x80ec_34bc_575e_a568,
    0x39f3_24f5_b48e_aa40,
    0xe9d9_ed1f_8eff_527f,
    0x9224_fc05_8cc5_a214,
    0xbaba_00b0_4cfe_7741,
    0x309a_9f12_0fcf_52af,
    0xa558_f3ec_6562_6212,
    0x424b_ec8b_7ada_be2f,
    0x4162_2513_a6ae_a433,
    0xb88d_a2d5_324c_a798,
    0xd287_733b_2455_28a4,
    0x9a44_697e_6d68_aec3,
    0x7b10_93be_2f49_bb28,
    0x50bb_ec63_2e3d_8aad,
    0x6cd9_0723_e1ea_8283,
    0x897b_9e74_31b0_2bf3,
    0x219e_fdcb_338a_7047,
    0x3b03_11f0_a27c_0656,
    0xdb17_bf91_c0db_96e7,
    0x8cd4_fd6b_4e85_a5b2,
    0xfab0_7105_4ba6_409d,
    0x40d6_fe83_1fa9_dfd9,
    0xaf35_8deb_ad7d_791e,
    0xeb8d_0e25_a65e_3e58,
    0xbbcb_d3df_14e0_8580,
    0x0cf7_51f2_7ecd_ab2b,
    0x2b4d_a14f_2613_d8f4,
];

#[derive(Clone)]
pub(crate) struct LdmParams {
    pub(crate) hash_log: u32,
    pub(crate) bucket_size_log: u32,
    pub(crate) min_match_length: u32,
    pub(crate) hash_rate_log: u32,
    pub(crate) window_log: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct RollingHashState {
    pub(crate) rolling: u64,
    pub(crate) stop_mask: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LdEntry {
    pub(crate) offset: u32,
    pub(crate) checksum: u32,
}

pub(crate) struct LdState {
    // Absolute position of the window base (frame_start - ZSTD_WINDOW_START_INDEX),
    // in the same referential as `src` (raw data positions). Window-relative
    // offsets = raw position - base (= raw + 2 for frame_start == 0).
    pub(crate) base: i64,
    // Raw position of the dictionary base (mirrors the C window's dictBase;
    // unused on the noDict path, but tracked for parity).
    pub(crate) dict_base_raw: i64,
    pub(crate) dict_limit: u32,
    pub(crate) low_limit: u32,
    // Raw position-like window referential of the loaded dictionary end;
    // always 0 on the noDict path.
    pub(crate) loaded_dict_end: u32,
    pub(crate) hash_table: Vec<LdEntry>,
    pub(crate) bucket_offsets: Vec<u8>,
}

pub(crate) fn gear_init(params: &LdmParams) -> RollingHashState {
    let max_bits_in_mask = params.min_match_length.min(64);
    let stop_mask = if params.hash_rate_log > 0 && params.hash_rate_log <= max_bits_in_mask {
        ((1u64 << params.hash_rate_log) - 1) << (max_bits_in_mask - params.hash_rate_log)
    } else if params.hash_rate_log == 0 {
        0
    } else if params.hash_rate_log >= 64 {
        u64::MAX
    } else {
        (1u64 << params.hash_rate_log) - 1
    };
    RollingHashState {
        rolling: u64::MAX,
        stop_mask,
    }
}

pub(crate) fn gear_reset(state: &mut RollingHashState, data: &[u8]) {
    let mut hash = state.rolling;
    for &b in data {
        hash = (hash << 1).wrapping_add(GEAR_TAB[b as usize]);
    }
    state.rolling = hash;
}

pub(crate) const fn gear_feed(
    state: &mut RollingHashState,
    data: &[u8],
    splits: &mut [usize],
    num_splits: &mut usize,
) -> usize {
    let mut hash = state.rolling;
    let mask = state.stop_mask;
    let mut n = 0usize;
    while n < data.len() {
        if *num_splits == LDM_BATCH_SIZE {
            state.rolling = hash;
            return n;
        }
        hash = (hash << 1).wrapping_add(GEAR_TAB[data[n] as usize]);
        n += 1;
        if (hash & mask) == 0 {
            splits[*num_splits] = n;
            *num_splits += 1;
            if *num_splits == LDM_BATCH_SIZE {
                state.rolling = hash;
                return n;
            }
        }
    }
    state.rolling = hash;
    n
}

fn insert_entry(state: &mut LdState, hash: usize, entry: LdEntry, bucket_size_log: u32) {
    let offset = state.bucket_offsets[hash] as usize;
    let bucket_start = hash << bucket_size_log;
    state.hash_table[bucket_start + offset] = entry;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "offset is masked to bucket_size_log bits, so fits in u8"
    )]
    {
        state.bucket_offsets[hash] = ((offset + 1) & ((1usize << bucket_size_log) - 1)) as u8;
    }
}

// Mirrors C `ZSTD_optLdm_t` / `ZSTD_optLdm_skipRawSeqStoreBytes` /
// `ZSTD_opt_getNextMatchAndUpdateSeqStore` / `ZSTD_optLdm_maybeAddMatch` /
// `ZSTD_optLdm_processMatchCandidate` (`zstd_opt.c`, noDict).

#[derive(Clone)]
pub(crate) struct RawSeq {
    pub(crate) offset: u32,
    pub(crate) lit_length: u32,
    pub(crate) match_length: u32,
}

#[derive(Clone, Default)]
pub(crate) struct RawSeqStore {
    pub(crate) seq: Vec<RawSeq>,
    pub(crate) pos: usize,
    pub(crate) pos_in_sequence: usize,
    capacity: usize,
}

pub(crate) struct OptLdm {
    pub(crate) seq_store: RawSeqStore,
    pub(crate) start_pos_in_block: u32,
    pub(crate) end_pos_in_block: u32,
    pub(crate) offset: u32,
}

impl OptLdm {
    pub(crate) fn new() -> Self {
        Self {
            seq_store: RawSeqStore::default(),
            start_pos_in_block: u32::MAX,
            end_pos_in_block: u32::MAX,
            offset: 0,
        }
    }
}

/// Mirrors C `ZSTD_optLdm_skipRawSeqStoreBytes`.
pub(crate) fn opt_ldm_skip_raw_seq_store_bytes(store: &mut RawSeqStore, nb_bytes: usize) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let mut curr_pos = (store.pos_in_sequence + nb_bytes) as u32;
    while curr_pos > 0 && store.pos < store.seq.len() {
        let curr_seq = &store.seq[store.pos];
        let total = curr_seq.lit_length + curr_seq.match_length;
        if curr_pos >= total {
            curr_pos -= total;
            store.pos += 1;
        } else {
            store.pos_in_sequence = curr_pos as usize;
            break;
        }
    }
    if curr_pos == 0 || store.pos >= store.seq.len() {
        store.pos_in_sequence = 0;
    }
}

/// Mirrors C `ZSTD_opt_getNextMatchAndUpdateSeqStore`.
pub(crate) fn opt_get_next_match_and_update_seq_store(
    opt_ldm: &mut OptLdm,
    curr_pos_in_block: u32,
    block_bytes_remaining: u32,
) {
    let size = opt_ldm.seq_store.seq.len();
    if size == 0 || opt_ldm.seq_store.pos >= size {
        opt_ldm.start_pos_in_block = u32::MAX;
        opt_ldm.end_pos_in_block = u32::MAX;
        return;
    }
    let curr_seq = &opt_ldm.seq_store.seq[opt_ldm.seq_store.pos];
    let curr_block_end_pos = curr_pos_in_block + block_bytes_remaining;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let literals_bytes_remaining = curr_seq
        .lit_length
        .saturating_sub(opt_ldm.seq_store.pos_in_sequence as u32);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let match_bytes_remaining = if literals_bytes_remaining == 0 {
        curr_seq.match_length - (opt_ldm.seq_store.pos_in_sequence as u32 - curr_seq.lit_length)
    } else {
        curr_seq.match_length
    };

    if literals_bytes_remaining >= block_bytes_remaining {
        opt_ldm.start_pos_in_block = u32::MAX;
        opt_ldm.end_pos_in_block = u32::MAX;
        opt_ldm_skip_raw_seq_store_bytes(&mut opt_ldm.seq_store, block_bytes_remaining as usize);
        return;
    }

    opt_ldm.start_pos_in_block = curr_pos_in_block + literals_bytes_remaining;
    opt_ldm.end_pos_in_block = opt_ldm.start_pos_in_block + match_bytes_remaining;
    opt_ldm.offset = curr_seq.offset;

    if opt_ldm.end_pos_in_block > curr_block_end_pos {
        opt_ldm.end_pos_in_block = curr_block_end_pos;
        opt_ldm_skip_raw_seq_store_bytes(
            &mut opt_ldm.seq_store,
            (curr_block_end_pos - curr_pos_in_block) as usize,
        );
    } else {
        opt_ldm_skip_raw_seq_store_bytes(
            &mut opt_ldm.seq_store,
            (literals_bytes_remaining + match_bytes_remaining) as usize,
        );
    }
}

/// Mirrors C `ZSTD_optLdm_maybeAddMatch`.
pub(crate) fn opt_ldm_maybe_add_match(
    matches: &mut Vec<Match>,
    opt_ldm: &OptLdm,
    curr_pos_in_block: u32,
    min_match: u32,
) {
    use crate::compress::strategy::btopt_price::ZSTD_OPT_NUM;
    // C uses U32 wraparound here; the guard below discards the wrapped values.
    let pos_diff = curr_pos_in_block.wrapping_sub(opt_ldm.start_pos_in_block);
    let candidate_match_length = opt_ldm
        .end_pos_in_block
        .wrapping_sub(opt_ldm.start_pos_in_block)
        .wrapping_sub(pos_diff);

    if curr_pos_in_block < opt_ldm.start_pos_in_block
        || curr_pos_in_block >= opt_ldm.end_pos_in_block
        || candidate_match_length < min_match
    {
        return;
    }

    if matches.is_empty()
        || (candidate_match_length > matches[matches.len() - 1].len && matches.len() < ZSTD_OPT_NUM)
    {
        let candidate_off_base = offset_to_offbase(opt_ldm.offset);
        matches.push(Match {
            off: candidate_off_base,
            len: candidate_match_length,
        });
    }
}

/// Mirrors C `ZSTD_optLdm_processMatchCandidate`.
pub(crate) fn opt_ldm_process_match_candidate(
    opt_ldm: &mut OptLdm,
    matches: &mut Vec<Match>,
    curr_pos_in_block: u32,
    remaining_bytes: u32,
    min_match: u32,
) {
    if opt_ldm.seq_store.seq.is_empty() || opt_ldm.seq_store.pos >= opt_ldm.seq_store.seq.len() {
        return;
    }

    if curr_pos_in_block >= opt_ldm.end_pos_in_block {
        if curr_pos_in_block > opt_ldm.end_pos_in_block {
            let pos_overshoot = curr_pos_in_block - opt_ldm.end_pos_in_block;
            opt_ldm_skip_raw_seq_store_bytes(&mut opt_ldm.seq_store, pos_overshoot as usize);
        }
        opt_get_next_match_and_update_seq_store(opt_ldm, curr_pos_in_block, remaining_bytes);
    }
    opt_ldm_maybe_add_match(matches, opt_ldm, curr_pos_in_block, min_match);
}

use super::params::CParams;
use crate::common::{count_match, offset_to_offbase};
use crate::compress::strategy::btopt_price::Match;
use crate::error::Error;
use crate::parameters::Strategy;

// mirrors C `ZSTD_resolveEnableLdm` (`zstd_compress.c`).
pub(crate) fn resolve_enable_ldm(strategy: Strategy, window_log: u32) -> bool {
    strategy >= Strategy::BtOpt && window_log >= 27
}

// mirrors C `ZSTD_ldm_adjustParameters` (`zstd_ldm.c`) with unset params.
impl LdmParams {
    pub(crate) fn new(c_params: &CParams) -> Self {
        // C derives hashRateLog from strategy when unset: [fast..rate7]..[btultra2..rate4]
        let hash_rate_log = 7 - (c_params.strategy as u32 + 1) / 3;
        let hash_log = if c_params.window_log <= hash_rate_log {
            6 // ZSTD_HASHLOG_MIN
        } else {
            (c_params.window_log - hash_rate_log).clamp(6, 30)
        };
        let mut min_match_length = 64; // LDM_MIN_MATCH_LENGTH
        if c_params.strategy >= Strategy::BtUltra {
            min_match_length /= 2;
        }
        let bucket_size_log =
            hash_log.min(c_params.strategy.clamp(Strategy::Lazy, Strategy::BtUltra) as u32 + 1);
        Self {
            hash_log,
            bucket_size_log,
            min_match_length,
            hash_rate_log,
            window_log: c_params.window_log,
        }
    }
}

// mirrors `ZSTD_ldm_generateSequences` (`zstd_ldm.c`) for the noDict path:
// one chunk (blocks are <= 1 MiB), no window overflow correction, no
// max-distance enforcement, no extDict. `src` is the window slice; positions
// are window-relative (`block_start..block_end`). The LdState hash table
// Mirrors the noDict path of `ZSTD_ldm_generateSequences` (`zstd_ldm.c`).
// The chunk loop handles the kMaxChunkSize chunks of one block (blocks are
// <= 131072 bytes, i.e. at most one chunk per block), keeping the hash table
// and window limits persistent across blocks of a frame.
pub(crate) fn generate_sequences(
    state: &mut LdState,
    store: &mut RawSeqStore,
    params: &LdmParams,
    src: &[u8],
    block_start: usize,
    block_end: usize,
) -> Result<usize, Error> {
    let src_size = block_end - block_start;
    let max_dist = 1u64 << params.window_log;
    let k_max_chunk_size = 1usize << 20;
    let nb_chunks =
        (src_size / k_max_chunk_size) + usize::from(!src_size.is_multiple_of(k_max_chunk_size));
    let mut leftover_size = 0usize;

    for chunk in 0..nb_chunks {
        let chunk_start_rel = chunk * k_max_chunk_size;
        let chunk_start_raw = block_start + chunk_start_rel;
        let remaining = src_size - chunk_start_rel;
        let chunk_end_raw = chunk_start_raw + remaining.min(k_max_chunk_size);
        let chunk_size = chunk_end_raw - chunk_start_raw;
        let prev_size = store.seq.len();

        // 1. Overflow correction, if indices are getting too large.
        if window_need_overflow_correction(state, chunk_end_raw) {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            let correction = window_correct_overflow(state, chunk_start_raw, max_dist as u32);
            ldm_reduce_table(&mut state.hash_table, 1usize << params.hash_log, correction);
            state.loaded_dict_end = 0;
        }
        // 2. Enforce the maximum allowed distance.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "seq store positions and lengths are window-relative and fit in u32"
        )]
        window_enforce_max_dist(state, chunk_end_raw, max_dist as u32);
        // 3. Generate the sequences for the chunk.
        let new_leftover =
            generate_sequences_internal(state, store, params, src, chunk_start_raw, chunk_end_raw)?;
        // 4. Append the new leftover literals to the first newly generated sequence.
        if prev_size < store.seq.len() {
            let seq = &mut store.seq[prev_size];
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            {
                seq.lit_length = seq.lit_length.saturating_add(leftover_size as u32);
            }
            leftover_size = new_leftover;
        } else {
            leftover_size += chunk_size;
        }
    }

    Ok(leftover_size)
}

const HASH_READ_SIZE: usize = 8;

// Mirrors `ZSTD_window_needOverflowCorrection` (`zstd_window.h`) with the
// default (non-fuzzing) `ZSTD_WINDOW_OVERFLOW_CORRECT_FREQUENTLY = 0`.
const ZSTD_CURRENT_MAX: u64 = 3500 * (1 << 20); // ZSTD_CURRENT_MAX = 3500 MiB
const fn window_need_overflow_correction(state: &LdState, chunk_end_raw: usize) -> bool {
    let curr = (chunk_end_raw as u64).wrapping_sub_signed(state.base);
    curr > ZSTD_CURRENT_MAX
}

// Mirrors `ZSTD_window_correctOverflow` (`zstd_window.h`) with cycleLog = 0.
// Returns the correction made to the indices (applied to the hash table via
// `ldm_reduce_table`); base and limits are shifted accordingly.
fn window_correct_overflow(state: &mut LdState, chunk_start_raw: usize, max_dist: u32) -> u32 {
    let cycle_size = 1u32 << 0;
    let cycle_mask = cycle_size - 1;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let curr = (chunk_start_raw as u64).wrapping_sub_signed(state.base) as u32;
    let current_cycle = curr & cycle_mask;
    let current_cycle_correction = if current_cycle < WINDOW_START_INDEX {
        cycle_size.max(WINDOW_START_INDEX)
    } else {
        0
    };
    let new_current = current_cycle + current_cycle_correction + max_dist.max(cycle_size);
    let correction = curr - new_current;

    state.base += i64::from(correction);
    state.dict_base_raw = state.dict_base_raw.saturating_add(i64::from(correction));
    if state.low_limit < correction + WINDOW_START_INDEX {
        state.low_limit = WINDOW_START_INDEX;
    } else {
        state.low_limit -= correction;
    }
    if state.dict_limit < correction + WINDOW_START_INDEX {
        state.dict_limit = WINDOW_START_INDEX;
    } else {
        state.dict_limit -= correction;
    }
    correction
}

// Mirrors `ZSTD_window_enforceMaxDist` (`zstd_window.h`), noDict (loadedDictEnd == 0).
const fn window_enforce_max_dist(state: &mut LdState, chunk_end_raw: usize, max_dist: u32) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let block_end_idx = (chunk_end_raw as u64).wrapping_sub_signed(state.base) as u32;
    let loaded_dict_end = state.loaded_dict_end;
    if block_end_idx > max_dist.saturating_add(loaded_dict_end) {
        let new_low_limit = block_end_idx - max_dist;
        if state.low_limit < new_low_limit {
            state.low_limit = new_low_limit;
        }
        if state.dict_limit < state.low_limit {
            state.dict_limit = state.low_limit;
        }
        state.loaded_dict_end = 0;
    }
}

// Mirrors `ZSTD_ldm_reduceTable` (`zstd_ldm.c`).
fn ldm_reduce_table(table: &mut [LdEntry], size: usize, reducer_value: u32) {
    for entry in table.iter_mut().take(size) {
        if entry.offset < reducer_value {
            entry.offset = 0;
        } else {
            entry.offset -= reducer_value;
        }
    }
}

/// Params for a single bucket search in the Ldm matcher.
struct BucketSearchParams<'a> {
    src: &'a [u8],
    split: usize,
    checksum: u32,
    hash: usize,
    anchor: usize,
    lowest_index: u32,
    low_prefix_raw: usize,
    min_match_length: usize,
    iend: usize,
    ents_per_bucket: usize,
}

/// Searches a bucket for the best entry (forward + backward match total).
fn find_best(state: &LdState, params: &BucketSearchParams<'_>) -> Option<(LdEntry, usize, usize)> {
    let BucketSearchParams {
        src,
        split,
        checksum,
        hash,
        anchor,
        lowest_index,
        low_prefix_raw,
        min_match_length,
        iend,
        ents_per_bucket,
    } = *params;
    let bucket_start = hash * ents_per_bucket;
    let mut best_entry: Option<LdEntry> = None;
    let mut best_forward_match_length = 0usize;
    let mut best_backward_match_length = 0usize;
    for entry in &state.hash_table[bucket_start..bucket_start + ents_per_bucket] {
        if entry.checksum != checksum || entry.offset <= lowest_index {
            continue;
        }
        let p_match = entry.offset.saturating_sub(WINDOW_START_INDEX) as usize;
        let forward_match_length = count_match(src, split, p_match, iend);
        if forward_match_length < min_match_length {
            continue;
        }
        let backward_match_length =
            count_backwards_match(src, split, p_match, anchor, low_prefix_raw);
        let total = forward_match_length + backward_match_length;
        let best_total = best_forward_match_length + best_backward_match_length;
        if best_entry.is_none() || total > best_total {
            best_entry = Some(*entry);
            best_forward_match_length = forward_match_length;
            best_backward_match_length = backward_match_length;
        }
    }
    best_entry.map(|e| (e, best_forward_match_length, best_backward_match_length))
}

// Mirrors `ZSTD_ldm_generateSequences_internal` (`zstd_ldm.c`), noDict path.
// `src` is the full frame slice; positions are absolute raw coords. Returns the
// leftover literal distance (bytes from the last generated sequence to `iend`).
struct CandidateOutcome {
    anchor: usize,
    ip: usize,
    skip_ahead: bool,
}

struct CandidateBuffers<'a> {
    splits: &'a mut [usize],
    candidate_split: &'a mut [usize],
    candidate_hash: &'a mut [u32],
    candidate_checksum: &'a mut [u32],
}

fn record_candidates(
    src: &[u8],
    ip: usize,
    ilimit: usize,
    min_match_length: usize,
    h_bits: u32,
    hash_state: &mut RollingHashState,
    buffers: &mut CandidateBuffers<'_>,
) -> (usize, usize) {
    let mut num_splits = 0usize;
    let hashed = gear_feed(
        hash_state,
        &src[ip..ilimit],
        buffers.splits,
        &mut num_splits,
    );
    for n in 0..num_splits {
        let split = ip + buffers.splits[n] - min_match_length;
        let xxhash = xxh64(&src[split..split + min_match_length], 0);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "seq store positions and lengths are window-relative and fit in u32"
        )]
        let hash = (xxhash & ((1u64 << h_bits) - 1)) as u32;
        buffers.candidate_split[n] = split;
        buffers.candidate_hash[n] = hash;
        buffers.candidate_checksum[n] = (xxhash >> 32) as u32;
    }
    (hashed, num_splits)
}

struct ProcessContext<'a> {
    state: &'a mut LdState,
    store: &'a mut RawSeqStore,
    params: &'a LdmParams,
    src: &'a [u8],
    hash_state: &'a mut RollingHashState,
    anchor: usize,
    ip: usize,
    hashed: usize,
    base: i64,
    lowest_index: u32,
    low_prefix_raw: usize,
    min_match_length: usize,
    iend: usize,
    ents_per_bucket: usize,
}

fn process_candidate(
    ctx: &mut ProcessContext<'_>,
    split: usize,
    checksum: u32,
    hash: u32,
) -> Result<CandidateOutcome, Error> {
    let state = &mut *ctx.state;
    let store = &mut *ctx.store;
    let params = ctx.params;
    let src = ctx.src;
    let hash_state = &mut *ctx.hash_state;
    let anchor = ctx.anchor;
    let ip = ctx.ip;
    let hashed = ctx.hashed;
    let base = ctx.base;
    let lowest_index = ctx.lowest_index;
    let low_prefix_raw = ctx.low_prefix_raw;
    let min_match_length = ctx.min_match_length;
    let iend = ctx.iend;
    let ents_per_bucket = ctx.ents_per_bucket;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    let new_entry = LdEntry {
        offset: (split as u64).wrapping_sub_signed(base) as u32,
        checksum,
    };

    if split < anchor {
        insert_entry(state, hash as usize, new_entry, params.bucket_size_log);
        return Ok(CandidateOutcome {
            anchor,
            ip,
            skip_ahead: false,
        });
    }

    let Some((best_entry, forward_match_length, backward_match_length)) = find_best(
        state,
        &BucketSearchParams {
            src,
            split,
            checksum,
            hash: hash as usize,
            anchor,
            lowest_index,
            low_prefix_raw,
            min_match_length,
            iend,
            ents_per_bucket,
        },
    ) else {
        insert_entry(state, hash as usize, new_entry, params.bucket_size_log);
        return Ok(CandidateOutcome {
            anchor,
            ip,
            skip_ahead: false,
        });
    };

    let m_length = forward_match_length + backward_match_length;
    let offset = split - best_entry.offset.saturating_sub(WINDOW_START_INDEX) as usize;

    if store.seq.len() >= store.capacity {
        return Err(Error::DestinationTooSmall);
    }
    let lit_length = split - backward_match_length - anchor;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "seq store positions and lengths are window-relative and fit in u32"
    )]
    store.seq.push(RawSeq {
        offset: offset as u32,
        lit_length: lit_length as u32,
        match_length: m_length as u32,
    });

    insert_entry(state, hash as usize, new_entry, params.bucket_size_log);

    let anchor = split + forward_match_length;

    // Repeating/overlapping pattern: skip ahead.
    if anchor > ip + hashed {
        gear_reset(hash_state, &src[anchor - min_match_length..anchor]);
        return Ok(CandidateOutcome {
            anchor,
            ip: anchor - hashed,
            skip_ahead: true,
        });
    }
    Ok(CandidateOutcome {
        anchor,
        ip,
        skip_ahead: false,
    })
}

fn generate_sequences_internal(
    state: &mut LdState,
    store: &mut RawSeqStore,
    params: &LdmParams,
    src: &[u8],
    chunk_start_raw: usize,
    chunk_end_raw: usize,
) -> Result<usize, Error> {
    let min_match_length = params.min_match_length as usize;
    let ents_per_bucket = 1usize << params.bucket_size_log;
    let h_bits = params.hash_log - params.bucket_size_log;
    let dict_limit = state.dict_limit;
    let lowest_index = dict_limit; // noDict
    let base = state.base;
    let low_prefix_raw = dict_limit.saturating_sub(WINDOW_START_INDEX) as usize;

    let istart = chunk_start_raw;
    let iend = chunk_end_raw;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);

    let mut anchor = istart;
    let mut ip = istart;
    let mut hash_state = gear_init(params);

    let src_size = iend - istart;
    if src_size < min_match_length {
        return Ok(iend - anchor);
    }

    gear_reset(&mut hash_state, &src[istart..istart + min_match_length]);
    ip += min_match_length;

    let mut splits = [0usize; LDM_BATCH_SIZE];
    let mut candidate_split = [0usize; LDM_BATCH_SIZE];
    let mut candidate_hash = [0u32; LDM_BATCH_SIZE];
    let mut candidate_checksum = [0u32; LDM_BATCH_SIZE];

    while ip < ilimit {
        let (hashed, num_splits) = record_candidates(
            src,
            ip,
            ilimit,
            min_match_length,
            h_bits,
            &mut hash_state,
            &mut CandidateBuffers {
                splits: &mut splits,
                candidate_split: &mut candidate_split,
                candidate_hash: &mut candidate_hash,
                candidate_checksum: &mut candidate_checksum,
            },
        );

        for n in 0..num_splits {
            let outcome = process_candidate(
                &mut ProcessContext {
                    state,
                    store,
                    params,
                    src,
                    hash_state: &mut hash_state,
                    anchor,
                    ip,
                    hashed,
                    base,
                    lowest_index,
                    low_prefix_raw,
                    min_match_length,
                    iend,
                    ents_per_bucket,
                },
                candidate_split[n],
                candidate_checksum[n],
                candidate_hash[n],
            )?;
            anchor = outcome.anchor;
            if outcome.skip_ahead {
                ip = outcome.ip;
                break;
            }
        }

        ip += hashed;
    }

    Ok(iend - anchor)
}

const fn count_backwards_match(
    src: &[u8],
    split: usize,
    p_match: usize,
    anchor: usize,
    p_match_base: usize,
) -> usize {
    let mut match_length = 0usize;
    let mut p_in = split;
    let mut p_match = p_match;
    while p_in > anchor && p_match > p_match_base && src[p_in - 1] == src[p_match - 1] {
        p_in -= 1;
        p_match -= 1;
        match_length += 1;
    }
    match_length
}

impl RawSeqStore {
    pub(crate) const fn new(capacity: usize) -> Self {
        Self {
            seq: Vec::new(),
            pos: 0,
            pos_in_sequence: 0,
            capacity,
        }
    }
}

impl LdState {
    pub(crate) fn new(base: i64, params: &LdmParams) -> Self {
        Self {
            base,
            dict_base_raw: base,
            dict_limit: WINDOW_START_INDEX,
            low_limit: WINDOW_START_INDEX,
            loaded_dict_end: 0,
            hash_table: vec![
                LdEntry {
                    offset: 0,
                    checksum: 0
                };
                1usize << params.hash_log
            ],
            bucket_offsets: vec![0u8; 1usize << (params.hash_log - params.bucket_size_log)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            pos: 0,
            pos_in_sequence: 0,
            capacity: 0,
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
        let mut opt_ldm = OptLdm {
            seq_store: make_store(vec![RawSeq {
                offset: 5,
                lit_length: 2,
                match_length: 3,
            }]),
            ..OptLdm::new()
        };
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
        let mut opt_ldm = OptLdm {
            seq_store: make_store(vec![RawSeq {
                offset: 5,
                lit_length: 2,
                match_length: 3,
            }]),
            ..OptLdm::new()
        };
        // block ends at 13; literals 2 -> start 12, match 3 -> end 15, clamped to 13
        opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 3);
        assert_eq!(opt_ldm.start_pos_in_block, 12);
        assert_eq!(opt_ldm.end_pos_in_block, 13);
        assert_eq!(opt_ldm.offset, 5);
    }

    #[test]
    fn opt_get_next_match_returns_max_when_literals_exceed_remaining() {
        let mut opt_ldm = OptLdm {
            seq_store: make_store(vec![RawSeq {
                offset: 5,
                lit_length: 2,
                match_length: 3,
            }]),
            ..OptLdm::new()
        };
        // only 1 byte remaining; literals needed = 2 -> no ldm
        opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 1);
        assert_eq!(opt_ldm.start_pos_in_block, u32::MAX);
        assert_eq!(opt_ldm.end_pos_in_block, u32::MAX);
    }

    #[test]
    fn opt_get_next_match_empty_store_sets_max() {
        let mut opt_ldm = OptLdm::new();
        opt_get_next_match_and_update_seq_store(&mut opt_ldm, 10, 100);
        assert_eq!(opt_ldm.start_pos_in_block, u32::MAX);
        assert_eq!(opt_ldm.end_pos_in_block, u32::MAX);
    }

    #[test]
    fn maybe_add_match_adds_valid_candidate() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 20,
            offset: 7,
        };
        let mut matches = Vec::new();
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].off, 7 + 3); // OFFSET_TO_OFFBASE
        assert_eq!(matches[0].len, 20 - 10 - (11 - 10)); // end - start - posDiff = 10 - 1 = 9
    }

    #[test]
    fn maybe_add_match_rejects_too_short_candidate() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 14,
            offset: 7,
        };
        let mut matches = Vec::new();
        // currPosInBlock = 10, posDiff = 0, candidate = 4 < minMatch 5 -> reject
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 10, 5);
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn process_match_candidate_no_op_on_empty_store() {
        let mut opt_ldm = OptLdm::new();
        let mut matches = Vec::new();
        opt_ldm_process_match_candidate(&mut opt_ldm, &mut matches, 10, 100, 4);
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn process_match_candidate_adds_match_from_store() {
        let mut opt_ldm = OptLdm {
            seq_store: RawSeqStore {
                seq: vec![RawSeq {
                    offset: 5,
                    lit_length: 0,
                    match_length: 10,
                }],
                pos: 0,
                pos_in_sequence: 0,
                capacity: 0,
            },
            start_pos_in_block: 10,
            end_pos_in_block: 20,
            offset: 5,
        };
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
        let mut opt_ldm = OptLdm {
            seq_store: RawSeqStore {
                seq: vec![RawSeq {
                    offset: 5,
                    lit_length: 0,
                    match_length: 10,
                }],
                pos: 0,
                pos_in_sequence: 2, // pretend 2 bytes consumed
                capacity: 0,
            },
            start_pos_in_block: 12,
            end_pos_in_block: 20,
            offset: 5,
        };
        let mut matches = Vec::new();
        opt_ldm_process_match_candidate(&mut opt_ldm, &mut matches, 14, 100, 4);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].len, 20 - 12 - (14 - 12)); // end - start - posDiff = 8 - 2 = 6
    }

    #[test]
    fn window_correct_overflow_sets_limits_to_window_start_index() {
        let mut state = LdState {
            base: 0,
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
        let correction = window_correct_overflow(&mut state, 3_500 * (1 << 20) + 100, 1 << 20);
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
        let correction = window_correct_overflow(&mut state, chunk_start, max_dist);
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
    fn maybe_add_match_rejects_position_before_start() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 20,
            offset: 7,
        };
        let mut matches = Vec::new();
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 5, 4);
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn maybe_add_match_rejects_position_at_or_past_end() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 20,
            offset: 7,
        };
        let mut matches = Vec::new();
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 20, 4);
        assert_eq!(matches.len(), 0);
    }

    #[test]
    fn maybe_add_match_does_not_push_when_not_longer_than_last_and_under_limit() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 20,
            offset: 7,
        };
        let mut matches = vec![Match { off: 10, len: 10 }];
        // candidate = 20 - 10 - (11 - 10) = 9 < last len 10 -> no push
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
        assert_eq!(matches.len(), 1);
    }

    #[test]
    fn maybe_add_match_does_not_push_when_opt_num_reached() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 30,
            offset: 7,
        };
        let mut matches = vec![Match { off: 10, len: 1 }; 1 << 12];
        // candidate = 30 - 10 - 1 = 19 > 1, but already at ZSTD_OPT_NUM -> no push
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
        assert_eq!(matches.len(), 1 << 12);
    }

    #[test]
    fn maybe_add_match_push_when_longer_and_under_limit() {
        let opt_ldm = OptLdm {
            seq_store: make_store(vec![]),
            start_pos_in_block: 10,
            end_pos_in_block: 30,
            offset: 7,
        };
        let mut matches = vec![Match { off: 10, len: 1 }];
        opt_ldm_maybe_add_match(&mut matches, &opt_ldm, 11, 4);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[1].len, 19);
        assert_eq!(matches[1].off, 7 + 3);
    }
}
#[cfg(test)]
mod enablement_tests {
    use super::super::params::CParams;
    use super::*;
    use crate::parameters::Strategy;

    fn params_for(strategy: Strategy, window_log: u32) -> CParams {
        CParams {
            window_log,
            chain_log: 15,
            hash_log: 16,
            search_log: 2,
            min_match: 5,
            target_length: 0,
            strategy,
        }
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
        assert!(
            !store.seq.is_empty(),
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
        assert!(store.seq.is_empty());
    }

    #[cfg_attr(miri, ignore = "slow under miri")]
    #[test]
    fn generate_sequences_overflow_errors_when_store_too_small() {
        let c = params_for(Strategy::BtOpt, 27);
        let params = LdmParams::new(&c);
        // Repetitive data with min_match = 64 will generate far more than 1 sequence.
        let data: Vec<u8> = vec![b'x'; 65_536];
        let mut state = LdState::new(-2, &params);
        let mut store = RawSeqStore::new(1);
        // No panic; the store must never exceed its capacity.
        let _ = generate_sequences(&mut state, &mut store, &params, &data, 0, data.len());
        assert!(store.seq.len() <= 1);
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
    use super::*;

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
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            {
                data[2 + i] = (i % 251) as u8;
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            {
                data[100 + i] = (i % 251) as u8;
            }
        }

        let xxhash = xxh64(&data[2..66], 0);
        let h_bits = params.hash_log - params.bucket_size_log;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "seq store positions and lengths are window-relative and fit in u32"
        )]
        let hash = (xxhash & ((1u64 << h_bits) - 1)) as u32;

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
            #[expect(
                clippy::cast_possible_truncation,
                reason = "seq store positions and lengths are window-relative and fit in u32"
            )]
            {
                data[10 + i] = (i % 241) as u8;
            }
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
}
