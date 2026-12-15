//! Histogram-builder benchmark: old (plain loop) vs new (chunked, threshold=256) vs C reference port.
//! Fills: uniform random, all-one-byte, 90% dominant, two-byte alternation.
//! Also scans the chunk-vs-plain threshold at 128..2048 (grid; no bisection needed - flat region).

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use rand_xoshiro::Xoshiro256PlusPlus;
use rand_core::{Rng, SeedableRng};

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

/// REFERENCE: port of C HIST_count_parallel_wksp (4 intermediate tables, 16-byte stripes).
fn reference_histogram(data: &[u8]) -> [u32; 256] {
    let mut counting1 = [0u32; 256];
    let mut counting2 = [0u32; 256];
    let mut counting3 = [0u32; 256];
    let mut counting4 = [0u32; 256];
    let mut ip = data;
    while ip.len() >= 16 {
        for word_offset in (0..16).step_by(4) {
            let c = u32::from_ne_bytes([ip[word_offset], ip[word_offset + 1], ip[word_offset + 2], ip[word_offset + 3]]);
            counting1[(c & 0xff) as usize] += 1;
            counting2[((c >> 8) & 0xff) as usize] += 1;
            counting3[((c >> 16) & 0xff) as usize] += 1;
            counting4[(c >> 24) as usize] += 1;
        }
        ip = &ip[16..];
    }
    for &byte in ip {
        counting1[byte as usize] += 1;
    }
    let mut counts = [0u32; 256];
    for s in 0..256 {
        counts[s] = counting1[s] + counting2[s] + counting3[s] + counting4[s];
    }
    counts
}

fn fill_uniform(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len).map(|_| rng.next_u32() as u8).collect()
}

fn fill_one_byte(len: usize) -> Vec<u8> {
    vec![0u8; len]
}

fn fill_skewed(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len)
        .map(|_| if rng.next_u32() % 10 < 9 { 0 } else { rng.next_u32() as u8 })
        .collect()
}

fn fill_two_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| if i % 2 == 0 { 0 } else { 1 }).collect()
}

fn data_sets(len: usize) -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("uniform", fill_uniform(len, 0xdead_beef_cafe_f00d)),
        ("one_byte", fill_one_byte(len)),
        ("skewed_90pct", fill_skewed(len, 0x1234_5678_9abc_def0)),
        ("two_bytes", fill_two_bytes(len)),
    ]
}

fn bench_variants(c: &mut Criterion) {
    let sizes = [("64KiB", 64 * 1024), ("1MiB", 1024 * 1024), ("4MiB", 4 * 1024 * 1024)];
    let mut group = c.benchmark_group("histogram_variants");
    for (name, len) in sizes {
        for (fill, data) in data_sets(len) {
            group.bench_with_input(BenchmarkId::new("old", format!("{fill}/{name}")), &data, |b, data| {
                b.iter(|| old_histogram(data))
            });
            group.bench_with_input(BenchmarkId::new("new", format!("{fill}/{name}")), &data, |b, data| {
                b.iter(|| new_histogram(data, 256))
            });
            group.bench_with_input(BenchmarkId::new("reference", format!("{fill}/{name}")), &data, |b, data| {
                b.iter(|| reference_histogram(data))
            });
        }
    }
    group.finish();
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
