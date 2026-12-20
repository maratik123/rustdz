//! Workspace-reuse benchmark: one-shot `bulk::compress`/`bulk::decompress`
//! vs a reused `Compressor`/`Decompressor` calling the zero-allocation methods.
//!
//! Profiles: realistic structured pseudo-text payload (~2–4x compression ratio
//! at levels 3 and 9), 64 KiB and 512 KiB, measured via Criterion with
//! `Throughput::Bytes` reporting.

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use rand_core::{Rng, SeedableRng};
use rand_xoshiro::Xoshiro256PlusPlus;
use std::hint::black_box;
use std::time::Duration;

/// Structured pseudo-text records: title + payload + index + footer.
/// Deterministic (fixed seed), ~2–4x compression at levels 3 and 9.
fn make_payload(len: usize, seed: u64) -> Vec<u8> {
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
    let mut out = Vec::with_capacity(len);
    let mut rec_id: u64 = 0;
    while out.len() < len {
        let title = format!("RECORD-{rec_id:08} title=quickbrownfox ");
        out.extend_from_slice(title.as_bytes());
        let body_len = 64 + (rng.next_u32() as usize % 96);
        for _ in 0..body_len {
            let b = rng.next_u32();
            out.push(if b % 10 < 7 {
                ((b % 26) as u8) + b'a'
            } else {
                b.to_ne_bytes()[0]
            });
        }
        out.extend_from_slice(format!(" idx={rec_id} ").as_bytes());
        out.extend_from_slice(b"the quick brown fox jumps over the lazy dog.\n");
        rec_id += 1;
    }
    out.truncate(len);
    out
}

fn one_shot_compress(data: &[u8], level: i32) -> Vec<u8> {
    rustdz::bulk::compress(data, level).unwrap_or_default()
}

fn check_compressible(data: &[u8], level: i32) {
    let compressed = one_shot_compress(data, level);
    eprintln!(
        "workspace_reuse: L{level} {len} -> {c} bytes ({ratio}x)",
        len = data.len(),
        c = compressed.len(),
        ratio = data.len() / compressed.len()
    );
    assert!(
        compressed.len() > 100 && compressed.len() < data.len() * 9 / 10,
        "payload is not compressible enough (L{level}): {compressed_len}/{len}",
        compressed_len = compressed.len(),
        len = data.len()
    );
}

fn bench_compress(c: &mut Criterion, level: i32) {
    let sizes = [64usize * 1024, 512usize * 1024];
    let mut group = c.benchmark_group(format!("workspace_reuse_compress_l{level}"));
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.sample_size(30);

    for &len in &sizes {
        let data = make_payload(len, 0x1234_5678_9abc_def0);
        check_compressible(&data, level);
        group.throughput(Throughput::Bytes(len as u64));
        let id = format!("{len}");

        let mut c_once = rustdz::bulk::Compressor::new(level).unwrap_or_default();
        group.bench_with_input(BenchmarkId::new("one-shot", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_once.compress(data).unwrap_or_default());
            });
        });

        let mut c_reuse = rustdz::bulk::Compressor::new(level).unwrap_or_default();
        let mut dst = Vec::new();
        group.bench_with_input(BenchmarkId::new("into_vec", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_reuse.compress_into_vec(data, &mut dst).unwrap_or(0));
            });
        });

        let bounded_len = rustdz::compress_bound(len).unwrap_or_default();
        let mut slice = vec![0u8; bounded_len.max(len)];
        let mut c_slice = rustdz::bulk::Compressor::new(level).unwrap_or_default();
        group.bench_with_input(BenchmarkId::new("to_slice", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_slice.compress_to_slice(data, &mut slice).unwrap_or(0));
            });
        });
    }
    group.finish();
}

fn bench_decompress(c: &mut Criterion, level: i32) {
    let sizes = [64usize * 1024, 512usize * 1024];
    let mut group = c.benchmark_group(format!("workspace_reuse_decompress_l{level}"));
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.sample_size(30);

    for &len in &sizes {
        let data = make_payload(len, 0x1234_5678_9abc_def0);
        check_compressible(&data, level);
        let frame = one_shot_compress(&data, level);
        group.throughput(Throughput::Bytes(len as u64));
        let id = format!("{len}");

        let mut d_once = rustdz::bulk::Decompressor::default();
        group.bench_with_input(BenchmarkId::new("one-shot", &id), &frame, |b, frame| {
            b.iter(|| {
                black_box(d_once.decompress(frame, len).unwrap_or_default());
            });
        });

        let mut d_reuse = rustdz::bulk::Decompressor::default();
        let mut dst = Vec::new();
        group.bench_with_input(BenchmarkId::new("into_vec", &id), &frame, |b, frame| {
            b.iter(|| {
                black_box(d_reuse.decompress_into_vec(frame, &mut dst).unwrap_or(0));
            });
        });

        let mut slice = vec![0u8; len];
        let mut d_slice = rustdz::bulk::Decompressor::default();
        group.bench_with_input(BenchmarkId::new("to_slice", &id), &frame, |b, frame| {
            b.iter(|| {
                black_box(d_slice.decompress_to_slice(frame, &mut slice).unwrap_or(0));
            });
        });
    }
    group.finish();
}

fn benches_all(c: &mut Criterion) {
    bench_compress(c, 3);
    bench_compress(c, 9);
    bench_decompress(c, 3);
    bench_decompress(c, 9);
}

criterion_group!(benches, benches_all);
criterion_main!(benches);
