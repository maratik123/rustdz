//! Smoke test: ensures the deterministic datagen module compiles and the smoke helpers work.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
#[path = "common/datagen.rs"]
mod datagen;

#[test]
fn smoke() {
    let noise = datagen::noise_data(0.0, 1024);
    assert_eq!(noise.len(), 1024);
    let rep = datagen::repetition_data(1024);
    assert_eq!(rep.len(), 1024);
    let mixed = datagen::mixed_data(0.5, 4096);
    assert_eq!(mixed.len(), 4096);
    let samples = datagen::train_samples(4, 1024);
    assert_eq!(samples.len(), 4);
    assert!(samples.iter().all(|s| s.len() == 1024));
}
