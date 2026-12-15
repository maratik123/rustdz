//! Compressor scaffold (Phase 3).
//!
//! Exposes a single provisional entry point, [`encode_frame`],
//! used as the basis for the ported core tests. Not a stable public API — the
//! supported bulk/stream compression entry points land in Phase 3.2/3.3.

mod block;
mod btlazy2;
mod btopt_finder;
mod btopt_price;
mod btopt_sequences;
mod double_fast;
mod fast;
mod frame;
pub(crate) mod fse;
mod greedy;
pub(crate) mod hash_table;
mod histogram;
pub(crate) mod huffman;
mod lazy;
mod lazy2;
#[expect(
    dead_code,
    reason = "gear hash infrastructure is scaffold; no enablement until 5.6.1.3 — see docs/5.6.1.1-gear-hash.md"
)]
pub(crate) mod ldm;
pub(crate) mod match_common;
pub(crate) mod match_finding;
pub(crate) mod mt;
pub(crate) mod params;
#[cfg(test)]
mod parity_fixtures;
pub(crate) mod sequences;
pub(crate) mod split;

pub use frame::encode_frame;

pub(crate) use block::DEFAULT_MAX_BLOCK_SIZE;
pub(crate) use frame::FrameSettings;
pub(crate) use frame::encode_frame_into_buf;
pub(crate) use frame::encode_frame_with_settings;
