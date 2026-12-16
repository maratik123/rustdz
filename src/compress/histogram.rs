//! Literal-symbols histogram (mirrors C `HIST_countFast_wksp`).

pub(crate) fn histogram(data: &[u8]) -> [u32; 256] {
    // 4-way chunking adds ~25 ns fixed overhead (3 KiB memset + AVX2 merge).
    // Measured in benches/histogram.rs:
    // - mixed stream (128..1527 B text/code): 256 B gives peak speedup (-43% vs plain);
    // - skewed data: 2.6x-3.5x faster starting at 256 B;
    // - text/code: breaks even at ~384 B (~5% faster at 384 B, ~44% at 750 B);
    // - uniform noise: breaks even around ~2048 B, losing ~14-27 ns (< 35% at 256 B,
    //   ~5% at 1000 B) below that.
    // 256 B maximizes throughput on realistic compressible workloads while capping
    // worst-case incompressible overhead at ~27 ns.
    let (mut counts, data) = if data.len() >= 256 {
        let mut c = [[0u32; 4]; 256];

        let (chunks, remainder) = data.as_chunks::<8>();

        for chunk in chunks {
            let word = u64::from_ne_bytes(*chunk);

            c[(word & 0xff) as usize][0] += 1;
            c[((word >> 8) & 0xff) as usize][1] += 1;
            c[((word >> 16) & 0xff) as usize][2] += 1;
            c[((word >> 24) & 0xff) as usize][3] += 1;

            c[((word >> 32) & 0xff) as usize][0] += 1;
            c[((word >> 40) & 0xff) as usize][1] += 1;
            c[((word >> 48) & 0xff) as usize][2] += 1;
            c[(word >> 56) as usize][3] += 1;
        }

        (c.map(|c| c.iter().sum()), remainder)
    } else {
        ([0u32; 256], data)
    };

    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::histogram;
    use rand_core::{Rng, SeedableRng};
    use rand_xoshiro::Xoshiro256PlusPlus;

    fn baseline(data: &[u8]) -> [u32; 256] {
        let mut counts = [0u32; 256];
        for &byte in data {
            counts[byte as usize] += 1;
        }
        counts
    }

    fn random(len: usize, seed: u64) -> Vec<u8> {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
        (0..len)
            .map(|_| u8::try_from(rng.next_u32()).unwrap_or_default())
            .collect()
    }

    fn skewed(len: usize, dominant: u8, seed: u64) -> Vec<u8> {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
        (0..len)
            .map(|_| {
                if rng.next_u32() % 10 < 9 {
                    dominant
                } else {
                    u8::try_from(rng.next_u32()).unwrap_or_default()
                }
            })
            .collect()
    }

    #[test]
    fn empty_matches_baseline() {
        assert_eq!(histogram(&[]), baseline(&[]));
    }

    #[test]
    fn under_threshold_matches_baseline() {
        for len in [1, 2, 7, 100, 1023] {
            let data = random(len, 0x1000 + len as u64);
            assert_eq!(histogram(&data), baseline(&data), "len {len}");
        }
    }

    #[test]
    fn around_threshold_matches_baseline() {
        for len in [256, 257, 255, 264, 264 + 7, 511] {
            let data = random(len, 0x2000 + len as u64);
            assert_eq!(histogram(&data), baseline(&data), "len {len}");
        }
    }

    #[test]
    fn random_inputs_match_baseline() {
        for len in [10_000, 65_536, 1_000_000] {
            let data = random(len, 0x3000 + len as u64);
            assert_eq!(histogram(&data), baseline(&data), "len {len}");
        }
    }

    #[test]
    fn skewed_inputs_match_baseline() {
        for len in [256, 10_000, 1_000_000] {
            for dominant in [0u8, 1, 255] {
                // dominant byte seen ≥ 90% of the time (repeated-byte case)
                let data = skewed(len, dominant, 0x4000 + len as u64);
                assert_eq!(
                    histogram(&data),
                    baseline(&data),
                    "len {len} dominant {dominant}"
                );
            }
        }
    }

    #[test]
    fn all_same_byte_matches_baseline() {
        let data = vec![7u8; 1_000_000];
        assert_eq!(histogram(&data), baseline(&data));
    }

    #[test]
    fn remainder_is_counted() {
        // 256..=259 bytes land in the chunked path; last 7 bytes exercise the remainder loop.
        let data = random(256 + 7, 0x5000);
        assert_eq!(histogram(&data), baseline(&data));
    }
}
