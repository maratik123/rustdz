//! Pull-based `Read` interfaces for compressing and decompressing.

use std::io::{self, BufRead, BufReader, Read};
use std::marker::PhantomData;

use crate::decompress::block::{BlockKind, parse_block_header};
use crate::decompress::compressed::{
    LiteralBlockKind, decode_compressed_literals, decode_raw_literals, decode_rle_literals,
    decode_treeless_literals, parse_literals_header, parse_sequences_header,
};
use crate::decompress::literals::execute as execute_literals;
use crate::decompress::sequences::decode_sequences;
use crate::dict::{DecoderDictionary, EncoderDictionary};
use crate::error::Error;
use crate::format::checksum::{parse_checksum, verify_checksum};
use crate::format::header::parse_header;
use crate::format::magic::check_magic;
use crate::io_map::map_error_code;

/// Skippable frame magic range (RFC 8878 §3.1.2): `0x184D_2A50`–`0x184D_2A5F`.
const SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;
const SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

/// Input buffer size used by `Decoder::new`.
const IN_BUFFER_SIZE: usize = 128 * 1024;

/// Recommended output buffer size.
const OUTPUT_BUFFER_SIZE: usize = 128 * 1024;

fn skippable_magic(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&magic) {
        Some(magic)
    } else {
        None
    }
}

fn decompress_frame(data: &[u8], out: &mut Vec<u8>) -> Result<usize, Error> {
    check_magic(data)?;
    let (header, mut rest) = parse_header(&data[4..])?;
    let start = out.len();
    loop {
        let (block, rest2) = parse_block_header(rest, header.window_size)?;
        rest = rest2;
        match block.kind {
            BlockKind::Raw => {
                let size = block.size as usize;
                if rest.len() < size {
                    return Err(Error::InvalidBlock);
                }
                out.extend_from_slice(&rest[..size]);
                rest = &rest[size..];
            }
            BlockKind::Rle => {
                let Some(&byte) = rest.first() else {
                    return Err(Error::InvalidBlock);
                };
                rest = &rest[1..];
                out.extend(std::iter::repeat_n(byte, block.size as usize));
            }
            BlockKind::Compressed => {
                let (lit_kind, regenerated, compressed, lit_rest) =
                    parse_literals_header(rest).map_err(|_| Error::InvalidBlock)?;
                let (literals, seq_rest) = match lit_kind {
                    LiteralBlockKind::Raw => decode_raw_literals(lit_rest, regenerated),
                    LiteralBlockKind::Rle => decode_rle_literals(lit_rest, regenerated),
                    LiteralBlockKind::Compressed => {
                        decode_compressed_literals(lit_rest, regenerated, compressed)
                    }
                    LiteralBlockKind::Treeless => {
                        decode_treeless_literals(lit_rest, regenerated, compressed)
                    }
                }
                .map_err(|_| Error::InvalidBlock)?;
                let (seq_count, modes, seq_rest) =
                    parse_sequences_header(seq_rest).map_err(|_| Error::InvalidBlock)?;
                let (sequences, seq_rest_after) = if seq_count == 0 {
                    (Vec::new(), seq_rest)
                } else {
                    let (sequences, rest) = decode_sequences(seq_rest, seq_count, modes)?;
                    let consumed = seq_rest.len() - rest.len();
                    (sequences, &seq_rest[consumed..])
                };
                let block_out =
                    execute_literals(&literals, &sequences).map_err(|_| Error::InvalidBlock)?;
                out.extend_from_slice(&block_out);
                rest = seq_rest_after;
            }
        }
        if block.last_block {
            break;
        }
    }
    if header.checksum {
        let expected = parse_checksum(rest)?;
        verify_checksum(&out[start..], expected)?;
        rest = &rest[4..];
    }
    if let Some(size) = header.content_size
        && (out.len() - start) as u64 != size
    {
        return Err(Error::InvalidHeader);
    }
    Ok(data.len() - rest.len())
}

pub(crate) fn decompress_all(data: &[u8], single_frame: bool) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        if skippable_magic(rest).is_some() {
            if rest.len() < 8 {
                return Err(Error::InvalidHeader);
            }
            let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
            if rest.len() < 8 + size {
                return Err(Error::InvalidHeader);
            }
            rest = &rest[8 + size..];
            continue;
        }
        let frame_len = decompress_frame(rest, &mut out)?;
        rest = &rest[frame_len..];
        if single_frame {
            if !rest.is_empty() {
                return Err(Error::InvalidHeader);
            }
            break;
        }
    }
    Ok(out)
}

/// A decoder that decompresses input data from another `Read`.
///
/// Construction does not read from or consume the reader. Decoding happens
/// lazily on the first `Read` call: the whole input is read into memory and
/// decompressed, then served from the output buffer.
pub struct Decoder<'a, R> {
    reader: R,
    single_frame: bool,
    output: Option<Vec<u8>>,
    pos: usize,
    frame_complete: bool,
    _marker: PhantomData<&'a ()>,
}

