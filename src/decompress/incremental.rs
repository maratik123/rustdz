//! Internal incremental (bufferless) decompression core.
//!
//! Mirrors C `ZSTD_decompressBegin` / `ZSTD_decompressContinue` /
//! `ZSTD_nextSrcSizeToDecompress` stage transitions. Internal only:
//! no public bufferless API exists yet (B.1.3 / B.3 decision).
//! The core is exercised only by tests until B.3 wires it into `Decoder`,
//! so non-test builds mark it `allow(dead_code)` via `cfg_attr`.

use crate::cancel::CancelCheck;
use crate::decompress::block::{Block, BlockKind, parse_block_header};
use crate::decompress::frame::{decode_compressed_block, skippable_magic};
use crate::decompress::sequences::RepeatTables;
use crate::dict::state::{DictState, dict_prefix};
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::parse::parse_header;
use crate::format::magic::MAGIC;
use crate::workspace::DecompressWorkspace;
use std::num::NonZeroU8;
use std::num::NonZeroU32;
use xxhash_rust::xxh64::Xxh64;

/// C `ZSTD_frameHeaderSize_internal`: header length from the descriptor byte.
/// `min_input` is the starting prefix length (5 for magic frames, 1 for magicless).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal core used only by tests until B.3 wires it into Decoder"
    )
)]
fn header_size_from_descriptor(descriptor: u8, min_input: usize) -> usize {
    let single_segment = (descriptor >> 5) & 1 == 1;
    let dict_field = match descriptor & 0x03 {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    let fcs_field = match descriptor >> 6 {
        0 => 0,
        1 => 2,
        2 => 4,
        _ => 8,
    };
    min_input
        + usize::from(!single_segment)
        + dict_field
        + fcs_field
        + usize::from(single_segment && (descriptor >> 6) == 0)
}

/// Decode stages, mirroring C `ZSTD_DStage`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal core used only by tests until B.3 wires it into Decoder"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Uninitialized,
    GetFrameHeaderSize,
    DecodeFrameHeader,
    DecodeBlockHeader,
    DecompressBlock,
    DecompressLastBlock,
    CheckChecksum,
    DecodeSkippableHeader,
    SkipFrame,
    FrameComplete,
}

/// What the next input chunk is, mirroring C `ZSTD_nextInputType`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal core used only by tests until B.3 wires it into Decoder"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NextInput {
    FrameHeader,
    BlockHeader,
    Block,
    LastBlock,
    Checksum,
    Skippable,
}

