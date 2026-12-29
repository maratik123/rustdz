//! Compression internals: frame assembly, block encoding, match finding,
//! MT multi-job path, LDM, and strategy dispatch. [`encode_frame`] is the
//! core entry point; the public API surface lives in `bulk`/`stream`.

pub(crate) mod block;
pub(crate) mod consts;
mod frame;
pub(crate) mod fse;
pub(crate) mod hash_table;
pub(crate) mod histogram;
pub(crate) mod huffman;
pub mod incremental;
pub(crate) mod ldm;
pub(crate) mod mt;
pub(crate) mod params;
#[cfg(test)]
mod parity_fixtures;
pub mod sequences;
pub(crate) mod split;
pub(crate) mod split_plan;
pub(crate) mod strategy;

pub use frame::encode_frame;

pub(crate) use block::DEFAULT_MAX_BLOCK_SIZE;
pub use frame::FrameSettings;
#[cfg(test)]
pub(crate) use frame::encode_frame_with_settings;
pub(crate) use frame::{FrameCoreInput, dict_content_size, encode_frame_into_out};
pub use mt::WorkerCountMode;
pub use params::{CParams, MinMatch, ParamOverrides, params_for_level_and_size};