impl<R: Read> Decoder<'static, BufReader<R>> {
    /// Creates a new decoder.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn new(reader: R) -> io::Result<Self> {
        Self::try_new(reader).map_err(|(_, error)| error)
    }

    /// Creates a new decoder, returning the original reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn try_new(reader: R) -> Result<Self, (R, io::Error)> {
        let reader = BufReader::with_capacity(IN_BUFFER_SIZE, reader);
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }
}

impl<R: BufRead> Decoder<'static, R> {
    /// Creates a new decoder around a `BufRead`.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn with_buffer(reader: R) -> io::Result<Self> {
        Self::try_with_buffer(reader).map_err(|(_, error)| error)
    }

    /// Creates a decoder around a `BufRead`, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub const fn try_with_buffer(reader: R) -> Result<Self, (R, io::Error)> {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// The dictionary is accepted for API compatibility; dictionary support
    /// lands in Phase 4.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> io::Result<Self> {
        Self::try_with_dictionary(reader, dictionary).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a dictionary, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub const fn try_with_dictionary(
        reader: R,
        _dictionary: &[u8],
    ) -> Result<Self, (R, io::Error)> {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }
}

impl<'a, R: BufRead> Decoder<'a, R> {
    /// Creates a new decoder which employs the provided context for deserialization.
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        }
    }

    /// Sets this `Decoder` to stop after the first frame.
    ///
    /// By default, it keeps concatenating frames until EOF is reached.
    #[must_use]
    pub const fn single_frame(mut self) -> Self {
        self.single_frame = true;
        self
    }

    /// Creates a new decoder, using an existing `DecoderDictionary`.
    ///
    /// The dictionary is accepted for API compatibility; dictionary support
    /// lands in Phase 4.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn with_prepared_dictionary<'b>(
        reader: R,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Self::try_with_prepared_dictionary(reader, dictionary).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a prepared dictionary, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub const fn try_with_prepared_dictionary<'b>(
        reader: R,
        _dictionary: &'a DecoderDictionary<'b>,
    ) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }

    /// Creates a new decoder, using a ref prefix.
    ///
    /// The prefix is accepted for API compatibility; dictionary support lands
    /// in Phase 4.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub fn with_ref_prefix<'b>(reader: R, ref_prefix: &'b [u8]) -> io::Result<Self>
    where
        'b: 'a,
    {
        Self::try_with_ref_prefix(reader, ref_prefix).map_err(|(_, error)| error)
    }

    /// Creates a decoder using a reference prefix, returning the reader on error.
    ///
    /// # Errors
    ///
    /// Returns an error if the decoder cannot be created.
    pub const fn try_with_ref_prefix<'b>(
        reader: R,
        _ref_prefix: &'b [u8],
    ) -> Result<Self, (R, io::Error)>
    where
        'b: 'a,
    {
        Ok(Self {
            reader,
            single_frame: false,
            output: None,
            pos: 0,
            frame_complete: false,
            _marker: PhantomData,
        })
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        OUTPUT_BUFFER_SIZE
    }

    /// Acquire a reference to the underlying reader.
    pub const fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Acquire a mutable reference to the underlying reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Return the inner reader without consuming additional input.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Try to consume the remaining input from the current frame.
    ///
    /// This does not touch the underlying reader if the frame is already
    /// complete or if nothing has been read from this decoder yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the remaining input cannot be consumed.
    pub fn finish_frame(&mut self) -> io::Result<()> {
        if !self.frame_complete {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame is not finished",
            ));
        }
        Ok(())
    }

    /// Return the inner `Read`.
    ///
    /// This tries to consume any remaining input from the current frame first;
    /// any error doing so is ignored.
    pub fn finish(mut self) -> R {
        let _ = self.finish_frame();
        self.into_inner()
    }
}

impl<R: BufRead> Read for Decoder<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.output.is_none() {
            let mut input = Vec::new();
            self.reader.read_to_end(&mut input)?;
            let out = decompress_all(&input, self.single_frame).map_err(map_error_code)?;
            self.output = Some(out);
            self.pos = 0;
        }
        let Some(out) = self.output.as_ref() else {
            return Ok(0);
        };
        if self.pos >= out.len() {
            self.frame_complete = true;
            return Ok(0);
        }
        let n = buf.len().min(out.len() - self.pos);
        buf[..n].copy_from_slice(&out[self.pos..self.pos + n]);
        self.pos += n;
        if self.pos >= out.len() {
            self.frame_complete = true;
        }
        Ok(n)
    }

    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let mut total = 0usize;
        loop {
            let mut chunk = [0u8; 4096];
            let n = self.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            total += n;
        }
        Ok(total)
    }
}

/// An encoder that compresses input data from another `Read`.
///
/// Scaffold — not implemented yet.
pub struct Encoder<'a, R> {
    reader: R,
    phantom: PhantomData<&'a ()>,
}

impl<R: Read> Encoder<'static, BufReader<R>> {
    /// Creates a new encoder.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn new(_reader: R, _level: i32) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<R: BufRead> Encoder<'static, R> {
    /// Creates a new encoder around a `BufRead`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_buffer(_reader: R, _level: i32) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_dictionary(_reader: R, _level: i32, _dictionary: &[u8]) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }
}

