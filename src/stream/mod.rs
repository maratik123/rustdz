//! Compress and decompress Zstd streams.

pub mod read;
pub mod write;

pub mod functions;

pub use self::functions::{
    compress_file, compress_file_into, compress_sized, compress_sized_into, copy_decode,
    copy_encode, decode_all, decompressed_size, encode_all,
};
pub use self::read::Decoder;
pub use self::write::{AutoFinishEncoder, Encoder};

#[cfg(test)]
mod tests {
    // Compile-level wiring checks: the write-side Encoder must be reachable
    // via `stream::Encoder` (matching zstd-rs), and the read-side Encoder must
    // remain reachable via `stream::read::Encoder` (it is the Read-based
    // compressor, kept in the read side by design).

    fn write_encoder_type()
    -> std::marker::PhantomData<crate::stream::Encoder<'static, std::io::Cursor<Vec<u8>>>> {
        std::marker::PhantomData
    }

    fn read_encoder_type()
    -> std::marker::PhantomData<crate::stream::read::Encoder<'static, std::io::Cursor<Vec<u8>>>>
    {
        std::marker::PhantomData
    }

    #[test]
    fn write_encoder_is_reexported() {
        let _ = write_encoder_type();
    }

    #[test]
    fn read_encoder_stays_on_read_side() {
        let _ = read_encoder_type();
    }
}
