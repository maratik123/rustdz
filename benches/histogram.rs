//! Histogram threshold tuning: plain single-loop vs 4-way chunked, both measured in Criterion.
//!
//! Profiles:
//!   - `text_code`: real source bytes (rotating histogram.rs), mild freq skew.
//!   - `skewed_90pct`: synthetic, 90% dominant byte + 10% noise (highly compressible).
//!   - `uniform`: synthetic, incompressible random noise (worst-case for 4-way at small sizes).
//!
//! NOTE: `histogram_plain` / `histogram_with_threshold` are faithful copies of the
//! reference implementations in src/compress/histogram.rs (not imported, since the
//! module is pub(crate)). The threshold in the source is read through the bench arg.

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::Xoshiro256PlusPlus;
use std::hint::black_box;
use std::time::Duration;

const CODE_SOURCE: &[u8] = include_bytes!("../src/compress/histogram.rs");

/// plain: single byte-at-a-time loop (pre-chunking variant).
fn histogram_plain(data: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    for &byte in data {
        counts[byte as usize] += 1;
    }
    counts
}

/// chunked (4-way) with configurable threshold; mirrors src/compress/histogram.rs.
fn histogram_with_threshold(mut data: &[u8], threshold: usize) -> [u32; 256] {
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

fn fill_text_code(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| CODE_SOURCE[i % CODE_SOURCE.len()])
        .collect()
}

fn fill_skewed_90pct(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len)
        .map(|_| {
            if rng.next_u32() % 10 < 9 {
                0
            } else {
                u8::try_from(rng.next_u32() >> 24).unwrap_or_default()
            }
        })
        .collect()
}

fn fill_uniform(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len)
        .map(|_| u8::try_from(rng.next_u32() >> 24).unwrap_or_default())
        .collect()
}

fn fill_profile(profile: &str, len: usize) -> Vec<u8> {
    match profile {
        "text_code" => fill_text_code(len),
        "skewed_90pct" => fill_skewed_90pct(len, 0x1234_5678_9abc_def0),
        _ => fill_uniform(len, 0xdead_beef_cafe_f00d),
    }
}

/// Build the 1000 chunks directly; avoids a shared buffer and any lifetime games.
fn build_mixed_chunks(seed: u64, n: usize) -> Vec<Vec<u8>> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    let mut chunks = Vec::with_capacity(n);
    for _ in 0..n {
        let len = 128 + (rng.next_u32() as usize % 1400); // 128..1527
        let start = (rng.next_u32() as usize) % CODE_SOURCE.len();
        let mut chunk = Vec::with_capacity(len);
        for i in 0..len {
            chunk.push(CODE_SOURCE[(start + i) % CODE_SOURCE.len()]);
        }
        chunks.push(chunk);
    }
    chunks
}

fn bench_threshold_point(c: &mut Criterion) {
    let sizes = [256usize, 384, 500, 750, 1000, 1500, 2048];
    let thresholds = [256usize, 500, 750, 1000, 1500];
    let profiles = ["text_code", "skewed_90pct", "uniform"];
    let mut group = c.benchmark_group("histogram_threshold_point");
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(2));
    group.sample_size(50);

    for &len in &sizes {
        for &profile in &profiles {
            let data = fill_profile(profile, len);
            let id = format!("{profile}/{len}");
            group.bench_with_input(BenchmarkId::new("plain", &id), &data, |b, data| {
                b.iter(|| histogram_plain(data));
            });
            for &threshold in &thresholds {
                group.bench_with_input(
                    BenchmarkId::new(format!("chunked t={threshold}"), &id),
                    &data,
                    |b, data| b.iter(|| histogram_with_threshold(data, threshold)),
                );
            }
        }
    }
    group.finish();
}

fn bench_mixed_stream(c: &mut Criterion) {
    let thresholds = [256usize, 500, 750, 1000, 1500];
    let chunks = build_mixed_chunks(0x9abc_def0_1234_5678, 1000);
    let total: usize = chunks.iter().map(Vec::len).sum();
    eprintln!(
        "mixed batch: {total} bytes in {} chunks, range {}..{}",
        chunks.len(),
        chunks.iter().map(Vec::len).min().unwrap_or(0),
        chunks.iter().map(Vec::len).max().unwrap_or(0)
    );

    let mut group = c.benchmark_group("histogram_mixed_stream");
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.sample_size(30);

    group.bench_with_input(
        BenchmarkId::new("plain", "1000 chunks"),
        &chunks,
        |b, chunks| {
            b.iter(|| {
                for chunk in chunks {
                    black_box(histogram_plain(chunk));
                }
            });
        },
    );
    for &threshold in &thresholds {
        group.bench_with_input(
            BenchmarkId::new(format!("chunked t={threshold}"), "1000 chunks"),
            &chunks,
            |b, chunks| {
                b.iter(|| {
                    for chunk in chunks {
                        black_box(histogram_with_threshold(chunk, threshold));
                    }
                });
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_threshold_point, bench_mixed_stream);
criterion_main!(benches);