/// Internal incremental decoder. Caller feeds exactly `next_src_size()`
/// bytes per call; `dst` must hold the regenerated block output.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal core used only by tests until B.3 wires it into Decoder"
    )
)]
pub(crate) struct IncrementalDecoder<'a, C: CancelCheck + Copy> {
    stage: Stage,
    expected: usize,
    header_buf: [u8; 18],
    header_size: usize,
    header: Option<FrameHeader>,
    block: Option<Block>,
    decoded_size: u64,
    dict: Option<&'a DictState<'a>>,
    expected_dict_id: Option<NonZeroU32>,
    workspace: DecompressWorkspace,
    last_repeat: Option<RepeatTables>,
    xxh: Xxh64,
    magicless: bool,
    window_log_max: Option<NonZeroU8>,
    poisoned: bool,
    cancel: C,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "internal core used only by tests until B.3 wires it into Decoder"
    )
)]
impl<'a, C: CancelCheck + Copy> IncrementalDecoder<'a, C> {
    pub(crate) const fn new(magicless: bool, window_log_max: Option<NonZeroU8>, cancel: C) -> Self {
        Self {
            stage: Stage::Uninitialized,
            expected: 0,
            header_buf: [0; 18],
            header_size: 0,
            header: None,
            block: None,
            decoded_size: 0,
            dict: None,
            expected_dict_id: None,
            workspace: DecompressWorkspace::new(),
            last_repeat: None,
            xxh: Xxh64::new(0),
            magicless,
            window_log_max,
            poisoned: false,
            cancel,
        }
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "design API shape: begin returns Result for future dict validation (B.2)"
    )]
    pub(crate) fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        self.dict = dict;
        self.expected_dict_id = match dict {
            Some(DictState::Prepared(p)) if p.full_magic() => NonZeroU32::new(p.dict_id()),
            Some(DictState::DecoderPrepared(p)) if p.full_magic() => NonZeroU32::new(p.dict_id()),
            _ => None,
        };
        self.stage = Stage::GetFrameHeaderSize;
        self.expected = if self.magicless { 1 } else { 5 };
        self.header_buf = [0; 18];
        self.header_size = 0;
        self.header = None;
        self.block = None;
        self.decoded_size = 0;
        self.workspace.clear();
        if let Some(d) = self.dict {
            self.workspace.window.extend_from_slice(dict_prefix(d));
        }
        self.last_repeat = None;
        self.xxh.reset(0);
        self.poisoned = false;
        Ok(())
    }

    pub(crate) const fn next_src_size(&self) -> usize {
        self.expected
    }

    pub(crate) const fn next_input(&self) -> NextInput {
        match self.stage {
            Stage::DecodeBlockHeader => NextInput::BlockHeader,
            Stage::DecompressBlock => NextInput::Block,
            Stage::DecompressLastBlock => NextInput::LastBlock,
            Stage::CheckChecksum => NextInput::Checksum,
            Stage::DecodeSkippableHeader | Stage::SkipFrame => NextInput::Skippable,
            _ => NextInput::FrameHeader,
        }
    }

    pub(crate) fn decompress_continue(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<usize, Error> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.poisoned || matches!(self.stage, Stage::Uninitialized | Stage::FrameComplete) {
            self.poisoned = true;
            return Err(Error::InvalidState);
        }
        // C `srcSize_wrong` preserves state: only raw blocks accept a partial feed.
        let is_raw_partial = matches!(
            self.stage,
            Stage::DecompressBlock | Stage::DecompressLastBlock
        ) && self.block.is_some_and(|b| b.kind == BlockKind::Raw);
        if is_raw_partial {
            if src.is_empty() || src.len() > self.expected {
                return Err(Error::InvalidArgument("srcSize wrong for raw block"));
            }
        } else if src.len() != self.expected {
            return Err(Error::InvalidArgument("srcSize wrong"));
        }
        let result = self.dispatch(src, dst);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    pub(crate) fn reset(&mut self) {
        self.stage = Stage::Uninitialized;
        self.expected = 0;
        self.header_buf = [0; 18];
        self.header_size = 0;
        self.header = None;
        self.block = None;
        self.decoded_size = 0;
        self.dict = None;
        self.expected_dict_id = None;
        self.workspace.clear();
        self.last_repeat = None;
        self.xxh.reset(0);
        self.poisoned = false;
    }

    fn dispatch(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        match self.stage {
            Stage::GetFrameHeaderSize => Ok(self.get_frame_header_size(src)),
            Stage::DecodeFrameHeader => self.decode_frame_header(src),
            Stage::DecodeBlockHeader => self.decode_block_header(src),
            Stage::DecompressBlock | Stage::DecompressLastBlock => self.decompress_block(src, dst),
            Stage::CheckChecksum => self.check_checksum(src),
            Stage::DecodeSkippableHeader => Ok(self.decode_skippable_header(src)),
            Stage::SkipFrame => {
                self.stage = Stage::FrameComplete;
                self.expected = 0;
                Ok(0)
            }
            Stage::Uninitialized | Stage::FrameComplete => Err(Error::InvalidState),
        }
    }

    fn get_frame_header_size(&mut self, src: &[u8]) -> usize {
        if !self.magicless && skippable_magic(src).is_some() {
            self.header_buf[..src.len()].copy_from_slice(src);
            self.expected = 8 - src.len();
            self.stage = Stage::DecodeSkippableHeader;
            return 0;
        }
        let descriptor = if self.magicless { src[0] } else { src[4] };
        self.header_size =
            header_size_from_descriptor(descriptor, if self.magicless { 1 } else { 5 });
        self.header_buf[..src.len()].copy_from_slice(src);
        self.expected = self.header_size - src.len();
        self.stage = Stage::DecodeFrameHeader;
        0
    }

    fn decode_frame_header(&mut self, src: &[u8]) -> Result<usize, Error> {
        // Single-segment FCS-0 reads a 1-byte content size and sets
        // window_size = content_size, exactly as C `ZSTD_getFrameHeader_advanced`;
        // `parse_header` already does this, so no special case is needed here.
        let pos = self.header_size - src.len();
        self.header_buf[pos..pos + src.len()].copy_from_slice(src);
        let header_bytes = &self.header_buf[..self.header_size];
        let parsed = if header_bytes.starts_with(&MAGIC) {
            parse_header(&header_bytes[4..])
        } else {
            parse_header(header_bytes)
        }?;
        let header = parsed.0;
        if let Some(log) = self.window_log_max
            && header.window_size > (1u64 << log.get())
        {
            return Err(Error::InvalidHeader);
        }
        if let Some(id) = header.dict_id
            && self.expected_dict_id.is_some_and(|e| e != id)
        {
            return Err(Error::InvalidHeader);
        }
        self.header = Some(header);
        self.xxh.reset(0);
        self.expected = 3;
        self.stage = Stage::DecodeBlockHeader;
        Ok(0)
    }

    fn decode_block_header(&mut self, src: &[u8]) -> Result<usize, Error> {
        let Some(ref header) = self.header else {
            return Err(Error::InvalidState);
        };
        let (block, _) = parse_block_header(src, header.window_size)?;
        self.block = Some(block);
        if block.size == 0 {
            if block.kind != BlockKind::Raw {
                return Err(Error::InvalidBlock);
            }
            if block.last_block {
                self.finish_last_block()?;
            } else {
                self.expected = 3;
                self.stage = Stage::DecodeBlockHeader;
            }
            return Ok(0);
        }
        self.expected = match block.kind {
            BlockKind::Rle => 1,
            BlockKind::Raw | BlockKind::Compressed => block.size as usize,
        };
        self.stage = if block.last_block {
            Stage::DecompressLastBlock
        } else {
            Stage::DecompressBlock
        };
        Ok(0)
    }

    fn decompress_block(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        let Some(block) = self.block else {
            return Err(Error::InvalidState);
        };
        let Some(ref header) = self.header else {
            return Err(Error::InvalidState);
        };
        match block.kind {
            BlockKind::Raw => {
                // Divergence: C accepts a partial raw feed with a too-small dst
                // and preserves state; Rust poisons all dst errors.
                if dst.len() < src.len() {
                    return Err(Error::DestinationTooSmall);
                }
                dst[..src.len()].copy_from_slice(src);
                self.workspace.window.extend_from_slice(src);
                self.xxh.update(src);
                self.decoded_size += src.len() as u64;
                self.expected -= src.len();
                self.trim_window();
                if self.expected > 0 {
                    return Ok(src.len());
                }
                self.after_block(block.last_block)?;
                Ok(src.len())
            }
            BlockKind::Rle => {
                let Some(&byte) = src.first() else {
                    return Err(Error::InvalidBlock);
                };
                let count = block.size as usize;
                if dst.len() < count {
                    return Err(Error::DestinationTooSmall);
                }
                dst[..count].fill(byte);
                self.workspace
                    .window
                    .extend(std::iter::repeat_n(byte, count));
                self.xxh.update(&dst[..count]);
                self.decoded_size += count as u64;
                self.trim_window();
                self.after_block(block.last_block)?;
                Ok(count)
            }
            BlockKind::Compressed => {
                let base = self.workspace.window.len();
                decode_compressed_block(
                    src,
                    src.len(),
                    header,
                    &mut self.workspace,
                    &mut self.last_repeat,
                )?;
                let new_len = self.workspace.window.len() - base;
                if dst.len() < new_len {
                    return Err(Error::DestinationTooSmall);
                }
                dst[..new_len].copy_from_slice(&self.workspace.window[base..]);
                self.xxh.update(&dst[..new_len]);
                self.decoded_size += new_len as u64;
                self.trim_window();
                self.after_block(block.last_block)?;
                Ok(new_len)
            }
        }
    }

    const fn after_block(&mut self, last_block: bool) -> Result<(), Error> {
        if last_block {
            self.finish_last_block()
        } else {
            self.expected = 3;
            self.stage = Stage::DecodeBlockHeader;
            Ok(())
        }
    }

    const fn finish_last_block(&mut self) -> Result<(), Error> {
        let Some(ref header) = self.header else {
            return Err(Error::InvalidState);
        };
        if let Some(size) = header.content_size
            && self.decoded_size != size
        {
            return Err(Error::InvalidHeader);
        }
        if header.checksum {
            self.expected = 4;
            self.stage = Stage::CheckChecksum;
        } else {
            self.stage = Stage::FrameComplete;
            self.expected = 0;
        }
        Ok(())
    }

    fn check_checksum(&mut self, src: &[u8]) -> Result<usize, Error> {
        let Some(&[b0, b1, b2, b3]) = src.first_chunk::<4>() else {
            return Err(Error::InvalidChecksum);
        };
        let expected = u32::from_le_bytes([b0, b1, b2, b3]);
        if u32::try_from(self.xxh.digest() & 0xFFFF_FFFF).unwrap_or(0) != expected {
            return Err(Error::ChecksumMismatch);
        }
        self.stage = Stage::FrameComplete;
        self.expected = 0;
        Ok(0)
    }

    fn decode_skippable_header(&mut self, src: &[u8]) -> usize {
        let pos = 8 - src.len();
        self.header_buf[pos..pos + src.len()].copy_from_slice(src);
        self.expected = u32::from_le_bytes([
            self.header_buf[4],
            self.header_buf[5],
            self.header_buf[6],
            self.header_buf[7],
        ]) as usize;
        if self.expected == 0 {
            self.stage = Stage::FrameComplete;
        } else {
            self.stage = Stage::SkipFrame;
        }
        0
    }

    fn trim_window(&mut self) {
        let Some(ref header) = self.header else {
            return;
        };
        let limit = usize::try_from(header.window_size).unwrap_or(usize::MAX);
        if self.workspace.window.len() > limit {
            self.workspace
                .window
                .drain(..self.workspace.window.len() - limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::format::header::parse::parse_header;
    use crate::test_util::{
        prepared_dict_settings, raw_dict_settings, raw_frame, raw_frame_no_fcs,
        repeating_text_data, rle_frame, skippable_frame,
    };
    use std::assert_matches;
    use std::borrow::Cow;

    fn new_decoder<'a>() -> IncrementalDecoder<'a, NeverCancelled> {
        IncrementalDecoder::new(false, None, NeverCancelled)
    }

    fn feed(dec: &mut IncrementalDecoder<'_, NeverCancelled>, src: &[u8], dst: &mut [u8]) -> usize {
        dec.decompress_continue(src, dst).unwrap()
    }

    fn decode_all_incremental(
        frame: &[u8],
        magicless: bool,
        dict: Option<&DictState<'_>>,
    ) -> Result<Vec<u8>, Error> {
        let mut dec = IncrementalDecoder::new(magicless, None, NeverCancelled);
        dec.begin(dict)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut scratch = vec![0u8; 200_000];
        while dec.next_src_size() > 0 {
            let n = dec.next_src_size();
            let written = dec.decompress_continue(&frame[pos..pos + n], &mut scratch)?;
            pos += n;
            out.extend_from_slice(&scratch[..written]);
        }
        Ok(out)
    }

    fn header_total_len(frame: &[u8], magicless: bool) -> usize {
        if magicless {
            let (_, rest) = parse_header(frame).unwrap();
            frame.len() - rest.len()
        } else {
            assert!(frame.starts_with(&MAGIC));
            let (_, rest) = parse_header(&frame[4..]).unwrap();
            4 + ((frame.len() - 4) - rest.len())
        }
    }

    fn block_kinds(frame: &[u8]) -> Vec<BlockKind> {
        let (header, rest) = if frame.starts_with(&MAGIC) {
            parse_header(&frame[4..]).unwrap()
        } else {
            parse_header(frame).unwrap()
        };
        let mut kinds = Vec::new();
        let mut r = rest;
        loop {
            let (block, rest2) = parse_block_header(r, header.window_size).unwrap();
            kinds.push(block.kind);
            let consumed = match block.kind {
                BlockKind::Raw | BlockKind::Compressed => block.size as usize,
                BlockKind::Rle => 1,
            };
            r = &rest2[consumed..];
            if block.last_block {
                break;
            }
        }
        kinds
    }

    fn magicless_frame(data: &[u8]) -> Vec<u8> {
        use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};
        let settings = FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: false,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            ..Default::default()
        };
        let frame =
            encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap();
        assert!(!frame.starts_with(&MAGIC));
        frame
    }

    #[test]
    fn header_split_magic_then_remainder() {
        let frame = crate::compress::encode_frame(b"hello", false, 3).unwrap();
        let mut dec = new_decoder();
        assert_eq!(dec.next_src_size(), 0);
        dec.begin(None).unwrap();
        assert_eq!(dec.next_src_size(), 5);
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_eq!(dec.next_src_size(), total - 5);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 3);
        assert_eq!(dec.next_input(), NextInput::BlockHeader);
        assert_eq!(feed(&mut dec, &frame[total..total + 3], &mut dst), 0);
        let (block, _) = parse_block_header(&frame[total..total + 3], 1 << 20).unwrap();
        assert_eq!(dec.next_src_size(), block.size as usize);
        let mut out = vec![0u8; 64];
        let n = feed(&mut dec, &frame[total + 3..], &mut out);
        assert_eq!(&out[..n], b"hello");
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn header_split_magicless() {
        let data = b"hello world";
        let frame = magicless_frame(data);
        let mut dec = IncrementalDecoder::new(true, None, NeverCancelled);
        dec.begin(None).unwrap();
        assert_eq!(dec.next_src_size(), 1);
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..1], &mut dst), 0);
        let total = header_total_len(&frame, true);
        assert_eq!(dec.next_src_size(), total - 1);
        assert_eq!(feed(&mut dec, &frame[1..total], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 3);
        let out = decode_all_incremental(&frame, true, None).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn compressed_block_decodes() {
        let data = repeating_text_data(20_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        assert!(block_kinds(&frame).contains(&BlockKind::Compressed));
        let out = decode_all_incremental(&frame, false, None).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn rle_block_decodes() {
        let frame = rle_frame(0xAB, 7);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(feed(&mut dec, &frame[total..total + 3], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 1);
        let mut out = vec![0u8; 7];
        assert_eq!(feed(&mut dec, &frame[total + 3..], &mut out), 7);
        assert_eq!(out, vec![0xAB; 7]);
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn raw_partial_feed() {
        let frame = raw_frame_no_fcs(b"12345", true);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        assert_eq!(dec.next_src_size(), 5);
        let mut out = vec![0u8; 5];
        assert_eq!(feed(&mut dec, &frame[total + 3..total + 5], &mut out), 2);
        assert_eq!(dec.next_src_size(), 3);
        assert_eq!(feed(&mut dec, &frame[total + 5..], &mut out[2..]), 3);
        assert_eq!(out, b"12345");
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn empty_last_block_no_checksum() {
        let frame = raw_frame(&[], false);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn empty_last_block_with_checksum() {
        let frame = raw_frame(&[], true);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        assert_eq!(dec.next_src_size(), 4);
        assert_eq!(dec.next_input(), NextInput::Checksum);
        assert_eq!(feed(&mut dec, &frame[total + 3..], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn checksum_frame() {
        let frame = raw_frame(b"checksum me", true);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        let mut out = vec![0u8; 11];
        assert_eq!(feed(&mut dec, &frame[total + 3..total + 14], &mut out), 11);
        assert_eq!(out, b"checksum me");
        assert_eq!(dec.next_src_size(), 4);
        assert_eq!(feed(&mut dec, &frame[total + 14..], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn checksum_mismatch_poisons() {
        let mut frame = raw_frame(b"checksum me", true);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        let mut out = vec![0u8; 11];
        feed(&mut dec, &frame[total + 3..total + 14], &mut out);
        assert_matches!(
            dec.decompress_continue(&frame[total + 14..], &mut dst),
            Err(Error::ChecksumMismatch)
        );
        assert_matches!(
            dec.decompress_continue(&[], &mut dst),
            Err(Error::InvalidState)
        );
    }

    #[test]
    fn skippable_then_frame_requires_begin() {
        let mut data = skippable_frame(b"ignored");
        data.extend_from_slice(&raw_frame(b"real", false));
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &data[..5], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 3);
        assert_eq!(dec.next_input(), NextInput::Skippable);
        assert_eq!(feed(&mut dec, &data[5..8], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 7);
        assert_eq!(feed(&mut dec, &data[8..15], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 0);
        assert_matches!(
            dec.decompress_continue(&data[15..16], &mut dst),
            Err(Error::InvalidState)
        );
        dec.begin(None).unwrap();
        let out = decode_all_incremental(&data[15..], false, None).unwrap();
        assert_eq!(out, b"real");
    }

    #[test]
    fn skippable_zero_payload() {
        let frame = skippable_frame(&[]);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_eq!(feed(&mut dec, &frame[5..8], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn dict_id_mismatch_at_header_decode() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &prepared_dict_settings(&dict, data),
            NeverCancelled,
        )
        .unwrap();
        let mut wrong_bytes = bytes.clone();
        wrong_bytes[4..8].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        let wrong = EncoderDictionary::try_copy(&wrong_bytes, 3).unwrap();
        let wrong_state = DictState::Prepared(&wrong);
        let mut dec = new_decoder();
        dec.begin(Some(&wrong_state)).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
        assert_matches!(
            dec.decompress_continue(&[], &mut dst),
            Err(Error::InvalidState)
        );
    }

    #[test]
    fn dict_id_match_decodes() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &prepared_dict_settings(&dict, data),
            NeverCancelled,
        )
        .unwrap();
        let out = decode_all_incremental(&frame, false, Some(&DictState::Prepared(&dict))).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn raw_dict_prefix_decodes() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::DictState;
        let dict = b"some dictionary context that appears in the data too";
        let data = b"some dictionary context that appears in the data too";
        let frame = encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &raw_dict_settings(dict, data),
            NeverCancelled,
        )
        .unwrap();
        let out = decode_all_incremental(&frame, false, Some(&DictState::Raw(Cow::Borrowed(dict))))
            .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn wrong_src_size_retryable() {
        let frame = crate::compress::encode_frame(b"hello", false, 3).unwrap();
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        assert_matches!(
            dec.decompress_continue(&frame[..4], &mut dst),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(dec.next_src_size(), 5);
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total - 1], &mut dst),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(dec.next_src_size(), total - 5);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_matches!(
            dec.decompress_continue(&frame[total..total + 2], &mut dst),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(dec.next_src_size(), 3);
        assert_eq!(feed(&mut dec, &frame[total..total + 3], &mut dst), 0);
        let (block, _) = parse_block_header(&frame[total..total + 3], 1 << 20).unwrap();
        assert_eq!(block.kind, BlockKind::Raw);
        assert_eq!(block.size, 5);
        // Raw blocks accept any 1..=expected feed, so only empty / oversized
        // feeds are srcSize errors, and they preserve state.
        assert_matches!(
            dec.decompress_continue(&[], &mut dst),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(dec.next_src_size(), 5);
        assert_matches!(
            dec.decompress_continue(&[0u8; 6], &mut dst),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(dec.next_src_size(), 5);
        let mut out = vec![0u8; 5];
        assert_eq!(feed(&mut dec, &frame[total + 3..], &mut out), 5);
        assert_eq!(out, b"hello");
        assert_eq!(dec.next_src_size(), 0);
    }

    #[test]
    fn dst_too_small_poisons_compressed() {
        let data = repeating_text_data(20_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[..5], &mut dst);
        feed(&mut dec, &frame[5..total], &mut dst);
        feed(&mut dec, &frame[total..total + 3], &mut dst);
        let (block, _) = parse_block_header(&frame[total..total + 3], 1 << 20).unwrap();
        assert_eq!(block.kind, BlockKind::Compressed);
        let mut tiny = [0u8; 1];
        assert_matches!(
            dec.decompress_continue(
                &frame[total + 3..total + 3 + block.size as usize],
                &mut tiny
            ),
            Err(Error::DestinationTooSmall)
        );
        let mut big = vec![0u8; data.len()];
        assert_matches!(
            dec.decompress_continue(&frame[total + 3..total + 3 + block.size as usize], &mut big),
            Err(Error::InvalidState)
        );
        dec.reset();
        assert_eq!(dec.next_src_size(), 0);
        let out = decode_all_incremental(&frame, false, None).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn frame_done_iff_next_zero() {
        let frame = crate::compress::encode_frame(b"hello", false, 3).unwrap();
        let mut dec = new_decoder();
        assert_eq!(dec.next_src_size(), 0);
        assert_matches!(
            dec.decompress_continue(&frame[..5], &mut [0u8; 16]),
            Err(Error::InvalidState)
        );
        dec.begin(None).unwrap();
        assert_eq!(dec.next_src_size(), 5);
        let out = decode_all_incremental(&frame, false, None).unwrap();
        assert_eq!(out, b"hello");
        let mut dec2 = new_decoder();
        dec2.begin(None).unwrap();
        let mut pos = 0usize;
        let mut scratch = vec![0u8; 64];
        while dec2.next_src_size() > 0 {
            let n = dec2.next_src_size();
            dec2.decompress_continue(&frame[pos..pos + n], &mut scratch)
                .unwrap();
            pos += n;
        }
        assert_eq!(dec2.next_src_size(), 0);
    }

    #[test]
    fn multi_block_big() {
        let data = repeating_text_data(300 * 1024);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        assert!(block_kinds(&frame).len() > 1);
        let out = decode_all_incremental(&frame, false, None).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn window_trimmed_after_blocks() {
        use crate::compress::encode_frame_with_settings;
        use crate::test_util::no_dict_settings;
        let data = repeating_text_data(5_000);
        let frame = encode_frame_with_settings(
            &data,
            false,
            3,
            NonZeroU8::new(10),
            &no_dict_settings(&data),
            NeverCancelled,
        )
        .unwrap();
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut pos = 0usize;
        let mut scratch = vec![0u8; 200_000];
        while dec.next_src_size() > 0 {
            let n = dec.next_src_size();
            dec.decompress_continue(&frame[pos..pos + n], &mut scratch)
                .unwrap();
            pos += n;
        }
        assert_eq!(dec.workspace.window.len(), 1024);
        assert_eq!(dec.next_src_size(), 0);
    }
}
