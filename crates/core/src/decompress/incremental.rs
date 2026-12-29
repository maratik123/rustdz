//! Internal incremental (bufferless) decompression core.
//!
//! Mirrors C `ZSTD_decompressBegin` / `ZSTD_decompressContinue` /
//! `ZSTD_nextSrcSizeToDecompress` stage transitions. Internal only:
//! no public bufferless API exists yet (B.1.3 / B.3 decision).
//! The core is exercised only by tests until B.3 wires it into `Decoder`,
//! so non-test builds mark it `allow(dead_code)` via `cfg_attr`.
//!
//! B.2.2b: full-magic dictionaries seed the first block via
//! `build_dict_entropy` at `decode_frame_header` (after selection and the
//! strict ID check); the bulk `decompress_frame_with_dict` path seeds via
//! `seed_dict_entropy` in `decompress::frame`.

use crate::cancel::CancelCheck;
use crate::decompress::block::{Block, BlockKind, parse_block_header};
use crate::decompress::frame::{check_max_window_size, decode_compressed_block, skippable_magic};
use crate::decompress::sequences::RepeatTables;
use crate::dict::state::{
    DictSet, DictState, build_dict_entropy, dict_id_of, dict_prefix, full_dict_bytes,
};
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::parse::parse_header;
use crate::format::magic::MAGIC;
use crate::parameters::{DParameter, validate_max_block_size};
use crate::workspace::DecompressWorkspace;
use xxhash_rust::xxh64::Xxh64;

/// C `ZSTD_frameHeaderSize_internal`: header length from the descriptor byte.
/// `min_input` is the starting prefix length (5 for magic frames, 1 for magicless).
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// No frame has been begun.
    Uninitialized,
    /// Waiting for the first header chunk.
    GetFrameHeaderSize,
    /// Waiting for the rest of the frame header.
    DecodeFrameHeader,
    /// Waiting for a block header.
    DecodeBlockHeader,
    /// Waiting for a non-last block body.
    DecompressBlock,
    /// Waiting for the last block body.
    DecompressLastBlock,
    /// Waiting for the frame checksum.
    CheckChecksum,
    /// Waiting for a skippable frame header.
    DecodeSkippableHeader,
    /// Skipping a skippable frame.
    SkipFrame,
    /// The current frame is complete.
    FrameComplete,
}

/// What the next input chunk is, mirroring C `ZSTD_nextInputType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextInput {
    /// The next input is a frame header.
    FrameHeader,
    /// The next input is a block header.
    BlockHeader,
    /// The next input is a non-last block body.
    Block,
    /// The next input is the last block body.
    LastBlock,
    /// The next input is a checksum.
    Checksum,
    /// The next input is a skippable frame.
    Skippable,
}

/// Dictionary registration for the next frame, mirroring C `refDDict` /
///
/// `refMultipleDDicts` / `refPrefix`. Selection is deferred to
/// `DecodeFrameHeader`; `begin` with an explicit dict overrides the
/// registration for that frame only.
#[derive(Debug, Clone)]
pub enum Registration<'a> {
    /// No dictionary is registered.
    None,
    /// One registered dictionary.
    Single(&'a DictState<'a>),
    /// A set of registered dictionaries keyed by ID.
    Set(DictSet<'a>),
    /// A registered dictionary prefix.
    Prefix(&'a DictState<'a>),
}

/// Internal incremental decoder. Caller feeds exactly `next_src_size()`
/// bytes per call; `dst` must hold the regenerated block output.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four distinct decoder flags: magicless, explicit-begin, prefix-started, poisoned"
)]
pub struct IncrementalDecoder<'a, C: CancelCheck + Copy> {
    stage: Stage,
    expected: usize,
    header_buf: [u8; 18],
    header_size: usize,
    header: Option<FrameHeader>,
    block: Option<Block>,
    decoded_size: u64,
    registration: Registration<'a>,
    explicit: Option<&'a DictState<'a>>,
    use_explicit: bool,
    selected: Option<&'a DictState<'a>>,
    prefix_started: bool,
    workspace: DecompressWorkspace,
    last_repeat: Option<RepeatTables>,
    xxh: Xxh64,
    magicless: bool,
    max_window_size: Option<u64>,
    /// Stored `DParameter::MaxBlockSize` (0 = default, C `maxBlockSizeParam`).
    /// Shrinks `effective_block_cap` at header time and rejects decoded
    /// blocks whose regenerated size exceeds the cap.
    max_block_size: u32,
    /// Stored `DParameter::StableOutBuffer` (B.3.2b storage only; the
    /// buffered wrapper owns the actual stability check).
    stable_out_buffer: bool,
    /// Regenerated size of the block currently being decoded (for the
    /// decoded-size cap check, including partial raw feeds).
    block_decoded: u64,
    poisoned: bool,
    cancel: C,
}

impl<'a, C: CancelCheck + Copy> IncrementalDecoder<'a, C> {
    /// Creates an uninitialized decoder.
    pub const fn new(magicless: bool, max_window_size: Option<u64>, cancel: C) -> Self {
        Self {
            stage: Stage::Uninitialized,
            expected: 0,
            header_buf: [0; 18],
            header_size: 0,
            header: None,
            block: None,
            decoded_size: 0,
            registration: Registration::None,
            explicit: None,
            use_explicit: false,
            selected: None,
            prefix_started: false,
            workspace: DecompressWorkspace::new(),
            last_repeat: None,
            xxh: Xxh64::new(0),
            magicless,
            max_window_size,
            max_block_size: 0,
            stable_out_buffer: false,
            block_decoded: 0,
            poisoned: false,
            cancel,
        }
    }