impl<'a, R: BufRead> Encoder<'a, R> {
    /// Creates a new encoder which employs the provided context for serialization.
    ///
    /// Scaffold — not implemented yet.
    pub const fn with_context(reader: R, _context: &mut ()) -> Self {
        Self {
            reader,
            phantom: PhantomData,
        }
    }

    /// Creates a new encoder, using an existing `EncoderDictionary`.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn with_prepared_dictionary<'b>(
        _reader: R,
        _dictionary: &EncoderDictionary<'b>,
    ) -> io::Result<Self>
    where
        'b: 'a,
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        0
    }

    /// Acquire a reference to the underlying reader.
    pub const fn get_ref(&self) -> &R {
        &self.reader
    }

    /// Acquire a mutable reference to the underlying reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Flush any internal buffer.
    ///
    /// Scaffold — not implemented yet.
    ///
    /// # Errors
    ///
    /// Always returns an error (not implemented).
    pub fn flush(&mut self, _out: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not implemented",
        ))
    }

    /// Return the inner `Read`.
    pub fn finish(self) -> R {
        self.reader
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::checksum::{checksum, write_checksum};
    use crate::format::header::{FrameHeader, write_header};
    use crate::format::magic::write_magic;

    fn single_segment_header(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let header = FrameHeader {
            window_size: content.len() as u64,
            single_segment: true,
            checksum: with_checksum,
            content_size: Some(content.len() as u64),
            dict_id: None,
        };
        let mut out = Vec::new();
        write_magic(&mut out);
        write_header(&header, &mut out).unwrap();
        out
    }

    fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
        let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
        v.to_le_bytes()[..3].try_into().unwrap()
    }

    fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
        let mut out = single_segment_header(content, with_checksum);
        out.extend_from_slice(&block_header(
            true,
            0,
            u32::try_from(content.len()).unwrap(),
        ));
        out.extend_from_slice(content);
        if with_checksum {
            write_checksum(checksum(content), &mut out);
        }
        out
    }

    fn skippable_frame(content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        out.extend_from_slice(&(u32::try_from(content.len()).unwrap()).to_le_bytes());
        out.extend_from_slice(content);
        out
    }

    #[test]
    fn empty_frame_reads_to_empty() {
        let frame = raw_frame(&[], false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, []);
    }

    #[test]
    fn literals_frame_reads() {
        let frame = raw_frame(b"hello world", false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn checksum_round_trip_ok() {
        let frame = raw_frame(b"checksum me", true);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"checksum me");
    }

    #[test]
    fn checksum_mismatch_errors() {
        let mut frame = raw_frame(b"checksum me", true);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn single_frame_rejects_multi_frame_input() {
        let mut data = raw_frame(b"first", false);
        data.extend_from_slice(&raw_frame(b"second", false));
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap().single_frame();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn single_frame_accepts_single_frame_input() {
        let data = raw_frame(b"first", false);
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap().single_frame();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"first");
    }

    #[test]
    fn skippable_frame_is_skipped() {
        let mut data = skippable_frame(b"ignored");
        data.extend_from_slice(&raw_frame(b"real", false));
        let mut d = Decoder::new(io::Cursor::new(data)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"real");
    }

    #[test]
    fn finish_frame_errors_when_frame_not_complete() {
        let frame = raw_frame(b"data", false);
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        assert!(d.finish_frame().is_err());
    }

    #[test]
    fn finish_frame_and_finish_return_reader() {
        let frame = raw_frame(b"data", false);
        let mut d = Decoder::new(io::Cursor::new(frame.clone())).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert!(d.finish_frame().is_ok());
        let reader = d.finish();
        assert_eq!(reader.into_inner().into_inner(), frame);
    }

    #[test]
    fn with_buffer_reads() {
        let frame = raw_frame(b"buffered", false);
        let mut d = Decoder::with_buffer(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"buffered");
    }

    fn compressed_frame(content: &[u8]) -> Vec<u8> {
        let mut out = single_segment_header(content, false);
        out.extend_from_slice(&block_header(
            true,
            2,
            u32::try_from(content.len()).unwrap(),
        ));
        let v = u32::try_from(content.len()).unwrap() << 3;
        out.push(u8::try_from(v).unwrap());
        out.extend_from_slice(content);
        out.push(0);
        out
    }

    #[test]
    fn compressed_frame_reads() {
        let frame = compressed_frame(b"hello");
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        d.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello");
    }

    #[test]
    fn malformed_compressed_frame_errors() {
        let mut frame = compressed_frame(b"hello");
        let n = frame.len();
        frame[n - 1] = 1;
        let mut d = Decoder::new(io::Cursor::new(frame)).unwrap();
        let mut out = Vec::new();
        assert!(d.read_to_end(&mut out).is_err());
    }

    #[test]
    fn recommended_output_size_is_nonzero() {
        assert!(Decoder::<io::Cursor<Vec<u8>>>::recommended_output_size() > 0);
    }
}
