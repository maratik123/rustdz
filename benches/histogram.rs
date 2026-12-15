//! Histogram-threshold bisect: old (plain loop) vs new (chunked, parametric threshold).
//! Fills: uniform random and 90% skewed. Grid over thresholds 128..2048 and sizes 256..8192.

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::Xoshiro256PlusPlus;

/// OLD: plain byte loop (pre-chunking variant).
fn old_histogram(data: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts
}

/// NEW: chunked variant from src/compress/histogram.rs; `threshold` selects when to chunk.
fn new_histogram(mut data: &[u8], threshold: usize) -> [u32; 256] {
    let mut counts = [0u32; 256];
    if data.len() >= threshold {
        let mut c = [[0u32; 256]; 3];
        let (chunks, remainder) = data.as_chunks::<8>();
        for chunk in chunks {
            let word = u64::from_ne_bytes(*chunk);
            counts[(word & 0xff) as usize] += 1;
            c[0][((word >> 8) & 0xff) as usize] += 1;
            c[1][((word >> 16) & 0xff) as usize] += 1;
            c[2][((word >> 24) & 0xff) as usize] += 1;
            counts[((word >> 32) & 0xff) as usize] += 1;
            c[0][((word >> 40) & 0xff) as usize] += 1;
            c[1][((word >> 48) & 0xff) as usize] += 1;
            c[2][(word >> 56) as usize] += 1;
        }
        for i in 0..256 {
            counts[i] += c[0][i] + c[1][i] + c[2][i];
        }
        data = remainder;
    }
    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts
}

fn fill_uniform(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len)
        .map(|_| u8::try_from(rng.next_u32()).unwrap_or_default())
        .collect()
}

fn fill_skewed(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len)
        .map(|_| {
            if rng.next_u32() % 10 < 9 {
                0
            } else {
                u8::try_from(rng.next_u32()).unwrap_or_default()
            }
        })
        .collect()
}

fn bench_threshold_bisect(c: &mut Criterion) {
    let thresholds = [128usize, 256, 512, 1024, 2048];
    let sizes = [256usize, 512, 1024, 2048, 4096, 8192];
    let mut group = c.benchmark_group("histogram_threshold_bisect");
    for fill in ["uniform", "skewed_90pct"] {
        for &len in &sizes {
            let data = if fill == "uniform" {
                fill_uniform(len, 0xdead_beef_cafe_f00d)
            } else {
                fill_skewed(len, 0x1234_5678_9abc_def0)
            };
            group.bench_with_input(
                BenchmarkId::new("old", format!("{fill}/{len}")),
                &data,
                |b, data| b.iter(|| old_histogram(data)),
            );
            for threshold in thresholds.iter().copied().filter(|&t| t <= len) {
                group.bench_with_input(
                    BenchmarkId::new(format!("new t={threshold}"), format!("{fill}/{len}")),
                    &data,
                    |b, data| b.iter(|| new_histogram(data, threshold)),
                );
            }
        }
    }
    group.finish();
}

criterion_group!(benches, bench_threshold_bisect);
criterion_main!(benches);
