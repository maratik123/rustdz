//! Compressor scaffold (Phase 3).
//!
//! Exposes a single provisional entry point, [`encode_frame`](crate::compress::encode_frame),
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
mod fse;
mod greedy;
mod hash_table;
mod huffman;
mod lazy;
mod lazy2;
mod match_finding;
mod params;
#[cfg(test)]
mod parity_fixtures;
mod sequences;

pub use frame::encode_frame;

pub(crate) use frame::FrameSettings;
pub(crate) use frame::encode_frame_with_settings;
