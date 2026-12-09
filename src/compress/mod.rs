//! Compressor internals (Phase 3, scaffold).

// Phase 3 scaffold; tests are its consumers so far.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod block;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod frame;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod fse;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod hash_table;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod huffman;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod match_finding;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "scaffold for Phase 3; no product caller yet")
)]
mod sequences;
