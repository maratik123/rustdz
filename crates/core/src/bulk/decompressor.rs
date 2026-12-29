//! Bulk decompressor.

use crate::cancel::NeverCancelled;
use crate::decompress::frame::{
    DecoderPipeline, decompress_all_with_dict_into_workspace, total_decompressed_size, upper_bound,
    window_log_max_bytes,
};
use crate::dict::{DecoderDictionary, DictState, validate};
use crate::error::Error;
use crate::workspace::DecompressWorkspace;
use crate::write_buf::WriteBuf;
use std::borrow::Cow;
use std::num::NonZeroU8;

/// A bulk decompressor.
#[derive(Default)]
pub struct Decompressor<'a> {
    dictionary: Option<DictState<'a>>,
    window_log_max: Option<NonZeroU8>,
    magicbytes: Option<bool>,
    stable_out_buffer: bool,
    max_block_size: u32,
    workspace: DecompressWorkspace,
    scratch: Vec<u8>,
}

impl<'a> Decompressor<'a> {
    /// Creates a new zstd decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn new() -> Result<Self, Error> {
        Self::with_dictionary(&[])
    }

    /// Creates a new zstd decompressor, using the given dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(dictionary: &'a [u8]) -> Result<Self, Error> {
        let _ = validate(dictionary)?;
        Ok(Self {
            dictionary: Some(DictState::Raw(Cow::Borrowed(dictionary))),
            window_log_max: None,
            magicbytes: None,
            stable_out_buffer: false,
            max_block_size: 0,
            workspace: DecompressWorkspace::new(),
            scratch: Vec::new(),
        })
    }
}

impl Decompressor<'static> {
    /// Creates a new zstd decompressor, taking ownership of the dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_owned_dictionary(dictionary: Vec<u8>) -> Result<Self, Error> {
        let _ = validate(&dictionary)?;
        Ok(Self {
            dictionary: Some(DictState::Raw(Cow::Owned(dictionary))),
            window_log_max: None,
            magicbytes: None,
            stable_out_buffer: false,
            max_block_size: 0,
            workspace: DecompressWorkspace::new(),
            scratch: Vec::new(),
        })
    }
}

impl<'a> Decompressor<'a> {
    fn decode_to_scratch(&mut self, source: &[u8]) -> Result<(), Error> {
        decompress_all_with_dict_into_workspace(
            DecoderPipeline {
                data: source,
                single_frame: false,
                dict: self.dictionary.as_ref(),
                max_window_size: window_log_max_bytes(self.window_log_max),
                magicbytes: self.magicbytes,
                max_block_size: self.max_block_size,
                cancel: NeverCancelled,
            },
            &mut self.workspace,
            &mut self.scratch,
        )?;
        Ok(())
    }

    /// Creates a new decompressor using an existing `DecoderDictionary`.
    #[must_use]
    pub const fn with_prepared_dictionary<'b>(dictionary: &'a DecoderDictionary<'b>) -> Self
    where
        'b: 'a,
    {
        Self {
            dictionary: Some(DictState::DecoderPrepared(dictionary)),
            window_log_max: None,
            magicbytes: None,
            stable_out_buffer: false,
            max_block_size: 0,
            workspace: DecompressWorkspace::new(),
            scratch: Vec::new(),
        }
    }

