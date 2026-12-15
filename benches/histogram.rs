//! Histogram-builder benchmark: old (plain loop) vs new (chunked) vs reference (C HIST_count_parallel_wksp port).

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

/// NEW: current chunked variant from src/compress/histogram.rs (8-byte chunks, 4 tables).
fn new_histogram(mut data: &[u8]) -> [u32; 256] {
    let mut counts = [0u32; 256];
    if data.len() >= 1024 {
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
    // stripes of 16 bytes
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

fn make_data(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    (0..len).map(|_| rng.next_u32() as u8).collect()
}

fn bench_histogram(c: &mut Criterion) {
    let sizes = [("64KiB", 64 * 1024), ("1MiB", 1024 * 1024), ("4MiB", 4 * 1024 * 1024)];
    let mut group = c.benchmark_group("histogram");
    for (name, len) in sizes {
        let data = make_data(len, 0xdead_beef_cafe_f00d);
        group.bench_with_input(BenchmarkId::new("old", name), &data, |b, data| {
            b.iter(|| old_histogram(data))
        });
        group.bench_with_input(BenchmarkId::new("new", name), &data, |b, data| {
            b.iter(|| new_histogram(data))
        });
        group.bench_with_input(BenchmarkId::new("reference", name), &data, |b, data| {
            b.iter(|| reference_histogram(data))
        });
    }
    group.finish();
}

criterion_group!(benches, bench_histogram);
criterion_main!(benches);
