//! Decompression.

pub mod block;
/// Literals section header parsing and raw/RLE literals decoding.
pub mod compressed;
pub(crate) mod frame;
pub mod fse;
pub mod huffman;
pub mod literals;
pub mod sequences;
