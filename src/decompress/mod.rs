//! Decompression.

pub mod block;
pub(crate) mod buffered;
/// Literals section header parsing and raw/RLE literals decoding.
pub mod compressed;
pub(crate) mod frame;
pub mod fse;
pub mod huffman;
pub(crate) mod incremental;
pub mod literals;
pub mod sequences;
