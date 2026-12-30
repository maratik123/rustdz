use super::*;

fn dynamic_state(src: &[u8], opt_level: i32) -> OptPriceState {
    let mut s = OptPriceState::new(true);
    s.rescale_freqs(src, opt_level);
    s
}

#[test]
fn weights_match_hand_computed() {
    assert_eq!(bit_weight(0), 0); // highbit32(1) = 0
    assert_eq!(bit_weight(1), 256); // highbit32(2) = 1
    assert_eq!(bit_weight(2), 256); // highbit32(3) = 1
    assert_eq!(bit_weight(3), 512); // highbit32(4) = 2
    assert_eq!(bit_weight(255), 2048); // highbit32(256) = 8
    assert_eq!(frac_weight(0), 256); // stat=1: B=0, F=256
    assert_eq!(frac_weight(1), 512); // stat=2: B=256, F=256
    assert_eq!(frac_weight(7), 1024); // stat=8: B=768, F=256
    assert_eq!(frac_weight(255), 2304); // stat=256: B=2048, F=256
}

#[test]
fn scale_and_downscale_stats() {
    // base_0possible: base = (table[s] > 0)
    let mut t = [2u32];
    let sum = downscale_stats(&mut t, 0, 1, false);
    assert_eq!(sum, 2); // base=1 (nonzero), new = 1 + (2>>1) = 2
    assert_eq!(t[0], 2);

    // base_1guaranteed: base = 1
    let mut t = [0u32];
    let sum = downscale_stats(&mut t, 0, 1, true);
    assert_eq!(sum, 1); // base=1, new = 1 + 0 = 1

    // scale_stats: factor <= 1 -> unchanged sum
    let mut t = [10u32];
    let sum = scale_stats(&mut t, 0, 4);
    assert_eq!(sum, 10); // 10 >> 4 = 0 -> return prevsum

    // scale_stats: factor = 6 -> downscale by highbit32(6)=2, guaranteed base
    let mut t = [100u32];
    let sum = scale_stats(&mut t, 0, 4);
    assert_eq!(sum, 26); // base=1, new = 1 + (100>>2) = 26
    assert_eq!(t[0], 26);
}

#[test]
fn freq_from_bit_cost_boundaries() {
    assert_eq!(freq_from_bit_cost(0, 11), 1);
    assert_eq!(freq_from_bit_cost(2, 11), 1 << 9);
    assert_eq!(freq_from_bit_cost(11, 11), 1);
    assert_eq!(freq_from_bit_cost(12, 11), 1);
}

#[test]
fn base_tables_known_sums() {
    // noDict baseline tables
    assert_eq!(sum_u32(&BASE_LL_FREQS), 40); // 4 + 2 + 34*1
    assert_eq!(sum_u32(&BASE_OFC_FREQS), 53);
    assert_eq!(BASE_OFC_FREQS[0], 6);
    assert_eq!(BASE_LL_FREQS[0], 4);
    assert_eq!(BASE_LL_FREQS[1], 2);
    assert_eq!(BASE_LL_FREQS[2], 1);
    assert_eq!(BASE_OFC_FREQS[10], 2);
    assert_eq!(BASE_OFC_FREQS[11], 1);
}

#[test]
fn first_block_seeding_is_dynamic_and_hand_computed() {
    // 9 bytes, all 0x61: srcSize = 9 > 8 -> dynamic (not predef)
    let src = [0x61u8; 9];
    let s = dynamic_state(&src, 0);
    assert_eq!(s.price_type(), PriceType::Dynamic);
    assert_eq!(s.lit_freq[0x61], 1); // 1 + (9>>8)
    assert_eq!(s.lit_sum, 1);
    assert_eq!(s.lit_length_sum, 40);
    assert_eq!(s.match_length_sum, 53);
    assert_eq!(s.off_code_sum, 53);
    // base prices (optLevel = 0 -> bitWeight)
    assert_eq!(s.lit_sum_base_price, bit_weight(1)); // 256
    assert_eq!(s.lit_length_sum_base_price, bit_weight(40)); // 1280
    assert_eq!(s.match_length_sum_base_price, bit_weight(53)); // 1280
    assert_eq!(s.off_code_sum_base_price, bit_weight(53)); // 1280
}

