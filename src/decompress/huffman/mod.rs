//! Huffman decoding.

pub(crate) mod bit_reader;
pub(crate) mod decoder;
pub(crate) mod stream;

#[cfg(test)]
mod tests;

pub use bit_reader::{BitReader, StreamBitReader};
pub use decoder::{HuffmanDecoder, decode_stream_4};
pub use stream::decode_stream;
