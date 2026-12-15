//! Deterministic in-memory test-data generator (`SplitMix64`, seed = 0x5EED).
//!
//! Generation model:
//! - P=0.0 — pure noise (Raw_Block-like data);
//! - P=1.0 — repetition (RLE_Block-like data);
//! - P=0.3..0.8 — mixed match distances, including long distances > 128 KiB (LDM-like).

#![allow(
    dead_code,
    reason = "shared helper; not every test target uses every generator"
)]

/// `SplitMix64` PRNG with fixed seed 0x5EED.
pub(crate) struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub(crate) fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    pub(crate) fn gen_range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + self.next_u32() % (hi - lo + 1)
    }
}

pub(crate) fn prng() -> SplitMix64 {
    SplitMix64::new(0x5EED)
}

/// P=0.0 — pure noise: every byte is PRNG-random (Raw_Block-like).
pub(crate) fn noise_data(_p: f64, len: usize) -> Vec<u8> {
    let mut g = prng();
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push((g.next_u64() & 0xFF) as u8);
    }
    out
}

/// P=1.0 — repetition: a single repeated byte (RLE_Block-like).
pub(crate) fn repetition_data(len: usize) -> Vec<u8> {
    let mut g = prng();
    let byte = (g.next_u64() & 0xFF) as u8;
    vec![byte; len]
}

/// P in 0.3..0.8 — mixed match distances, including long distances > 128 KiB (LDM-like).
pub(crate) fn mixed_data(_p_seed: f64, len: usize) -> Vec<u8> {
    let mut g = prng();
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let remaining = len - out.len();
        let r = g.next_u32() % 4;
        if r == 0 {
            // literal span
            let n = (g.gen_range(1, 32) as usize).min(remaining);
            for _ in 0..n {
                out.push((g.next_u64() & 0xFF) as u8);
            }
        } else if r == 1 || r == 2 {
            // short match (non-LDM)
            if out.is_empty() {
                out.push((g.next_u64() & 0xFF) as u8);
            } else {
                let dist = g.gen_range(1, u32::try_from(out.len()).unwrap_or(1)) as usize;
                let n = (g.gen_range(1, 64) as usize).min(remaining);
                for _ in 0..n {
                    out.push(out[out.len() - dist]);
                }
            }
        } else {
            // long match (LDM-like): repeat a distant span
            if out.len() > 128 * 1024 {
                let dist = g.gen_range(128 * 1024 + 1, 256 * 1024) as usize;
                let dist = dist.min(out.len());
                let n = (g.gen_range(1, 32) as usize).min(remaining);
                for _ in 0..n {
                    out.push(out[out.len() - dist]);
                }
            } else {
                let n = (g.gen_range(1, 32) as usize).min(remaining);
                for _ in 0..n {
                    out.push((g.next_u64() & 0xFF) as u8);
                }
            }
        }
    }
    out
}

/// LDM data: matches with distances > 128 KiB (only meaningful when data exceeds 128 KiB).
pub(crate) fn ldm_data(len: usize) -> Vec<u8> {
    let mut g = prng();
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let remaining = len - out.len();
        if out.len() > 128 * 1024 {
            let dist = g.gen_range(128 * 1024 + 1, 256 * 1024) as usize;
            let dist = dist.min(out.len());
            let n = (g.gen_range(1, 64) as usize).min(remaining);
            for _ in 0..n {
                out.push(out[out.len() - dist]);
            }
        } else {
            let n = (g.gen_range(1, 64) as usize).min(remaining);
            for _ in 0..n {
                out.push((g.next_u64() & 0xFF) as u8);
            }
        }
    }
    out
}

/// Deterministic sample buffers for `train_from_buffer`.
pub(crate) fn train_samples(num_samples: usize, sample_len: usize) -> Vec<Vec<u8>> {
    let mut g = prng();
    let mut out = Vec::with_capacity(num_samples);
    for _ in 0..num_samples {
        let mut buf = Vec::with_capacity(sample_len);
        while buf.len() < sample_len {
            let r = g.next_u32() % 4;
            if r < 2 {
                let n = (g.gen_range(1, 32) as usize).min(sample_len - buf.len());
                for _ in 0..n {
                    buf.push((g.next_u64() & 0xFF) as u8);
                }
            } else {
                let byte = (g.next_u64() & 0xFF) as u8;
                let n = (g.gen_range(1, 64) as usize).min(sample_len - buf.len());
                buf.extend(std::iter::repeat_n(byte, n));
            }
        }
        out.push(buf);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distinct_bytes(data: &[u8]) -> usize {
        let mut seen = [false; 256];
        for &b in data {
            seen[b as usize] = true;
        }
        seen.iter().filter(|&&s| s).count()
    }

    #[test]
    fn determinism() {
        assert_eq!(noise_data(0.0, 4096), noise_data(0.0, 4096));
        assert_eq!(repetition_data(4096), repetition_data(4096));
        assert_eq!(mixed_data(0.5, 4096), mixed_data(0.5, 4096));
        assert_eq!(ldm_data(4096), ldm_data(4096));
        let s1 = train_samples(8, 2048);
        let s2 = train_samples(8, 2048);
        assert_eq!(s1, s2);
    }

    #[test]
    fn noise_is_high_entropy() {
        let data = noise_data(0.0, 4096);
        assert!(
            distinct_bytes(&data) >= 200,
            "noise should use most distinct bytes"
        );
        let mut counts = [0u32; 256];
        for &b in &data {
            counts[b as usize] += 1;
        }
        let max = counts.iter().copied().max().unwrap();
        assert!(max < 4096 / 4, "noise should not have dominant byte");
    }

    #[test]
    fn repetition_is_low_entropy() {
        let data = repetition_data(4096);
        assert_eq!(distinct_bytes(&data), 1);
        assert!(data.iter().all(|&b| b == data[0]));
    }

    fn max_byte_count(data: &[u8]) -> u32 {
        let mut counts = [0u32; 256];
        for &b in data {
            counts[b as usize] += 1;
        }
        counts.iter().copied().max().unwrap()
    }

    #[test]
    fn mixed_and_ldm_entropy_between() {
        let mixed = mixed_data(0.5, 4096);
        let noise = noise_data(0.0, 4096);
        let rep = repetition_data(4096);
        // mixed sits between pure noise (uniform, low max count) and pure repetition
        assert!(distinct_bytes(&mixed) > distinct_bytes(&rep));
        assert!(max_byte_count(&mixed) > max_byte_count(&noise));
        let ldm = ldm_data(4096);
        assert_eq!(ldm.len(), 4096);
        assert!(distinct_bytes(&ldm) > distinct_bytes(&rep));
    }

    #[test]
    fn train_samples_shape() {
        let samples = train_samples(8, 2048);
        assert_eq!(samples.len(), 8);
        for s in &samples {
            assert_eq!(s.len(), 2048);
        }
    }
}