#[test]
fn predef_price_type_for_small_src() {
    let src = [0x61u8; 8];
    let s = dynamic_state(&src, 0);
    assert_eq!(s.price_type(), PriceType::Predef);
}

#[test]
fn match_price_hand_computed() {
    let src = [0x61u8; 9];
    let s = dynamic_state(&src, 0); // optLevel = 0 -> bitWeight, dynamic
    let price = s.get_match_price(10, 5, 0);
    // hand-computed: offCode=3, mlCode(2)=2
    // price = 3*256 + (1280 - 256) + 0*256 + (1280 - 256) + 51 = 2867
    assert_eq!(price, 2867);
}

#[test]
fn match_price_predef_hand_computed() {
    let src = [0x61u8; 8]; // <= 8 -> predef
    let s = dynamic_state(&src, 0);
    let price = s.get_match_price(10, 5, 0);
    // predef: WEIGHT(mlBase=2) + (16 + offCode=3) * 256
    // bitWeight(2) = 256; (19)*256 = 4864; total = 5120
    assert_eq!(price, 5120);
}

#[test]
fn lit_length_price_hand_computed() {
    let src = [0x61u8; 9];
    let s = dynamic_state(&src, 0);
    // litLengthPrice(0): ll_code(0)=0, LL_BITS[0]=0
    // price = 0 + 1280 - bit_weight(baseLLfreqs[0]=4)
    // bit_weight(4) = highbit32(5)*256 = 2*256 = 512 -> 768
    assert_eq!(s.lit_length_price(0, 0), 768);
    // litLengthPrice(1): ll_code(1)=1, LL_BITS[1]=0
    // price = 0 + 1280 - bit_weight(baseLLfreqs[1]=2)
    // bit_weight(2) = 256 -> 1024
    assert_eq!(s.lit_length_price(1, 0), 1024);
    // LL_INCPRICE(1) = 1024 - 768 = 256
    assert_eq!(ll_inc_price(1, &s, 0), 256);
}

#[test]
fn raw_literals_cost_hand_computed() {
    let src = [0x61u8; 9];
    let s = dynamic_state(&src, 0);
    // one literal 0x61: price = litSumBasePrice*1 - cap(WEIGHT(1) > 0 -> 0)
    // litSumBasePrice = bit_weight(1) = 256; litPriceMax = 0
    // litPrice = 256 > 0 -> capped to 0; price = 256
    assert_eq!(s.raw_literals_cost(&[0x61], 1, 0), 256);
}

#[test]
fn price_table_initial_match_prices() {
    let src = [0x61u8; 12];
    let s = dynamic_state(&src, 0);
    let min_match = 5u32;
    let mut stretches = Vec::new();
    let mut table = PriceTable::new(&mut stretches);
    table.init_first_stretch(0, &s, 0, min_match, RepHistory::new());
    let matches = [Match { off: 10, len: 5 }, Match { off: 12, len: 6 }];
    let last_pos = table.set_initial_match_prices(&matches, min_match, &s, 0);
    // opt[0].price = LL_PRICE(0) = 768
    assert_eq!(table.stretch(0).price, 768);
    assert_eq!(table.stretch(0).mlen, 0);
    assert_eq!(table.stretch(0).litlen, 0);
    // match 1 (off=10): pos in 5..=5 -> price = 768 + matchPrice(10,5) + LL_PRICE(0)
    let mp = s.get_match_price(10, 5, 0).cast_signed();
    assert_eq!(table.stretch(5).mlen, 5);
    assert_eq!(table.stretch(5).off, 10);
    assert_eq!(table.stretch(5).litlen, 0);
    assert_eq!(table.stretch(5).price, 768 + mp + 768);
    // match 2 (off=12): pos 6 (continues from pos=6 after match 1)
    let mp2 = s.get_match_price(12, 6, 0).cast_signed();
    assert_eq!(table.stretch(6).mlen, 6);
    assert_eq!(table.stretch(6).price, 768 + mp2 + 768);
    assert_eq!(last_pos, 6);
    // pos 7 initialized to MAX_PRICE
    assert_eq!(table.stretch(7).price, ZSTD_MAX_PRICE);
}

