use rand_core::{Rng, SeedableRng};
use rand_xoshiro::SplitMix64;
use rustdz::bulk::{Compressor, decompress};
use rustdz::parameters::{CParameter, Strategy};
use std::num::NonZeroU8;

fn fill_deterministic(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    let mut block = [0u8; 4096];
    for i in (0..4096).step_by(8) {
        let v = rng.next_u64();
        let r = (4096 - i).min(8);
        block[i..i + r].copy_from_slice(&v.to_le_bytes()[..r]);
    }
    let mut buf = Vec::with_capacity(n);
    let mut counter = 0u32;
    while buf.len() < n {
        let want = 4096usize.min(n - buf.len());
        buf.extend_from_slice(&block[..want]);
        if want >= 4 {
            let last = buf.len() - 1;
            buf[last - 3] = (counter & 0xFF) as u8;
            buf[last - 2] = ((counter >> 8) & 0xFF) as u8;
            buf[last - 1] = ((counter >> 16) & 0xFF) as u8;
            buf[last] = ((counter >> 24) & 0xFF) as u8;
        }
        counter += 1;
    }
    buf
}

fn fill_rng(rng: &mut SplitMix64, n: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    while buf.len() < n {
        buf.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    buf.truncate(n);
    buf
}

fn fill_repeat(n: usize) -> Vec<u8> {
    let pat = b"the quick brown fox jumps over the lazy dog\n";
    let mut buf = Vec::with_capacity(n);
    while buf.len() < n {
        buf.extend_from_slice(pat);
    }
    buf.truncate(n);
    buf
}

fn encode_with_dict(input: &[u8], dict: &[u8], w: u8, strategy: Strategy, ldm: bool) -> Vec<u8> {
    let mut compressor = Compressor::with_dictionary(3, dict).unwrap();
    compressor.window_log(NonZeroU8::new(w)).unwrap();
    compressor
        .set_parameter(CParameter::Strategy(strategy))
        .unwrap();
    if ldm {
        compressor
            .set_parameter(CParameter::EnableLongDistanceMatching(true))
            .unwrap();
    }
    compressor.compress(input).unwrap()
}

fn golden(name: &str) -> Vec<u8> {
    std::fs::read(format!("target/scratch-11.3.8.4/{name}")).unwrap()
}
fn golden_fmt(name: String) -> Vec<u8> {
    std::fs::read(format!("target/scratch-11.3.8.4/{name}")).unwrap()
}

#[test]
fn probe_btopt_6144_noldm() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let dict = fill_deterministic(&mut rng, 4096);
    let mut rng = SplitMix64::seed_from_u64(1);
    let mut input = fill_rng(&mut rng, 1024);
    input.extend_from_slice(&dict);
    let mut rng = SplitMix64::seed_from_u64(2);
    input.extend_from_slice(&fill_rng(&mut rng, 1024));
    let bytes = encode_with_dict(&input, &dict, 17, Strategy::BtOpt, false);
    assert_eq!(bytes, golden("probe-btopt-w17-6144-noldm.zst"));
    let mut d = rustdz::bulk::Decompressor::with_dictionary(&dict).unwrap();
    assert_eq!(d.decompress(&bytes, input.len()).unwrap(), input);
}

#[test]
fn probe_repeat_pattern() {
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let dict = fill_deterministic(&mut rng, 4096);
    for n in [8192usize, 16384, 32768] {
        let mut input = fill_repeat(n);
        input[4096..8192].copy_from_slice(&dict);
        let bytes = encode_with_dict(&input, &dict, 17, Strategy::DFast, false);
        assert_eq!(bytes, golden_fmt(format!("probe2-dfast-w17-{n}-noldm.zst")));
    }
}
