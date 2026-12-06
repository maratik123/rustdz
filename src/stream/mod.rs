//! Compress and decompress Zstd streams.

pub mod read;
pub mod write;

mod functions;

pub use self::functions::{
    compress_file, compress_file_into, compress_sized, compress_sized_into, copy_decode,
    copy_encode, decode_all, decompressed_size, encode_all,
};
pub use self::read::Decoder;
pub use self::write::{AutoFinishEncoder, AutoFlushDecoder, Encoder};
