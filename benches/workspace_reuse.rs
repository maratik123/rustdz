//! Workspace-reuse benchmark: one-shot `bulk::compress`/`bulk::decompress`
//! vs a reused `Compressor`/`Decompressor` calling the zero-allocation methods.
//!
//! Profiles:
//!   - `64 KiB` and `512 KiB` of deterministic text data.
//!
//! Each measurement re-uses the same `Compressor`/`Decompressor` and output
//! buffers across iterations, exercising the retained workspace + buffers.

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::time::Duration;

fn text_data(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| b"the quick brown fox jumps over the lazy dog. "[i % 45])
        .collect()
}

fn bench_compress(c: &mut Criterion) {
    let sizes = [64usize * 1024, 512usize * 1024];
    let mut group = c.benchmark_group("workspace_reuse_compress");
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.sample_size(30);

    for &len in &sizes {
        let data = text_data(len);
        let id = format!("{len}");

        let mut c_once = rustdz::bulk::Compressor::new(3).unwrap_or_default();
        group.bench_with_input(BenchmarkId::new("one-shot", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_once.compress(data).unwrap_or_default());
            });
        });

        let mut c_reuse = rustdz::bulk::Compressor::new(3).unwrap_or_default();
        let mut dst = Vec::new();
        group.bench_with_input(BenchmarkId::new("into_vec", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_reuse.compress_into_vec(data, &mut dst).unwrap_or(0));
            });
        });

        let bounded_len = rustdz::compress_bound(len).unwrap_or_default();
        let mut slice = vec![0u8; bounded_len.max(len)];
        let mut c_slice = rustdz::bulk::Compressor::new(3).unwrap_or_default();
        group.bench_with_input(BenchmarkId::new("to_slice", &id), &data, |b, data| {
            b.iter(|| {
                black_box(c_slice.compress_to_slice(data, &mut slice).unwrap_or(0));
            });
        });
    }
    group.finish();
}

fn bench_decompress(c: &mut Criterion) {
    let sizes = [64usize * 1024, 512usize * 1024];
    let mut group = c.benchmark_group("workspace_reuse_decompress");
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.sample_size(30);

    for &len in &sizes {
        let data = text_data(len);
        let frame = rustdz::bulk::compress(&data, 3).unwrap_or_default();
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

criterion_group!(benches, bench_compress, bench_decompress);
criterion_main!(benches);