    /// Changes the dictionary used by this decompressor.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn set_dictionary(&mut self, dictionary: &'a [u8]) -> Result<(), Error> {
        let _ = validate(dictionary)?;
        self.dictionary = Some(DictState::Raw(Cow::Borrowed(dictionary)));
        Ok(())
    }

    /// Changes the dictionary used by this decompressor.
    pub fn set_prepared_dictionary<'b>(&mut self, dictionary: &'a DecoderDictionary<'b>)
    where
        'b: 'a,
    {
        self.dictionary = Some(DictState::DecoderPrepared(dictionary));
    }

    /// Decompresses `source` into the caller-owned `dst`, reusing `dst.capacity()`
    /// and `self.workspace`.
    ///
    /// `dst` is cleared first; on success its length is the number of
    /// decompressed bytes. The same `dst` buffer may be reused across calls.
    ///
    /// # Errors
    ///
    /// Returns an error if the data is invalid.
    pub fn decompress_into_vec(
        &mut self,
        source: &[u8],
        dst: &mut Vec<u8>,
    ) -> Result<usize, Error> {
        dst.clear();
        decompress_all_with_dict_into_workspace(
            DecoderPipeline {
                data: source,
                single_frame: false,
                dict: self.dictionary.as_ref(),
                max_window_size: window_log_max_bytes(self.window_log_max),
                magicbytes: self.magicbytes,
                max_block_size: self.max_block_size,
                cancel: NeverCancelled,
            },
            &mut self.workspace,
            dst,
        )?;
        Ok(dst.len())
    }

    /// Decompresses `source` into the provided slice.
    ///
    /// # Errors
    ///
    /// Returns `Error::DestinationTooSmall` if `dst` is too small, or an error
    /// if the data is invalid.
    pub fn decompress_to_slice(&mut self, source: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        self.decode_to_scratch(source)?;
        if dst.len() < self.scratch.len() {
            return Err(Error::DestinationTooSmall);
        }
        dst[..self.scratch.len()].copy_from_slice(&self.scratch);
        Ok(self.scratch.len())
    }

    /// Decompresses a single block of data to the given destination buffer.
    ///
    /// Returns the number of bytes written.
    ///
    /// **Eager two-pass:** the whole frame is decoded into an internal `Vec`
    /// first, then copied into `destination`. This is not a streaming decode
    /// (Phase 5); no single-pass into `destination` exists yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination buffer is too small or the data is invalid.
    pub fn decompress_to_buffer<C: WriteBuf + ?Sized>(
        &mut self,
        source: &[u8],
        destination: &mut C,
    ) -> Result<usize, Error> {
        // Fail fast on an undersized destination when the exact size is known
        // (all frames record their content size); otherwise fall back to the
        // eager decode.
        if let Some(exact) = total_decompressed_size(source, self.magicbytes)
            && exact > destination.capacity() as u64
        {
            return Err(Error::DestinationTooSmall);
        }
        self.decode_to_scratch(source)?;
        destination.write_bytes(0, &self.scratch)?;
        Ok(self.scratch.len())
    }

    /// Decompresses a block of data and returns the decompressed result.
    ///
    /// The decompressed data should be at most `capacity` bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the data exceeds `capacity` or is invalid.
    pub fn decompress(&mut self, data: &[u8], capacity: usize) -> Result<Vec<u8>, Error> {
        // Fail fast when the exact size is known and exceeds capacity;
        // otherwise decode and check capacity. The output buffer is
        // allocated up front (or the allocation fails), so an impossible
        // capacity errors before any decoding.
        let exact = total_decompressed_size(data, self.magicbytes);
        let needed = match exact {
            Some(n) if n > capacity as u64 => return Err(Error::DestinationTooSmall),
            Some(n) => usize::try_from(n).map_err(|_| Error::DestinationTooSmall)?,
            None => capacity,
        };
        let mut out_vec: Vec<u8> = Vec::new();
        out_vec
            .try_reserve_exact(needed)
            .map_err(Error::OutOfMemory)?;
        self.decode_to_scratch(data)?;
        if self.scratch.len() > capacity {
            return Err(Error::DestinationTooSmall);
        }
        out_vec.extend_from_slice(&self.scratch);
        Ok(out_vec)
    }

    /// Sets a decompression parameter for this decompressor.
    ///
    /// Applied parameters: `WindowLogMax` (stored; decompression is eager and
    /// enforces the bound at decompress time), `MaxBlockSize` (stored;
    /// enforced at decompress time) and `Format` (magicbytes expectation).
    /// All variants are applied.
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range or not implemented.
    pub const fn set_parameter(
        &mut self,
        parameter: crate::parameters::DParameter,
    ) -> Result<(), Error> {
        crate::stream::apply_dparam_to(
            &mut self.window_log_max,
            &mut self.magicbytes,
            &mut self.stable_out_buffer,
            &mut self.max_block_size,
            parameter,
        )
    }

    /// Gets an upper bound on the decompressed size of data, if available.
    ///
    /// Each frame contributes its recorded content size when it records one,
    /// otherwise the sum of its block regenerated sizes (literals regenerated
    /// size for compressed blocks). For compressed blocks this is the literal
    /// count before sequence expansion, so it is not a guaranteed upper bound —
    /// do not use it to size a destination without a recorded content size.
    /// Returns `None` when a recorded size is reserved or the total exceeds
    /// the largest representable bound.
    #[must_use]
    pub fn upper_bound(data: &[u8]) -> Option<usize> {
        upper_bound(data, None)
    }

    /// Sets the maximum back-reference distance.
    ///
    /// Stored; enforcement happens at decompress time.
    ///
    /// # Errors
    ///
    /// Returns an error if the log distance is out of range.
    pub const fn window_log_max(&mut self, log_distance: Option<NonZeroU8>) -> Result<(), Error> {
        use crate::stream;
        stream::set_window_log_max(&mut self.window_log_max, log_distance)
    }

    /// Enables or disables expecting the 4-byte magic header.
    ///
    /// `true` requires the frame's magic header; `false` expects a magicless
    /// frame (magic-bearing input is rejected). By default, (neither set) both
    /// are accepted.
    pub const fn include_magicbytes(&mut self, include_magicbytes: bool) {
        self.magicbytes = Some(include_magicbytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decompress::fse::FseDecoder;
    use crate::format::header::FrameHeader;
    use crate::format::header::write::write_header;
    use crate::format::magic::write_magic;
    use crate::test_util::{
        block_header, compressed_frame, raw_frame, repeating_text_data, rle_frame, skippable_frame,
    };
    use std::assert_matches;

    fn default_decoders() -> (FseDecoder, FseDecoder, FseDecoder) {
        use crate::decompress::sequences::{LITERALS_CONFIG, MATCH_CONFIG, OFFSETS_CONFIG};

        let literals_decoder = FseDecoder::new_with_base(
            LITERALS_CONFIG.default_log,
            35,
            LITERALS_CONFIG.default_norm,
            LITERALS_CONFIG.base,
            LITERALS_CONFIG.bits,
        )
        .unwrap();
        let offsets_decoder = FseDecoder::new_with_base(
            OFFSETS_CONFIG.default_log,
            28,
            OFFSETS_CONFIG.default_norm,
            &OFFSETS_CONFIG.base[..29],
            &OFFSETS_CONFIG.bits[..29],
        )
        .unwrap();
        let match_decoder = FseDecoder::new_with_base(
            MATCH_CONFIG.default_log,
            52,
            MATCH_CONFIG.default_norm,
            MATCH_CONFIG.base,
            MATCH_CONFIG.bits,
        )
        .unwrap();
        (literals_decoder, offsets_decoder, match_decoder)
    }

    fn state_for(decoder: &FseDecoder, symbol: u8) -> usize {
        decoder
            .table
            .iter()
            .position(|c| c.symbol == symbol)
            .unwrap()
    }

    // Packs `extra` (bits, value) inserted below the match state into the
    // bitstream layout: offset extras, match (6), offset (5), literals (6),
    // end mark (1). Returns the packed bytes.
    fn packed_bitstream(
        lit_state: usize,
        off_state: usize,
        match_state: usize,
        extra: Option<(u32, u32)>,
    ) -> Vec<u8> {
        let mut container: u64 = 0;
        let mut bit_pos = 0u32;
        if let Some((bits, val)) = extra {
            container |= u64::from(val) << bit_pos;
            bit_pos += bits;
        }
        container |= u64::from(u32::try_from(match_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= u64::from(u32::try_from(off_state).unwrap()) << bit_pos;
        bit_pos += 5;
        container |= u64::from(u32::try_from(lit_state).unwrap()) << bit_pos;
        bit_pos += 6;
        container |= 1u64 << bit_pos;
        bit_pos += 1;
        let mut bytes = Vec::new();
        for i in 0..bit_pos.div_ceil(8) {
            bytes.push(u8::try_from((container >> (i * 8)) & 0xFF).unwrap());
        }
        bytes
    }

    #[test]
    fn new_decompresses_without_dictionary() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, 11).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn new_matches_with_dictionary_empty_roundtrip() {
        use crate::bulk::Compressor;
        let data = b"hello via new".to_vec();
        let mut c = Compressor::new(3).unwrap();
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::new().unwrap();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
        let mut d_empty = Decompressor::with_dictionary(&[]).unwrap();
        let out_empty = d_empty.decompress(&frame, data.len()).unwrap();
        assert_eq!(out_empty, data);
    }

    #[test]
    fn with_owned_dictionary_roundtrip() {
        use crate::bulk::Compressor;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut c = Compressor::with_dictionary(3, dict).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::with_owned_dictionary(dict.to_vec()).unwrap();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn with_owned_dictionary_empty_decompresses() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::with_owned_dictionary(Vec::new()).unwrap();
        let out = d.decompress(&frame, 11).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn empty_frame_decompresses_to_empty() {
        let frame = raw_frame(&[], false);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 0).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn literals_frame_decompresses() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 11).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn repeat_block_decompresses() {
        let frame = rle_frame(0xAB, 7);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 7).unwrap();
        assert_eq!(out, vec![0xAB; 7]);
    }

    #[test]
    fn checksum_round_trip_ok() {
        let frame = raw_frame(b"checksum me", true);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 12).unwrap();
        assert_eq!(out, b"checksum me");
    }

    #[test]
    fn checksum_mismatch_errors() {
        let mut frame = raw_frame(b"checksum me", true);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let mut d = Decompressor::default();
        assert_matches!(d.decompress(&frame, 12), Err(_));
    }

    #[test]
    fn include_magicbytes_false_roundtrip() {
        use crate::bulk::Compressor;
        let data = b"hello magicless world".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(&data).unwrap();
        assert!(!frame.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]));
        let mut d = Decompressor::default();
        d.include_magicbytes(false);
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn include_magicbytes_true_rejects_magicless_frame() {
        use crate::bulk::Compressor;
        let data = b"hello magicless world".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        d.include_magicbytes(true);
        assert_matches!(d.decompress(&frame, data.len()), Err(_));
    }

    #[test]
    fn include_magicbytes_false_rejects_magic_bearing_frame() {
        use crate::bulk::Compressor;
        let data = b"hello magicless world".to_vec();
        let mut c = Compressor::new(3).unwrap();
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        d.include_magicbytes(false);
        assert_matches!(d.decompress(&frame, data.len()), Err(_));
    }

    #[test]
    fn default_accepts_magicless_frame() {
        use crate::bulk::Compressor;
        let data = b"hello magicless world".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_parameter_format_magicless_applied() {
        use crate::bulk::Compressor;
        let data = b"format magicless".to_vec();
        let mut c = Compressor::new(3).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(&data).unwrap();
        let mut d = Decompressor::default();
        d.set_parameter(crate::parameters::DParameter::Format(
            crate::parameters::FrameFormat::Magicless,
        ))
        .unwrap();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn include_magicbytes_applied_with_dictionary() {
        use crate::bulk::Compressor;
        let dict_bytes = crate::dict::valid_full_dict(0x1234_5678, b"shared dictionary content");
        let mut c = Compressor::with_dictionary(3, &dict_bytes).unwrap();
        c.include_magicbytes(false);
        let frame = c.compress(b"hello").unwrap();
        let mut d = Decompressor::with_dictionary(&dict_bytes).unwrap();
        d.include_magicbytes(false);
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"hello");
    }

    #[test]
    fn skippable_frame_is_skipped() {
        let mut data = skippable_frame(b"ignored");
        data.extend_from_slice(&raw_frame(b"real", false));
        let mut d = Decompressor::default();
        let out = d.decompress(&data, 4).unwrap();
        assert_eq!(out, b"real");
    }

    #[test]
    fn upper_bound_sums_content_sizes() {
        let mut data = raw_frame(b"hello", false);
        data.extend_from_slice(&raw_frame(b"world", false));
        assert_eq!(Decompressor::upper_bound(&data), Some(10));
    }

    #[test]
    fn upper_bound_sums_raw_block_sizes_without_content_size() {
        // non-single-segment frame with unknown size; a raw block's regenerated
        // size equals its block size
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out.extend_from_slice(&block_header(true, 0, 3));
        out.extend_from_slice(b"abc");
        assert_eq!(Decompressor::upper_bound(&out), Some(3));
    }

    #[test]
    fn upper_bound_compressed_block_uses_regenerated_literals_size() {
        // non-single-segment frame, no content size, compressed block with RLE literals:
        // regenerated size (30) exceeds compressed size (3)
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out.extend_from_slice(&block_header(true, 2, 3));
        // literals header: kind=1 (RLE), size_format=0, size=30
        out.push((30u8 << 3) | 1);
        out.push(0xAB);
        out.push(0x00); // no sequences
        assert_eq!(Decompressor::upper_bound(&out), Some(30));
    }

    #[test]
    fn decompress_to_buffer_fails_fast_on_undersized_destination() {
        // exact size known from the recorded content size; destination too small
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::default();
        let mut dest = [0u8; 5];
        let err = d.decompress_to_buffer(&frame, &mut dest).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");
    }

    #[test]
    fn decompress_to_buffer_copies_into_exact_destination() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::default();
        let mut dest = [0u8; 11];
        let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, 11);
        assert_eq!(&dest, b"hello world");
    }

    #[test]
    fn set_parameter_window_log_max_ok_and_out_of_range_rejected() {
        let mut d = Decompressor::default();
        d.set_parameter(crate::parameters::DParameter::WindowLogMax(12))
            .unwrap();
        d.set_parameter(crate::parameters::DParameter::WindowLogMax(0))
            .unwrap();
        let err = d
            .set_parameter(crate::parameters::DParameter::WindowLogMax(32))
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid argument: invalid window log max");
    }

    fn window_frame(window_size: u64) -> Vec<u8> {
        let header = FrameHeader {
            window_size,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut frame = Vec::new();
        write_magic(&mut frame);
        write_header(&header, &mut frame).unwrap();
        frame.extend_from_slice(&block_header(true, 0, 11));
        frame.extend_from_slice(b"hello world");
        frame
    }

    #[test]
    fn set_parameter_window_log_max_zero_maps_to_27() {
        let mut d = Decompressor::default();
        d.set_parameter(crate::parameters::DParameter::WindowLogMax(0))
            .unwrap();
        // window 1<<27 fits the 27 bound
        let out = d.decompress(&window_frame(1 << 27), 11).unwrap();
        assert_eq!(out, b"hello world");
        // window 1<<28 exceeds the 27 bound
        let err = d.decompress(&window_frame(1 << 28), 11).unwrap_err();
        assert_eq!(err.to_string(), "invalid frame header");
    }

    #[test]
    fn default_window_log_max_unbounded_bulk() {
        // Bulk default stays None: a 1<<28 window frame decodes without
        // any WindowLogMax being set.
        let mut d = Decompressor::default();
        let out = d.decompress(&window_frame(1 << 28), 11).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn window_log_max_ok_and_enforced_at_decompress_time() {
        // non-single-segment frame with window_size 1024 (window log 10)
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut frame = Vec::new();
        write_magic(&mut frame);
        write_header(&header, &mut frame).unwrap();
        frame.extend_from_slice(&block_header(true, 0, 11));
        frame.extend_from_slice(b"hello world");
        let mut d = Decompressor::default();
        // bound 10: 1<<10 = 1024, frame window 1024 fits
        d.window_log_max(Some(NonZeroU8::new(10).unwrap())).unwrap();
        let out = d.decompress(&frame, 11).unwrap();
        assert_eq!(out, b"hello world");
        // bound 9: window 1024 exceeds 512 -> error
        let mut d2 = Decompressor::default();
        d2.window_log_max(Some(NonZeroU8::new(9).unwrap())).unwrap();
        let err = d2.decompress(&frame, 11).unwrap_err();
        assert_eq!(err.to_string(), "invalid frame header");
    }

    #[test]
    fn compressed_frame_upper_bound_uses_regenerated_literals_size() {
        // compressed frame records no decompressed size; bound is the literals
        // regenerated size (5), not the raw compressed size
        let frame = compressed_frame(b"hello");
        assert_eq!(Decompressor::upper_bound(&frame), Some(5));
    }

    #[test]
    fn decompress_rejects_capacity_below_exact_size() {
        // exact size known up front; capacity too small must fail before decoding
        let frame = raw_frame(b"hello world", false);
        let mut d = Decompressor::default();
        let err = d.decompress(&frame, 5).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");
    }

    #[test]
    fn compressed_frame_with_zero_sequences_decompresses() {
        let frame = compressed_frame(b"hello");
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"hello");
    }

    #[test]
    fn decompress_into_vec_roundtrips_single_and_multi_block() {
        let data_64k = repeating_text_data(64 * 1024);
        let data_300k = repeating_text_data(300 * 1024);
        let mut c = crate::bulk::Compressor::new(3).unwrap();
        let frame_small = c.compress_into_vec(&data_64k, &mut Vec::new()).unwrap();
        let mut frame = Vec::new();
        c.compress_into_vec(&data_64k, &mut frame).unwrap();
        assert!(frame_small > 0);
        let mut out = Vec::new();
        let mut d = Decompressor::default();
        let n = d.decompress_into_vec(&frame, &mut out).unwrap();
        assert_eq!(n, data_64k.len());
        assert_eq!(out, data_64k);

        c.compress_into_vec(&data_300k, &mut frame).unwrap();
        let mut out2 = Vec::new();
        d.decompress_into_vec(&frame, &mut out2).unwrap();
        assert_eq!(out2, data_300k);
    }

    #[test]
    fn decompress_into_vec_retains_dst_capacity_across_calls() {
        let data = repeating_text_data(64 * 1024);
        let mut c = crate::bulk::Compressor::new(3).unwrap();
        let mut frame = Vec::new();
        c.compress_into_vec(&data, &mut frame).unwrap();
        let mut out = Vec::new();
        let mut d = Decompressor::default();
        d.decompress_into_vec(&frame, &mut out).unwrap();
        let cap = out.capacity();
        assert!(cap > 0);
        d.decompress_into_vec(&frame, &mut out).unwrap();
        assert!(out.capacity() >= cap);
    }

    #[test]
    fn decompress_to_slice_exact_fit_and_undersized() {
        let data = repeating_text_data(64 * 1024);
        let mut c = crate::bulk::Compressor::new(3).unwrap();
        let mut frame = Vec::new();
        c.compress_into_vec(&data, &mut frame).unwrap();
        let mut d = Decompressor::default();

        let mut dst = vec![0u8; data.len()];
        let written = d.decompress_to_slice(&frame, &mut dst).unwrap();
        assert_eq!(written, data.len());
        assert_eq!(dst, data);

        let mut small = vec![0u8; data.len() - 1];
        let err = d.decompress_to_slice(&frame, &mut small).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");

        let mut tiny = [0u8; 1];
        let err = d.decompress_to_slice(&frame, &mut tiny).unwrap_err();
        assert_eq!(err.to_string(), "destination buffer is too small");
    }

    #[test]
    fn decompress_into_vec_clears_dst_before_decode() {
        let data = repeating_text_data(4096);
        let mut c = crate::bulk::Compressor::new(3).unwrap();
        let mut frame = Vec::new();
        c.compress_into_vec(&data, &mut frame).unwrap();
        let mut out = vec![0xffu8; 100];
        Decompressor::default()
            .decompress_into_vec(&frame, &mut out)
            .unwrap();
        assert_eq!(out, data);
    }

    fn compressed_frame_with_sequences(
        _content: &[u8],
        literals: &[u8],
        sequences_bitstream: &[u8],
    ) -> Vec<u8> {
        // compressed block: literals header (1) + literals + seq count + modes + bitstream
        let header = FrameHeader {
            window_size: 1024,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(literals.len() + sequences_bitstream.len() + 3).unwrap(),
        ));
        // raw literals header: 2 bits type (0) + 2 bits size_format (0) + 5 bits size
        let v = u32::try_from(literals.len()).unwrap() << 3;
        out.push(u8::try_from(v).unwrap());
        out.extend_from_slice(literals);
        out.push(1); // 1 sequence
        out.push(0x00); // predefined modes
        out.extend_from_slice(sequences_bitstream);
        out
    }

    #[test]
    fn compressed_frame_with_sequences_decompresses() {
        let (literals_decoder, offsets_decoder, match_decoder) = default_decoders();
        // literals_length=2 (code 2), offset=1 (symbol 2, base 1 + 0 extra), match_length=3 (code 0)
        let lit_state = state_for(&literals_decoder, 2);
        let off_state = state_for(&offsets_decoder, 2);
        let match_state = state_for(&match_decoder, 0);

        // 1 sequence: literals_length=2 (code 2), offset=1 (symbol 2, base 1 + 0 extra), match_length=3 (code 0).
        // Bitstream layout (low address -> high): offset extras (2), match state (6),
        // offset state (5), literals state (6), end mark (1).
        let bytes = packed_bitstream(lit_state, off_state, match_state, Some((2, 0)));

        // literals "ab", sequence copies 3 bytes from offset 1 -> "abbbb"
        let frame = compressed_frame_with_sequences(b"abbbb", b"ab", &bytes);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"abbbb");
    }

    #[test]
    fn compressed_frame_with_repeat_code_sequence_decompresses() {
        let (literals_decoder, offsets_decoder, match_decoder) = default_decoders();
        // literals_length=2 (code 2), offset=RO1=1 (repeat code 1), match_length=3 (code 0)
        let lit_state = state_for(&literals_decoder, 2);
        let off_state = state_for(&offsets_decoder, 0);
        let match_state = state_for(&match_decoder, 0);

        // Bitstream layout (low address -> high): offset extras (0), match state (6),
        // offset state (5), literals state (6), end mark (1).
        let bytes = packed_bitstream(lit_state, off_state, match_state, None);

        // literals "ab", repeat code 1 -> offset 1, match 3 -> "abbbb"
        let frame = compressed_frame_with_sequences(b"abbbb", b"ab", &bytes);
        let mut d = Decompressor::default();
        let out = d.decompress(&frame, 5).unwrap();
        assert_eq!(out, b"abbbb");
    }

    #[test]
    fn frame_without_last_block_errors() {
        let mut frame = raw_frame(b"hello", false);
        // flip the last-block flag off (byte 0 of the block header: flag is bit 0)
        // magic (4) + header (2) = 6; block header is the 3 bytes at index 6
        frame[6] &= !1;
        let mut d = Decompressor::default();
        assert_matches!(d.decompress(&frame, 5), Err(_));
    }

    #[test]
    fn compressed_frame_with_malformed_sequences_errors() {
        let mut frame = compressed_frame(b"hello");
        // change the sequences header byte from 0 to 1 (1 sequence) with no bitstream
        let n = frame.len();
        frame[n - 1] = 1;
        let mut d = Decompressor::default();
        assert_matches!(d.decompress(&frame, 5), Err(_));
    }

    #[test]
    fn decompress_to_buffer_writes_and_returns_len() {
        let frame = raw_frame(b"buf", false);
        let mut d = Decompressor::default();
        let mut dest = vec![0u8; 8];
        let n = d.decompress_to_buffer(&frame, &mut dest).unwrap();
        assert_eq!(n, 3);
        assert_eq!(&dest[..n], b"buf");
    }

    #[test]
    fn raw_dict_roundtrip_via_public_api() {
        use crate::bulk::Compressor;
        use crate::dict::EncoderDictionary;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let mut c = Compressor::with_dictionary(3, dict).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::with_dictionary(dict).unwrap();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
        assert_matches!(EncoderDictionary::try_new(dict, 3), Ok(_));
    }

    #[test]
    fn full_dict_roundtrip_via_public_api() {
        use crate::bulk::Compressor;
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let enc = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let dec = DecoderDictionary::try_copy(&bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut c = Compressor::with_prepared_dictionary(&enc).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&dec);
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn mismatching_full_dict_errors() {
        use crate::bulk::Compressor;
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let enc = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let mut wrong_bytes = bytes.clone();
        wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        let wrong_enc = EncoderDictionary::try_copy(&wrong_bytes, 3).unwrap();
        let wrong_dec = DecoderDictionary::try_copy(&wrong_bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut c = Compressor::with_prepared_dictionary(&enc).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&wrong_dec);
        assert_matches!(d.decompress(&frame, data.len()), Err(_));
        assert!(wrong_enc.level() >= 0);
    }

    #[test]
    fn set_dictionary_and_decompress_roundtrip() {
        use crate::bulk::Compressor;
        let dict = b"raw dictionary prefix that appears in the data too";
        let data = b"raw dictionary prefix that appears in the data too";
        let mut c = Compressor::with_dictionary(3, dict).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::default();
        d.set_dictionary(dict).unwrap();
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn set_prepared_dictionary_and_decompress_roundtrip() {
        use crate::bulk::Compressor;
        use crate::dict::{DecoderDictionary, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let enc = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let dec = DecoderDictionary::try_copy(&bytes).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let mut c = Compressor::with_prepared_dictionary(&enc).unwrap();
        let frame = c.compress(data).unwrap();
        let mut d = Decompressor::default();
        d.set_prepared_dictionary(&dec);
        let out = d.decompress(&frame, data.len()).unwrap();
        assert_eq!(out, data);
    }

    // FUZ-style dict (id 1, reps 4/4/4, content A*16).
    fn fuz_dict_bytes() -> Vec<u8> {
        let mut d = vec![
            0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4,
            0, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
        ];
        d.extend_from_slice(&[0x41; 16]);
        d
    }

    #[test]
    fn prepared_dict_first_block_rep_uses_dict_reps() {
        use crate::dict::DecoderDictionary;
        // Dict reps give XAAAXAAAX; REP_START[0]=1 would give XXXXXXXXX.
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
        frame.extend_from_slice(&[
            0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
        ]);
        let bytes = fuz_dict_bytes();
        let dict = DecoderDictionary::try_new(&bytes).unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&dict);
        let out = d.decompress(&frame, 9).unwrap();
        assert_eq!(out, b"XAAAXAAAX");
    }

    #[test]
    fn prepared_dict_first_block_treeless_uses_dict_huffman() {
        use crate::dict::DecoderDictionary;
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
        frame.extend_from_slice(&[0x2d, 0x00, 0x00, 0x13, 0x40, 0x00, 0x03, 0x00]);
        let bytes = fuz_dict_bytes();
        let dict = DecoderDictionary::try_new(&bytes).unwrap();
        let mut d = Decompressor::with_prepared_dictionary(&dict);
        let out = d.decompress(&frame, 1).unwrap();
        assert_eq!(out, vec![1]);
    }

    #[test]
    fn set_parameter_max_block_size_bounds() {
        let mut d = Decompressor::default();
        assert_matches!(
            d.set_parameter(crate::parameters::DParameter::MaxBlockSize(0)),
            Ok(())
        );
        assert_matches!(
            d.set_parameter(crate::parameters::DParameter::MaxBlockSize(1024)),
            Ok(())
        );
        assert_matches!(
            d.set_parameter(crate::parameters::DParameter::MaxBlockSize(131_072)),
            Ok(())
        );
        assert_matches!(
            d.set_parameter(crate::parameters::DParameter::MaxBlockSize(1023)),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: max block size out of bounds"
        );
        assert_matches!(
            d.set_parameter(crate::parameters::DParameter::MaxBlockSize(131_073)),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: max block size out of bounds"
        );
    }

    #[test]
    fn max_block_size_rejects_block_over_cap_and_accepts_capped() {
        use crate::bulk::Compressor;
        let data = repeating_text_data(5_000);
        let default_frame = Compressor::new(3).unwrap().compress(&data).unwrap();
        let mut capped_compressor = Compressor::new(3).unwrap();
        capped_compressor
            .set_parameter(crate::parameters::CParameter::MaxBlockSize(1024))
            .unwrap();
        let capped_frame = capped_compressor.compress(&data).unwrap();

        let mut d = Decompressor::default();
        d.set_parameter(crate::parameters::DParameter::MaxBlockSize(1024))
            .unwrap();
        assert_eq!(d.decompress(&capped_frame, data.len()).unwrap(), data);
        assert_matches!(
            d.decompress(&default_frame, data.len()),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
        );
        assert_matches!(
            d.decompress(&raw_frame(&vec![7u8; 2_000], false), 2_000),
            Err(e) if matches!(e, Error::InvalidBlock) && e.to_string() == "invalid block"
        );
        assert_eq!(
            d.decompress(&raw_frame(&vec![7u8; 500], false), 500)
                .unwrap(),
            vec![7u8; 500]
        );
    }
}
