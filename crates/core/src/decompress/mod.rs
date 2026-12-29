//! Decompression.

pub mod block;
pub mod buffered;
/// Literals section header parsing and raw/RLE literals decoding.
pub mod compressed;
pub(crate) mod frame;
pub mod fse;
pub mod huffman;
pub mod incremental;
pub mod literals;
pub mod sequences;
