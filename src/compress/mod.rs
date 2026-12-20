//! Compressor scaffold (Phase 3).
//!
//! Exposes a single provisional entry point, [`encode_frame`],
//! used as the basis for the ported core tests. Not a stable public API — the
//! supported bulk/stream compression entry points land in Phase 3.2/3.3.

mod block;
mod frame;
pub(crate) mod fse;
pub(crate) mod hash_table;
mod histogram;
pub(crate) mod huffman;
pub(crate) mod ldm;
pub(crate) mod match_common;
pub(crate) mod match_finding;
pub(crate) mod mt;
pub(crate) mod params;
#[cfg(test)]
mod parity_fixtures;
pub(crate) mod sequences;
pub(crate) mod split;
pub(crate) mod split_plan;
pub(crate) mod strategy;

pub use frame::encode_frame;

pub(crate) use block::DEFAULT_MAX_BLOCK_SIZE;
pub(crate) use frame::FrameSettings;
pub(crate) use frame::encode_frame_into_buf;
pub(crate) use frame::encode_frame_with_settings;
#[cfg(feature = "parallel")]
pub(crate) use frame::{FrameCoreInput, encode_frame_into_out};