    fn reset_frame_fields(&mut self) {
        self.header_buf = [0; 18];
        self.header_size = 0;
        self.header = None;
        self.block = None;
        self.decoded_size = 0;
        self.explicit = None;
        self.use_explicit = false;
        self.selected = None;
        self.prefix_started = false;
        self.workspace.clear();
        self.last_repeat = None;
        self.xxh.reset(0);
        self.poisoned = false;
    }

    fn start_frame(&mut self) {
        self.reset_frame_fields();
        self.stage = Stage::GetFrameHeaderSize;
        self.expected = if self.magicless { 1 } else { 5 };
    }

    /// Begins a frame with an explicit dictionary.
    /// # Errors
    ///
    /// Currently always succeeds; the `Result` shape is retained for future dictionary validation.
    pub fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        // Explicit-dict entry (C `decompressBegin_usingDict`/`usingDDict`):
        // overrides the registration for this frame only and does not consume
        // a `Prefix`. The prefix is loaded at `DecodeFrameHeader` selection,
        // not here.
        self.start_frame();
        self.explicit = dict;
        self.use_explicit = true;
        Ok(())
    }

    /// Begins a frame using the registered dictionary.
    /// # Errors
    ///
    /// Currently always succeeds; the `Result` shape is retained for future dictionary validation.
    pub fn begin_with_registration(&mut self) -> Result<(), Error> {
        self.start_frame();
        Ok(())
    }

    /// Begins a frame using the registered dictionary set.
    /// # Errors
    ///
    /// Currently always succeeds; the `Result` shape is retained for future dictionary validation.
    pub fn begin_set(&mut self) -> Result<(), Error> {
        self.begin_with_registration()
    }

    /// Registers a dictionary for the next frame.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        // No `refMultipleDDicts` flag exists internally: the first
        // registration is `Single`; a second one promotes it to a `Set`
        // (duplicate ID replaces, via `DictSet::add`).
        if !matches!(self.stage, Stage::Uninitialized | Stage::FrameComplete) {
            return Err(Error::InvalidState);
        }
        let Some(d) = dict else {
            self.registration = Registration::None;
            return Ok(());
        };
        match &mut self.registration {
            Registration::Set(set) => set.add(d),
            Registration::Single(prev) => {
                let prev = *prev;
                let mut set = DictSet::new();
                set.add(prev);
                set.add(d);
                self.registration = Registration::Set(set);
            }
            Registration::None | Registration::Prefix(_) => {
                self.registration = Registration::Single(d);
            }
        }
        Ok(())
    }

    /// Registers a dictionary prefix for the next frame.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error> {
        if !matches!(self.stage, Stage::Uninitialized | Stage::FrameComplete) {
            return Err(Error::InvalidState);
        }
        self.registration = Registration::Prefix(dict);
        self.prefix_started = false;
        Ok(())
    }

    /// Resets session state, preserving the registration.
    pub fn reset_session_only(&mut self) {
        // Preserves `Single`/`Set` and an unused `Prefix`; discards a
        // `Prefix` only once a frame has started (first header chunk fed).
        if self.prefix_started && matches!(self.registration, Registration::Prefix(_)) {
            self.registration = Registration::None;
        }
        self.reset_frame_fields();
        self.stage = Stage::Uninitialized;
        self.expected = 0;
    }

    /// Resets session and stored parameters.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn reset_parameters(&mut self) -> Result<(), Error> {
        if !matches!(self.stage, Stage::Uninitialized | Stage::FrameComplete) {
            return Err(Error::InvalidState);
        }
        self.registration = Registration::None;
        self.reset_frame_fields();
        self.stage = Stage::Uninitialized;
        self.expected = 0;
        Ok(())
    }

    /// Resets session, registration and stored parameters.
    pub fn reset(&mut self) {
        // `session_and_parameters`: clears registrations (including a
        // `Prefix`), with no stage guard. Diverges from the old B.1.2
        // `reset` only by clearing registrations instead of dropping a
        // single `begin` dict.
        self.registration = Registration::None;
        self.reset_frame_fields();
        self.stage = Stage::Uninitialized;
        self.expected = 0;
    }

    /// Sets a B.3.2b decompression parameter, returning the stored value.
    /// Mirrors C `ZSTD_DCtx_setParameter`: only `zdss_init` /
    /// `Uninitialized` (and `FrameComplete`) stages accept the change.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame, and `Error::InvalidArgument` for unsupported or out-of-bounds parameters.
    pub fn set_d_parameter(&mut self, parameter: DParameter) -> Result<i32, Error> {
        if !matches!(self.stage, Stage::Uninitialized | Stage::FrameComplete) {
            return Err(Error::InvalidState);
        }
        match parameter {
            DParameter::StableOutBuffer(enabled) => {
                self.stable_out_buffer = enabled;
                Ok(i32::from(enabled))
            }
            DParameter::MaxBlockSize(size) => {
                validate_max_block_size(size)?;
                self.max_block_size = size;
                Ok(i32::try_from(size).unwrap_or(i32::MAX))
            }
            _ => Err(Error::InvalidArgument("unsupported parameter")),
        }
    }

    /// Reads a B.3.2b stored decompression parameter; defaults are 0.
    /// # Errors
    ///
    /// Returns `Error::InvalidArgument` for an unsupported parameter.
    pub fn get_d_parameter(&self, parameter: DParameter) -> Result<i32, Error> {
        match parameter {
            DParameter::StableOutBuffer(_) => Ok(i32::from(self.stable_out_buffer)),
            DParameter::MaxBlockSize(_) => {
                Ok(i32::try_from(self.max_block_size).unwrap_or(i32::MAX))
            }
            _ => Err(Error::InvalidArgument("unsupported parameter")),
        }
    }

    /// Number of bytes the next `decompress_continue` call expects.
    pub const fn next_src_size(&self) -> usize {
        self.expected
    }

    /// Total `Vec::capacity()` held by this decoder's workspace.
    pub const fn workspace_capacity(&self) -> usize {
        self.workspace.capacity()
    }

    /// Current decode stage.
    pub const fn stage(&self) -> Stage {
        self.stage
    }

    /// Window size from the parsed frame header, if any.
    pub fn window_size(&self) -> Option<u64> {
        self.header.as_ref().map(|header| header.window_size)
    }

    /// Effective block cap for staging: `min(window_size, BLOCKSIZE_MAX)`
    /// once the header is parsed, else `BLOCKSIZE_MAX`, further shrunk by
    /// the stored `MaxBlockSize` (C `MIN(blockSizeMax, maxBlockSizeParam)`
    /// at header time).
    pub fn effective_block_cap(&self) -> usize {
        let cap = match self.header.as_ref() {
            Some(header) => usize::try_from(header.window_size)
                .unwrap_or(usize::MAX)
                .min(crate::compress::consts::BLOCKSIZE_MAX as usize),
            None => crate::compress::consts::BLOCKSIZE_MAX as usize,
        };
        if self.max_block_size != 0 {
            cap.min(self.max_block_size as usize)
        } else {
            cap
        }
    }

    fn check_block_decoded(&self, decoded: u64) -> Result<(), Error> {
        if decoded > self.effective_block_cap() as u64 {
            return Err(Error::InvalidBlock);
        }
        Ok(())
    }

    /// Kind of the next input chunk.
    pub const fn next_input(&self) -> NextInput {
        match self.stage {
            Stage::DecodeBlockHeader => NextInput::BlockHeader,
            Stage::DecompressBlock => NextInput::Block,
            Stage::DecompressLastBlock => NextInput::LastBlock,
            Stage::CheckChecksum => NextInput::Checksum,
            Stage::DecodeSkippableHeader | Stage::SkipFrame => NextInput::Skippable,
            _ => NextInput::FrameHeader,
        }
    }

    /// Decodes the next `next_src_size()` bytes of `src` into `dst`.
    /// # Errors
    ///
    /// Returns `Error` when cancelled, poisoned, given the wrong input size, or encountering a corrupt block.
    pub fn decompress_continue(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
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

    fn dispatch(&mut self, src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
        match self.stage {
            Stage::GetFrameHeaderSize => Ok(self.get_frame_header_size(src)),
            Stage::DecodeFrameHeader => self.decode_frame_header(src),
            Stage::DecodeBlockHeader => self.decode_block_header(src),
            Stage::DecompressBlock | Stage::DecompressLastBlock => self.decompress_block(src, dst),
            Stage::CheckChecksum => self.check_checksum(src),
            Stage::DecodeSkippableHeader => Ok(self.decode_skippable_header(src)),
            Stage::SkipFrame => {
                self.enter_frame_complete();
                Ok(0)
            }
            Stage::Uninitialized | Stage::FrameComplete => Err(Error::InvalidState),
        }
    }

    fn get_frame_header_size(&mut self, src: &[u8]) -> usize {
        // First header chunk fed: a frame has started, so a `Prefix` is
        // no longer preserved by `reset_session_only`.
        self.prefix_started = true;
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
        check_max_window_size(&header, self.max_window_size)?;
        // Deferred selection: only after a complete valid header. Load the
        // prefix here, not at `begin`. Full-magic dicts also seed entropy
        // (B.2.2b) before the window extension.
        let selected: Option<&'a DictState<'a>> = if self.use_explicit {
            self.explicit
        } else {
            match &self.registration {
                Registration::None => None,
                Registration::Single(d) | Registration::Prefix(d) => Some(*d),
                Registration::Set(set) => match header.dict_id {
                    Some(id) => match set.get(id.get()) {
                        Some(d) => Some(d),
                        None => return Err(Error::InvalidHeader),
                    },
                    None => set.get(0),
                },
            }
        };
        // Strict header-ID check (C `decodeFrameHeader`): a nonzero header
        // ID is rejected when the installed dictID is 0 (no / raw dict),
        // not only when an expected ID is present.
        if let Some(id) = header.dict_id
            && selected.map_or(0, dict_id_of) != id.get()
        {
            return Err(Error::InvalidHeader);
        }
        self.selected = selected;
        if let Some(d) = selected {
            // Seed first-block entropy from a full-magic prepared dict
            // (C `ZSTD_loadDEntropy`); raw / non-magic dicts stay unseeded.
            // Built after the header parse + ID check (C installs it at
            // `begin`); prepared dicts are pre-validated, so builder
            // failures are defensive and poison the decoder.
            if let Some(bytes) = full_dict_bytes(d)
                && let Some(rest) = bytes.get(8..)
            {
                let entropy = build_dict_entropy(rest)?;
                self.workspace.huf_weights = entropy.huf_weights;
                self.last_repeat = Some(entropy.tables);
            }
            self.workspace.window.extend_from_slice(dict_prefix(d));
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
        self.block_decoded = 0;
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
                self.block_decoded += src.len() as u64;
                self.expected -= src.len();
                self.trim_window();
                if self.expected > 0 {
                    return Ok(src.len());
                }
                self.check_block_decoded(self.block_decoded)?;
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
                self.block_decoded = count as u64;
                self.check_block_decoded(self.block_decoded)?;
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
                // Decoded-size cap (C `:1055`): checked on the regenerated
                // size after decoding, before the `dst` size check, so a
                // scratch sized to the cap reports the cap violation.
                self.block_decoded = new_len as u64;
                self.check_block_decoded(self.block_decoded)?;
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

    fn after_block(&mut self, last_block: bool) -> Result<(), Error> {
        if last_block {
            self.finish_last_block()
        } else {
            self.expected = 3;
            self.stage = Stage::DecodeBlockHeader;
            Ok(())
        }
    }

    fn finish_last_block(&mut self) -> Result<(), Error> {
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
            self.enter_frame_complete();
        }
        Ok(())
    }

    fn enter_frame_complete(&mut self) {
        self.stage = Stage::FrameComplete;
        self.expected = 0;
        self.selected = None;
        self.prefix_started = false;
        // A registration `Prefix` is single-use: consumed by the first
        // completed frame (including skippable). An explicit `begin` frame
        // does not consume it.
        if !self.use_explicit && matches!(self.registration, Registration::Prefix(_)) {
            self.registration = Registration::None;
        }
    }

    fn check_checksum(&mut self, src: &[u8]) -> Result<usize, Error> {
        let Some(&[b0, b1, b2, b3]) = src.first_chunk::<4>() else {
            return Err(Error::InvalidChecksum);
        };
        let expected = u32::from_le_bytes([b0, b1, b2, b3]);
        if u32::try_from(self.xxh.digest() & 0xFFFF_FFFF).unwrap_or(0) != expected {
            return Err(Error::ChecksumMismatch);
        }
        self.enter_frame_complete();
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
            self.enter_frame_complete();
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
    use std::num::NonZeroU8;

    fn new_decoder<'a>() -> IncrementalDecoder<'a, NeverCancelled> {
        IncrementalDecoder::new(false, None, NeverCancelled)
    }

    #[test]
    fn max_window_size_byte_cap_rejects_large_window() {
        use crate::format::header::write::write_header;
        use crate::format::magic::write_magic;
        let header = FrameHeader {
            window_size: 1 << 27,
            single_segment: false,
            checksum: false,
            content_size: None,
            dict_id: None,
        };
        let mut frame = Vec::new();
        write_magic(&mut frame);
        write_header(&header, &mut frame).unwrap();
        frame.extend_from_slice(&crate::test_util::block_header(true, 0, 11));
        frame.extend_from_slice(b"hello world");
        let total = header_total_len(&frame, false);
        let mut dec = IncrementalDecoder::new(false, Some((1 << 27) - 1), NeverCancelled);
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
        );
        let mut ok = IncrementalDecoder::new(false, Some(1 << 27), NeverCancelled);
        ok.begin(None).unwrap();
        let mut pos = 0usize;
        let mut scratch = vec![0u8; 200_000];
        let mut out = Vec::new();
        while ok.next_src_size() > 0 {
            let n = ok.next_src_size();
            let written = ok
                .decompress_continue(&frame[pos..pos + n], &mut scratch)
                .unwrap();
            pos += n;
            out.extend_from_slice(&scratch[..written]);
        }
        assert_eq!(out, b"hello world".to_vec());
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
    fn window_and_block_cap_accessors() {
        let frame = crate::compress::encode_frame(b"hello", false, 3).unwrap();
        let mut dec = new_decoder();
        assert_eq!(dec.window_size(), None);
        assert_eq!(dec.effective_block_cap(), 131_072);
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        feed(&mut dec, &frame[..5], &mut dst);
        assert_eq!(dec.window_size(), None);
        let total = header_total_len(&frame, false);
        feed(&mut dec, &frame[5..total], &mut dst);
        let window = dec.window_size().unwrap();
        assert_eq!(
            dec.effective_block_cap(),
            usize::try_from(window).unwrap_or(usize::MAX).min(131_072)
        );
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

    fn decode_one_with_registration(
        dec: &mut IncrementalDecoder<'_, NeverCancelled>,
        frame: &[u8],
    ) -> Result<Vec<u8>, Error> {
        dec.begin_with_registration()?;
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

    fn decode_one_explicit<'a>(
        dec: &mut IncrementalDecoder<'a, NeverCancelled>,
        frame: &[u8],
        dict: Option<&'a DictState<'a>>,
    ) -> Result<Vec<u8>, Error> {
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

    fn decode_remaining(
        dec: &mut IncrementalDecoder<'_, NeverCancelled>,
        frame: &[u8],
        start: usize,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = start;
        let mut scratch = vec![0u8; 200_000];
        while dec.next_src_size() > 0 {
            let n = dec.next_src_size();
            let written = dec
                .decompress_continue(&frame[pos..pos + n], &mut scratch)
                .unwrap();
            pos += n;
            out.extend_from_slice(&scratch[..written]);
        }
        out
    }

    fn full_dict_frame(dict: &crate::dict::EncoderDictionary<'_>, data: &[u8]) -> Vec<u8> {
        use crate::compress::encode_frame_with_settings;
        encode_frame_with_settings(
            data,
            false,
            3,
            None,
            &prepared_dict_settings(dict, data),
            NeverCancelled,
        )
        .unwrap()
    }

    #[test]
    fn dict_set_duplicate_dict_id_replaces() {
        use crate::dict::state::DictSet;
        use crate::dict::{DictState, EncoderDictionary};
        let first_bytes = crate::dict::valid_full_dict(0x42, b"first dictionary content........");
        let second_bytes = crate::dict::valid_full_dict(0x42, b"second dictionary content.......");
        let first = EncoderDictionary::try_copy(&first_bytes, 3).unwrap();
        let second = EncoderDictionary::try_copy(&second_bytes, 3).unwrap();
        let first_state = DictState::Prepared(&first);
        let second_state = DictState::Prepared(&second);
        let mut set = DictSet::new();
        set.add(&first_state);
        set.add(&second_state);
        assert_eq!(set.len(), 1);
        assert_eq!(
            set.get(0x42).map(dict_prefix),
            Some(dict_prefix(&second_state))
        );
        assert!(set.get(0x99).is_none());
    }

    #[test]
    fn dict_set_id_zero_is_a_real_key() {
        use crate::dict::state::DictSet;
        use crate::dict::{DictState, EncoderDictionary};
        let raw = b"raw dictionary content for id zero";
        let raw_state = DictState::Raw(Cow::Borrowed(raw));
        let full_bytes = crate::dict::valid_full_dict(7, b"full content for id seven...");
        let full = EncoderDictionary::try_copy(&full_bytes, 3).unwrap();
        let full_state = DictState::Prepared(&full);
        let mut set = DictSet::new();
        set.add(&raw_state);
        set.add(&full_state);
        assert_eq!(set.get(0).map(dict_prefix), Some(&raw[..]));
        assert_eq!(set.get(7).map(dict_prefix), Some(dict_prefix(&full_state)));
        assert!(set.get(8).is_none());
    }

    #[test]
    fn duplicate_dict_id_replaces_via_ref_dict() {
        use crate::dict::{DictState, EncoderDictionary};
        let first_bytes = crate::dict::valid_full_dict(0x42, b"first dictionary content........");
        let second_bytes = crate::dict::valid_full_dict(0x42, b"second dictionary content.......");
        let first = EncoderDictionary::try_copy(&first_bytes, 3).unwrap();
        let second = EncoderDictionary::try_copy(&second_bytes, 3).unwrap();
        let first_state = DictState::Prepared(&first);
        let second_state = DictState::Prepared(&second);
        let data = b"second dictionary content.......";
        let frame = full_dict_frame(&second, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&first_state)).unwrap();
        dec.ref_dict(Some(&second_state)).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(&dec.workspace.window, dict_prefix(&second_state));
        assert_eq!(decode_remaining(&mut dec, &frame, total), data);
    }

    #[test]
    fn id_zero_entry_selected_for_id_zero_frame() {
        use crate::compress::encode_frame_with_settings;
        use crate::dict::{DictState, EncoderDictionary};
        let raw = b"some dictionary context that appears in the data too";
        let raw_state = DictState::Raw(Cow::Borrowed(raw));
        let full_bytes = crate::dict::valid_full_dict(7, b"other full dictionary content...");
        let full = EncoderDictionary::try_copy(&full_bytes, 3).unwrap();
        let full_state = DictState::Prepared(&full);
        let frame = encode_frame_with_settings(
            raw,
            false,
            3,
            None,
            &raw_dict_settings(raw, raw),
            NeverCancelled,
        )
        .unwrap();
        let mut dec = new_decoder();
        dec.ref_dict(Some(&raw_state)).unwrap();
        dec.ref_dict(Some(&full_state)).unwrap();
        dec.begin_set().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(&dec.workspace.window, raw);
        assert_eq!(decode_remaining(&mut dec, &frame, total), raw);
    }

    #[test]
    fn set_missing_nonzero_dict_id_errors_at_header_decode() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes1 = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes2 = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let bytes3 = crate::dict::valid_full_dict(3, b"dictionary content for id three.");
        let dict1 = EncoderDictionary::try_copy(&bytes1, 3).unwrap();
        let dict2 = EncoderDictionary::try_copy(&bytes2, 3).unwrap();
        let dict3 = EncoderDictionary::try_copy(&bytes3, 3).unwrap();
        let state1 = DictState::Prepared(&dict1);
        let state2 = DictState::Prepared(&dict2);
        let data = b"dictionary content for id three.";
        let frame = full_dict_frame(&dict3, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state1)).unwrap();
        dec.ref_dict(Some(&state2)).unwrap();
        dec.begin_with_registration().unwrap();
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
    fn single_registration_dict_id_mismatch_errors_at_header_decode() {
        use crate::dict::{DictState, EncoderDictionary};
        let wrong_bytes = crate::dict::valid_full_dict(1, b"wrong dictionary content here..");
        let right_bytes = crate::dict::valid_full_dict(2, b"right dictionary content here..");
        let wrong = EncoderDictionary::try_copy(&wrong_bytes, 3).unwrap();
        let right = EncoderDictionary::try_copy(&right_bytes, 3).unwrap();
        let wrong_state = DictState::Prepared(&wrong);
        let data = b"right dictionary content here..";
        let frame = full_dict_frame(&right, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&wrong_state)).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn nonzero_header_id_rejected_with_no_dict() {
        use crate::dict::EncoderDictionary;
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn nonzero_header_id_rejected_with_raw_dict() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let raw = b"some raw dictionary content";
        let raw_state = DictState::Raw(Cow::Borrowed(raw));
        let mut dec = new_decoder();
        dec.begin(Some(&raw_state)).unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
        // Same via a raw single registration.
        let mut dec2 = new_decoder();
        dec2.ref_dict(Some(&raw_state)).unwrap();
        dec2.begin_with_registration().unwrap();
        assert_eq!(feed(&mut dec2, &frame[..5], &mut dst), 0);
        assert_matches!(
            dec2.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn ref_prefix_consumed_once() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_prefix(&state).unwrap();
        assert_eq!(
            decode_one_with_registration(&mut dec, &frame).unwrap(),
            data
        );
        // Second frame without re-registration: prefix is consumed.
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
        dec.reset();
        dec.ref_prefix(&state).unwrap();
        assert_eq!(
            decode_one_with_registration(&mut dec, &frame).unwrap(),
            data
        );
    }

    #[test]
    fn ref_prefix_preserved_by_reset_session_only_before_start() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_prefix(&state).unwrap();
        dec.reset_session_only();
        assert_eq!(dec.next_src_size(), 0);
        assert_eq!(
            decode_one_with_registration(&mut dec, &frame).unwrap(),
            data
        );
    }

    #[test]
    fn ref_prefix_discarded_by_reset_session_only_after_start() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_prefix(&state).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        dec.reset_session_only();
        dec.begin_with_registration().unwrap();
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn reset_parameters_clears_set() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes1 = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes2 = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let dict1 = EncoderDictionary::try_copy(&bytes1, 3).unwrap();
        let dict2 = EncoderDictionary::try_copy(&bytes2, 3).unwrap();
        let state1 = DictState::Prepared(&dict1);
        let state2 = DictState::Prepared(&dict2);
        let data = b"dictionary content for id one..";
        let frame = full_dict_frame(&dict1, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state1)).unwrap();
        dec.ref_dict(Some(&state2)).unwrap();
        dec.reset_parameters().unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn reset_parameters_mid_frame_errors() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state)).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_matches!(dec.reset_parameters(), Err(Error::InvalidState));
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(decode_remaining(&mut dec, &frame, total), data);
    }

    #[test]
    fn ref_dict_and_ref_prefix_guarded_mid_frame() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes1 = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes2 = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let dict1 = EncoderDictionary::try_copy(&bytes1, 3).unwrap();
        let dict2 = EncoderDictionary::try_copy(&bytes2, 3).unwrap();
        let state1 = DictState::Prepared(&dict1);
        let state2 = DictState::Prepared(&dict2);
        let data = b"dictionary content for id one..";
        let frame = full_dict_frame(&dict1, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state1)).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_matches!(dec.ref_dict(Some(&state2)), Err(Error::InvalidState));
        assert_matches!(dec.ref_prefix(&state2), Err(Error::InvalidState));
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(decode_remaining(&mut dec, &frame, total), data);
        // FrameComplete allows registration again.
        dec.ref_dict(Some(&state2)).unwrap();
    }

    #[test]
    fn skippable_frame_selects_no_dict_and_consumes_prefix() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let skip = skippable_frame(b"ignored");
        let mut dec = new_decoder();
        dec.ref_prefix(&state).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &skip[..5], &mut dst), 0);
        assert_eq!(feed(&mut dec, &skip[5..8], &mut dst), 0);
        assert_eq!(dec.workspace.window, []);
        assert_eq!(feed(&mut dec, &skip[8..15], &mut dst), 0);
        assert_eq!(dec.next_src_size(), 0);
        // Prefix consumed by the skippable frame.
        dec.begin_with_registration().unwrap();
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn prefix_load_deferred_until_header_decode() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state)).unwrap();
        dec.begin_with_registration().unwrap();
        assert_eq!(dec.workspace.window, []);
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        assert_eq!(dec.workspace.window, []);
        let total = header_total_len(&frame, false);
        assert_eq!(feed(&mut dec, &frame[5..total], &mut dst), 0);
        assert_eq!(&dec.workspace.window, dict_prefix(&state));
        // Explicit begin also defers.
        let mut dec2 = new_decoder();
        dec2.begin(Some(&state)).unwrap();
        assert_eq!(dec2.workspace.window, []);
        assert_eq!(feed(&mut dec2, &frame[..5], &mut dst), 0);
        assert_eq!(dec2.workspace.window, []);
        assert_eq!(feed(&mut dec2, &frame[5..total], &mut dst), 0);
        assert_eq!(&dec2.workspace.window, dict_prefix(&state));
    }

    #[test]
    fn begin_explicit_overrides_registration_and_does_not_consume_prefix() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes_a = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes_b = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let dict_a = EncoderDictionary::try_copy(&bytes_a, 3).unwrap();
        let dict_b = EncoderDictionary::try_copy(&bytes_b, 3).unwrap();
        let state_a = DictState::Prepared(&dict_a);
        let state_b = DictState::Prepared(&dict_b);
        let data_a = b"dictionary content for id one..";
        let data_b = b"dictionary content for id two..";
        let frame_a = full_dict_frame(&dict_a, data_a);
        let frame_b = full_dict_frame(&dict_b, data_b);
        let mut dec = new_decoder();
        dec.ref_prefix(&state_a).unwrap();
        assert_eq!(
            decode_one_explicit(&mut dec, &frame_b, Some(&state_b)).unwrap(),
            data_b
        );
        // Prefix A survives the explicit frame.
        assert_eq!(
            decode_one_with_registration(&mut dec, &frame_a).unwrap(),
            data_a
        );
    }

    #[test]
    fn reset_clears_registration_session_and_parameters() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes1 = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes2 = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let dict1 = EncoderDictionary::try_copy(&bytes1, 3).unwrap();
        let dict2 = EncoderDictionary::try_copy(&bytes2, 3).unwrap();
        let state1 = DictState::Prepared(&dict1);
        let state2 = DictState::Prepared(&dict2);
        let data = b"dictionary content for id one..";
        let frame = full_dict_frame(&dict1, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state1)).unwrap();
        dec.ref_dict(Some(&state2)).unwrap();
        dec.reset();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }

    #[test]
    fn reset_session_only_preserves_set_before_start() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes1 = crate::dict::valid_full_dict(1, b"dictionary content for id one..");
        let bytes2 = crate::dict::valid_full_dict(2, b"dictionary content for id two..");
        let dict1 = EncoderDictionary::try_copy(&bytes1, 3).unwrap();
        let dict2 = EncoderDictionary::try_copy(&bytes2, 3).unwrap();
        let state1 = DictState::Prepared(&dict1);
        let state2 = DictState::Prepared(&dict2);
        let data = b"dictionary content for id two..";
        let frame = full_dict_frame(&dict2, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state1)).unwrap();
        dec.ref_dict(Some(&state2)).unwrap();
        dec.reset_session_only();
        assert_eq!(
            decode_one_with_registration(&mut dec, &frame).unwrap(),
            data
        );
    }

    // FUZ-style dict (id 1, reps 4/4/4, content A*16): Huffman 80 10,
    // three FSE stubs f0 03, then reps and content.
    fn fuz_dict_bytes() -> Vec<u8> {
        let mut d = vec![
            0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0, 0x80, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4,
            0, 0, 0, 4, 0, 0, 0, 4, 0, 0, 0,
        ];
        d.extend_from_slice(&[0x41; 16]);
        d
    }

    fn decode_with_dict_frame(frame: &[u8], dict_bytes: &[u8]) -> Result<Vec<u8>, Error> {
        use crate::dict::{DecoderDictionary, DictState};
        let dict = DecoderDictionary::try_new(dict_bytes).unwrap();
        let state = DictState::DecoderPrepared(&dict);
        decode_all_incremental(frame, false, Some(&state))
    }

    fn frame_with_dict_id1(body: &[u8]) -> Vec<u8> {
        let mut f = vec![0x28, 0xb5, 0x2f, 0xfd, 0x03, 0x00, 1, 0, 0, 0];
        f.extend_from_slice(body);
        f
    }

    #[test]
    fn dict_reps_discriminate_first_block() {
        // One literal X + RLE sequence LL=1, OF=0 (uses dict rep[0]=4),
        // ML=5 (8 bytes). Dict reps give XAAAXAAAX; REP_START[0]=1 would
        // give XXXXXXXXX.
        let frame = frame_with_dict_id1(&[
            0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
        ]);
        let out = decode_with_dict_frame(&frame, &fuz_dict_bytes()).unwrap();
        assert_eq!(out, b"XAAAXAAAX");
    }

    #[test]
    fn original_fuz_frame_decodes_with_dict() {
        let frame =
            frame_with_dict_id1(&[0x3d, 0x00, 0x00, 0x00, 0x01, 0x54, 0x00, 0x00, 0x05, 0x01]);
        let out = decode_with_dict_frame(&frame, &fuz_dict_bytes()).unwrap();
        assert_eq!(out, vec![0x41; 8]);
    }

    #[test]
    fn first_block_mode3_uses_dict_tables() {
        use crate::compress::fse::write_ncount_body;
        // Single-symbol FSE tables (log 5): OF=0, ML=5, LL=0. Content is
        // distinct so rep[1]=7 (not REP_START[1]=4) is observable.
        let mut entropy = vec![0x80, 0x10];
        let mut off = Vec::new();
        let mut n = vec![0i16; 32];
        n[0] = 32;
        write_ncount_body(&mut off, &n, 31, 5).unwrap();
        entropy.extend_from_slice(&off);
        let mut ml = Vec::new();
        let mut n = vec![0i16; 53];
        n[5] = 32;
        write_ncount_body(&mut ml, &n, 52, 5).unwrap();
        entropy.extend_from_slice(&ml);
        let mut ll = Vec::new();
        let mut n = vec![0i16; 36];
        n[0] = 32;
        write_ncount_body(&mut ll, &n, 35, 5).unwrap();
        entropy.extend_from_slice(&ll);
        for r in [4u32, 7, 3] {
            entropy.extend_from_slice(&r.to_le_bytes());
        }
        let mut dict = vec![0x37, 0xa4, 0x30, 0xec, 1, 0, 0, 0];
        dict.extend_from_slice(&entropy);
        dict.extend_from_slice(b"0123456789ABCDEF");
        // Raw literals 0, one mode-0xFC sequence, zero initial states,
        // end mark: LL=0, OF=0 -> offset rep[1]=7, ML=8.
        let frame = frame_with_dict_id1(&[0x2d, 0x00, 0x00, 0x00, 0x01, 0xfc, 0x00, 0x80]);
        let out = decode_with_dict_frame(&frame, &dict).unwrap();
        assert_eq!(out, b"9ABCDEF9");
    }

    #[test]
    fn first_block_treeless_uses_dict_huffman() {
        // Dict Huffman weights [1,1]: treeless stream 03 decodes byte 1.
        let frame = frame_with_dict_id1(&[0x2d, 0x00, 0x00, 0x13, 0x40, 0x00, 0x03, 0x00]);
        let out = decode_with_dict_frame(&frame, &fuz_dict_bytes()).unwrap();
        assert_eq!(out, vec![1]);
    }

    #[test]
    fn second_block_uses_its_own_tables_and_reps() {
        // Block 1 (non-last): literal X + RLE LL=1, OF=2 (explicit offset 3),
        // ML=5. Block 2 (last): literal Y + LL/ML mode 3 (reuse block 1),
        // OF RLE 0 -> offset = block 1 rep[0]=3, not dict rep[0]=4.
        let mut dict = fuz_dict_bytes();
        dict[28..].copy_from_slice(b"ABCDEFGHIJKLMNOP");
        let frame = frame_with_dict_id1(&[
            0x44, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x02, 0x05, 0x06, 0x35, 0x00, 0x00,
            0x08, 0x59, 0x01, 0xdc, 0x00, 0x01,
        ]);
        let out = decode_with_dict_frame(&frame, &dict).unwrap();
        assert_eq!(out, b"XOPXOPXOPYOPYOPYOP");
    }

    #[test]
    fn raw_dict_preserves_rep_start() {
        // Same body as the discriminating frame, but header dict ID 0 and a
        // raw dict: no entropy seeding, so REP_START[0]=1 -> all X.
        let mut frame = frame_with_dict_id1(&[
            0x45, 0x00, 0x00, 0x08, 0x58, 0x01, 0x54, 0x01, 0x00, 0x05, 0x01,
        ]);
        frame[6..10].fill(0);
        let dict = [0x41u8; 16];
        let out =
            decode_all_incremental(&frame, false, Some(&DictState::Raw(Cow::Borrowed(&dict))))
                .unwrap();
        assert_eq!(out, b"XXXXXXXXX");
    }

    fn decode_with_max_block_size(frame: &[u8], max_block_size: u32) -> Result<Vec<u8>, Error> {
        let mut dec = new_decoder();
        dec.set_d_parameter(DParameter::MaxBlockSize(max_block_size))?;
        dec.begin(None)?;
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

    fn capped_frame(data: &[u8], cap: usize) -> Vec<u8> {
        use crate::compress::{DEFAULT_MAX_BLOCK_SIZE, FrameSettings, encode_frame_with_settings};
        let settings = FrameSettings {
            block_size_max: cap,
            magicbytes: true,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            ..Default::default()
        };
        let _ = DEFAULT_MAX_BLOCK_SIZE;
        encode_frame_with_settings(data, false, 3, None, &settings, NeverCancelled).unwrap()
    }

    #[test]
    fn dparam_stored_set_get_round_trip() {
        let mut dec = new_decoder();
        assert_eq!(dec.get_d_parameter(DParameter::MaxBlockSize(0)).unwrap(), 0);
        assert_eq!(
            dec.get_d_parameter(DParameter::StableOutBuffer(false))
                .unwrap(),
            0
        );
        assert_eq!(
            dec.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap(),
            1024
        );
        assert_eq!(
            dec.get_d_parameter(DParameter::MaxBlockSize(1024)).unwrap(),
            1024
        );
        assert_matches!(
            dec.set_d_parameter(DParameter::MaxBlockSize(512)),
            Err(Error::InvalidArgument(_))
        );
        assert_eq!(
            dec.get_d_parameter(DParameter::MaxBlockSize(512)).unwrap(),
            1024
        );
        assert_eq!(
            dec.set_d_parameter(DParameter::StableOutBuffer(true))
                .unwrap(),
            1
        );
        assert_eq!(
            dec.get_d_parameter(DParameter::StableOutBuffer(true))
                .unwrap(),
            1
        );
    }

    #[test]
    fn set_d_parameter_mid_frame_rejected() {
        // C `ZSTD_DCtx_setParameter` requires `zdss_init`; reuse the
        // Uninitialized|FrameComplete guard.
        let frame = crate::compress::encode_frame(b"hello", false, 3).unwrap();
        let mut dec = new_decoder();
        dec.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap();
        dec.begin(None).unwrap();
        let mut dst = [0u8; 16];
        feed(&mut dec, &frame[..5], &mut dst);
        assert_matches!(
            dec.set_d_parameter(DParameter::MaxBlockSize(2048)),
            Err(Error::InvalidState)
        );
        // The rejected set did not change the stored value.
        assert_eq!(
            dec.get_d_parameter(DParameter::MaxBlockSize(2048)).unwrap(),
            1024
        );
    }

    #[test]
    fn max_block_size_cap_shrinks_effective_block_cap() {
        let mut dec = new_decoder();
        assert_eq!(dec.effective_block_cap(), 131_072);
        dec.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap();
        assert_eq!(dec.effective_block_cap(), 1024);
    }

    #[test]
    fn max_block_size_accepts_capped_frame() {
        let data = repeating_text_data(5_000);
        let frame = capped_frame(&data, 1024);
        assert_eq!(decode_with_max_block_size(&frame, 1024).unwrap(), data);
    }

    #[test]
    fn max_block_size_rejects_default_frame() {
        // Default frame: one block decoding 5000 bytes > 1024 cap.
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        assert_matches!(
            decode_with_max_block_size(&frame, 1024),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn max_block_size_rejects_raw_block_over_cap() {
        let frame = raw_frame(&vec![7u8; 2_000], false);
        assert_matches!(
            decode_with_max_block_size(&frame, 1024),
            Err(Error::InvalidBlock)
        );
        assert_eq!(
            decode_with_max_block_size(&raw_frame(&vec![7u8; 500], false), 1024).unwrap(),
            vec![7u8; 500]
        );
    }

    #[test]
    fn ref_dict_none_clears_registration() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
        let data = b"some full-dictionary content shared by the data";
        let frame = full_dict_frame(&dict, data);
        let mut dec = new_decoder();
        dec.ref_dict(Some(&state)).unwrap();
        dec.ref_dict(None).unwrap();
        dec.begin_with_registration().unwrap();
        let mut dst = [0u8; 16];
        assert_eq!(feed(&mut dec, &frame[..5], &mut dst), 0);
        let total = header_total_len(&frame, false);
        assert_matches!(
            dec.decompress_continue(&frame[5..total], &mut dst),
            Err(Error::InvalidHeader)
        );
    }
}
