//! Golden byte-exact proof for 13.2.2: the second MT frame on a reused
//! stream `Encoder` (`nbWorkers=1`).
//!
//! The fixture (`stream-mt-second-l5-w17-greedy-t1.zst`) is produced by the
//! C reference implementation (see `tests/data/scripts/generate-13-2.2.sh`):
//! two `ZSTD_e_end` frames on one `ZSTD_CCtx` (level 5, windowLog 17,
//! Greedy, `nbWorkers=1`) — first the repeating-sentence input, then the
//! deterministic-fill input. With one worker the pool holds a single
//! `CCtx`, so the second frame is deterministic. The Rust encoder's second
//! frame (first via `flush()`, second via `do_finish()`) must be
//! byte-identical. The salt advancement itself is pinned separately by the
//! pool-state assertions in `stream::write::tests` (this input's matches
//! do not expose the salt in the bytes, as in 2.1).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[cfg(feature = "parallel")]
#[test]
fn stream_mt_second_frame_nb_workers_1_byte_exact() {
    use rand_core::{Rng, SeedableRng};
    use rand_xoshiro::SplitMix64;
    use std::io::Write;
    use zstd::bulk::decompress;
    use zstd::parameters::{CParameter, Strategy};
    use zstd::stream::Encoder;
    use zstd::stream::EncoderParamsView;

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

    let mut data1 = Vec::new();
    while data1.len() < 600_000 {
        data1.extend_from_slice(b"the quick brown fox jumps over the lazy dog\n");
    }
    data1.truncate(600_000);
    let data2 = fill_deterministic(&mut SplitMix64::seed_from_u64(0x5EED), 600_000);
    let golden = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/data/audit/stream-mt-second-l5-w17-greedy-t1.zst"
    ));
    let mut buf = Vec::new();
    let mut enc = Encoder::new(&mut buf, 5).unwrap();
    enc.set_parameter(CParameter::WindowLog(17)).unwrap();
    enc.set_parameter(CParameter::Strategy(Strategy::Greedy))
        .unwrap();
    enc.multithread(Some(1));
    enc.write_all(&data1).unwrap();
    enc.flush().unwrap();
    let first_len = (**enc.get_ref()).len();
    enc.write_all(&data2).unwrap();
    enc.do_finish().unwrap();
    drop(enc);
    let second = &buf[first_len..];
    assert_eq!(
        second,
        golden,
        "stream-mt-second-l5-w17-greedy-t1.zst: got {} golden {}",
        second.len(),
        golden.len()
    );
    assert_eq!(decompress(golden, data2.len()).unwrap(), data2);
}