#[test]
fn set_match_prices_hand_computed() {
    let src = [0x61u8; 12];
    let s = dynamic_state(&src, 0); // optLevel = 0
    let mut stretches = Vec::new();
    let mut table = PriceTable::new(&mut stretches);
    table.stretch_mut(0).price = 3000;
    table.stretch_mut(0).mlen = 0;
    table.stretch_mut(0).litlen = 0;
    let matches = [Match { off: 10, len: 5 }, Match { off: 12, len: 6 }];
    let last_pos = table.set_match_prices(0, &matches, 5, &s, 0, 0);
    let base = 3000 + s.lit_length_price(0, 0).cast_signed();
    let mp = s.get_match_price(10, 5, 0).cast_signed();
    let mp2 = s.get_match_price(12, 6, 0).cast_signed();
    assert_eq!(table.stretch(5).mlen, 5);
    assert_eq!(table.stretch(5).off, 10);
    assert_eq!(table.stretch(5).litlen, 0);
    assert_eq!(table.stretch(5).price, base + mp);
    assert_eq!(table.stretch(6).mlen, 6);
    assert_eq!(table.stretch(6).price, base + mp2);
    assert_eq!(last_pos, 6);
    assert_eq!(table.stretch(7).price, ZSTD_MAX_PRICE);
}

#[test]
fn literal_step_improves_price() {
    let src = [0x61u8; 12];
    let s = dynamic_state(&src, 0);
    let mut stretches = Vec::new();
    let mut table = PriceTable::new(&mut stretches);
    table.init_first_stretch(0, &s, 0, 5, RepHistory::new());
    table.stretch_mut(3).price = 4000;
    table.stretch_mut(3).litlen = 0;
    table.stretch_mut(3).mlen = 0;
    // now a literal at pos 4: price = 4000 + lit_price(0x61) + ll_inc_price(1)
    let improved = table.literal_step(4, 0x61, &s, 0);
    assert!(improved.is_some());
    // recompute: price(3)=4000; litlen(4) = litlen(3)+1 = 1; price = 4000 + 256 + 256
    assert_eq!(table.stretch(4).price, 4000 + 256 + 256);
    assert_eq!(table.stretch(4).litlen, 1);
    // the replacement leaves mlen/off inherited from the previous stretch
    assert_eq!(table.stretch(4).mlen, 0);
}
#[test]
fn raw_literals_cost_zero_literals_length() {
    let s = dynamic_state(&[0x61u8; 9], 0);
    assert_eq!(s.raw_literals_cost(&[0x61], 0, 0), 0);
}

#[test]
fn raw_literals_cost_uncompressed_literals() {
    let s = OptPriceState::new(false);
    assert_eq!(
        s.raw_literals_cost(&[0x61, 0x62], 3, 0),
        3 * 8 * BITCOST_MULTIPLIER
    );
}

#[test]
fn raw_literals_cost_predef_price_type() {
    let mut s = OptPriceState::new(true);
    s.price_type = PriceType::Predef;
    assert_eq!(
        s.raw_literals_cost(&[0x61, 0x62, 0x63], 2, 0),
        2 * 6 * BITCOST_MULTIPLIER
    );
}

#[test]
fn raw_literals_cost_unclamped_branch() {
    let mut s = OptPriceState::new(true);
    s.price_type = PriceType::Dynamic;
    s.lit_sum_base_price = 1000;
    s.lit_freq[0x61] = 1;
    // no clamping: weight(1, 0) = 256 <= lit_price_max = 744
    assert_eq!(s.raw_literals_cost(&[0x61], 1, 0), 1000 - 256);
    // lit_length exceeds provided literals: loop bound is the literal count
    assert_eq!(s.raw_literals_cost(&[0x61], 3, 0), 3000 - 256);
}

#[test]
fn raw_literals_cost_clamped_branch() {
    let mut s = OptPriceState::new(true);
    s.price_type = PriceType::Dynamic;
    s.lit_sum_base_price = 300;
    s.lit_freq[0x61] = 255;
    // weight(255, 0) > lit_price_max = 44 -> clamped to 44
    assert_eq!(s.raw_literals_cost(&[0x61], 2, 0), 600 - 44);
}
