//! Internal incremental compressor (B.3.3.2): chunked `compressStream2`
//! semantics over the per-block primitives. Internal only: no public API.

use crate::cancel::CancelCheck;
use crate::dict::state::dict_prefix;
use crate::error::Error;
use crate::workspace::CompressWorkspace;
use std::num::NonZeroU8;
use xxhash_rust::xxh64::Xxh64;

use super::frame::settings::ResolvedFrame;
use super::frame::{
    FrameSettings, LoadChunkInput, ResolveHeaderInitInput, encode_load_chunk, init_frame_state,
    resolve_header_init, write_epilogue, write_frame_header_once,
};
use crate::compress::block::FrameShared;
#[cfg(feature = "parallel")]
use crate::compress::mt::IncrementalMtState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Directive controlling how much input a `compress` call encodes.
pub enum EndDirective {
    /// Encode input without forcing a block boundary.
    Continue,
    /// Encode all buffered input as a block.
    Flush,
    /// Encode input as the last block and finish the frame.
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Result of one `compress` call.
pub struct IncrementalResult {
    /// Bytes taken from `src`.
    pub consumed: usize,
    /// Bytes written into `dst`.
    pub produced: usize,
    /// Bytes still buffered for a later call.
    pub remaining: usize,
}

pub(crate) fn flush_vec_out(out_buff: &mut Vec<u8>, dst: &mut [u8]) -> usize {
    let produced = out_buff.len().min(dst.len());
    if produced > 0 {
        dst[..produced].copy_from_slice(&out_buff[..produced]);
        out_buff.drain(..produced);
    }
    produced
}

pub(crate) fn pledged_mismatch(pledged: Option<u64>, fed: usize, directive: EndDirective) -> bool {
    pledged.is_some_and(|p| fed as u64 > p || (directive == EndDirective::End && fed as u64 != p))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Uninitialized,
    Initialized,
    FrameComplete,
}

/// Frame header decisions fixed at construction: whether the header carries
/// the content size and whether a content checksum is emitted.
#[derive(Debug, Clone, Copy)]
struct FrameFlags {
    include_contentsize: bool,
    with_checksum: bool,
}

/// Monotonic frame progression within one frame: header written, last block
/// encoded, epilogue written. All three reset together on `reset_session`.
#[derive(Debug, Clone, Copy)]
struct FrameProgress {
    header_emitted: bool,
    ended: bool,
    frame_ended: bool,
}

impl FrameProgress {
    const fn initial() -> Self {
        Self {
            header_emitted: false,
            ended: false,
            frame_ended: false,
        }
    }
}

/// Incremental (streaming) compressor over `FrameSettings`.
pub struct IncrementalCompressor<'a, C: CancelCheck> {
    settings: &'a FrameSettings<'a>,
    level: i32,
    window_log: Option<NonZeroU8>,
    pledged: Option<u64>,
    src_size_hint: u32,
    frame_flags: FrameFlags,
    /// `nbWorkers` (C `ZSTD_c_nbWorkers`): `0`/`1` take the serial path;
    /// `> 1` delegates to the streaming MT state machine (`parallel`
    /// feature; without it, the serial path is used).
    #[cfg(feature = "parallel")]
    nb_workers: u32,
    #[cfg(feature = "parallel")]
    mt: Option<IncrementalMtState<'a>>,
    cancel: C,
    stage: Stage,
    resolved: Option<ResolvedFrame>,
    shared: Option<FrameShared>,
    workspace: CompressWorkspace,
    window: Vec<u8>,
    in_buff: Vec<u8>,
    out_buff: Vec<u8>,
    in_target: usize,
    fed: usize,
    consumed: usize,
    savings: isize,
    first_block: bool,
    frame_progress: FrameProgress,
    frame_pledged: Option<u64>,
    xxh: Xxh64,
    /// Buffered `inBuff` position (C `inBuffPos`): resets to 0 when the next
    /// block would exceed `inBuffSize` (`windowSize + blockSizeMax`).
    in_buff_pos: usize,
    /// Next block starts a non-contiguous `inBuff` segment (C `dictLimit` jump).
    in_buff_wrap_next: bool,
}

/// Configuration for [`IncrementalCompressor::new`]: the C
/// `init_compressStream2` parameter set (level, window log, settings,
/// pledged size, hint, content-size flag, checksum, worker count).
#[derive(Debug, Clone, Copy)]
pub struct IncrementalCompressorConfig<'a> {
    /// Compression level.
    pub level: i32,
    /// Window log override.
    pub window_log: Option<NonZeroU8>,
    /// Frame settings borrowed for the compressor's lifetime.
    pub settings: &'a FrameSettings<'a>,
    /// Pledged input size, if known.
    pub pledged: Option<u64>,
    /// Hint for the input size when `pledged` is unknown.
    pub src_size_hint: u32,
    /// Whether to include the content size in the header.
    pub include_contentsize: bool,
    /// Whether to emit a content checksum.
    pub with_checksum: bool,
    /// Number of workers (`nbWorkers`).
    pub nb_workers: u32,
}

impl<'a, C: CancelCheck> IncrementalCompressor<'a, C> {
    /// Creates a compressor from `config` and a cancellation check.
    pub const fn new(config: IncrementalCompressorConfig<'a>, cancel: C) -> Self {
        let IncrementalCompressorConfig {
            level,
            window_log,
            settings,
            pledged,
            src_size_hint,
            include_contentsize,
            with_checksum,
            nb_workers,
        } = config;
        #[cfg(not(feature = "parallel"))]
        let _ = nb_workers;
        Self {
            settings,
            level,
            window_log,
            pledged,
            src_size_hint,
            frame_flags: FrameFlags {
                include_contentsize,
                with_checksum,
            },
            #[cfg(feature = "parallel")]
            nb_workers,
            #[cfg(feature = "parallel")]
            mt: None,
            cancel,
            stage: Stage::Uninitialized,
            resolved: None,
            shared: None,
            workspace: CompressWorkspace::new(),
            window: Vec::new(),
            in_buff: Vec::new(),
            out_buff: Vec::new(),
            in_target: 0,
            fed: 0,
            consumed: 0,
            savings: 0,
            first_block: true,
            frame_progress: FrameProgress::initial(),
            frame_pledged: None,
            xxh: Xxh64::new(0),
            in_buff_pos: 0,
            in_buff_wrap_next: false,
        }
    }

    /// Total `Vec::capacity()` held by this compressor's workspace.
    pub const fn workspace_capacity(&self) -> usize {
        self.workspace.capacity()
    }

    /// Resets session state, keeping the initial settings.
    pub fn reset_session(&mut self) {
        #[cfg(feature = "parallel")]
        if let Some(mt) = &mut self.mt {
            mt.reset_session();
        }
        self.stage = Stage::Uninitialized;
        self.resolved = None;
        self.shared = None;
        self.window.clear();
        self.in_buff.clear();
        self.out_buff.clear();
        self.in_target = 0;
        self.fed = 0;
        self.consumed = 0;
        self.savings = 0;
        self.first_block = true;
        self.frame_progress = FrameProgress::initial();
        self.frame_pledged = None;
        self.xxh.reset(0);
        self.in_buff_pos = 0;
        self.in_buff_wrap_next = false;
    }

    fn init_frame(&mut self, first_len: usize, directive: EndDirective) -> Result<(), Error> {
        let auto = if directive == EndDirective::End && self.pledged.is_none() {
            Some(first_len as u64)
        } else {
            None
        };
        let frame_pledged = self.pledged.or(auto);
        let params_size = match frame_pledged {
            Some(p) => p,
            None => u64::from(self.src_size_hint),
        };
        let header_content_size = if self.frame_flags.include_contentsize {
            frame_pledged
        } else {
            None
        };
        let single_check = if self.frame_flags.include_contentsize {
            frame_pledged
        } else {
            None
        };
        let resolved = resolve_header_init(&ResolveHeaderInitInput::from_pledged(
            self.level,
            self.window_log,
            self.settings,
            params_size,
            header_content_size,
            single_check,
            self.frame_flags.with_checksum,
        ))?;
        self.workspace.clear();
        let shared = init_frame_state(&resolved, &self.workspace, true, self.settings);
        self.window = match &self.settings.dictionary {
            Some(d) => dict_prefix(d).to_vec(),
            None => Vec::new(),
        };
        self.in_target = resolved.block_size_max
            + usize::from(frame_pledged == Some(resolved.block_size_max as u64));
        self.resolved = Some(resolved);
        self.shared = Some(shared);
        self.xxh = Xxh64::new(0);
        self.frame_pledged = frame_pledged;
        self.stage = Stage::Initialized;
        Ok(())
    }

    fn flush_out(&mut self, dst: &mut [u8]) -> usize {
        flush_vec_out(&mut self.out_buff, dst)
    }

    fn ensure_header(&mut self) -> Result<(), Error> {
        if self.frame_progress.header_emitted {
            return Ok(());
        }
        let Some(resolved) = &self.resolved else {
            return Err(Error::InvalidState);
        };
        write_frame_header_once(&resolved.header, self.settings, &mut self.out_buff)?;
        self.frame_progress.header_emitted = true;
        Ok(())
    }

    fn encode_pending_load(&mut self, load_len: usize, is_last: bool) -> Result<(), Error> {
        let load: Vec<u8> = self.in_buff.drain(..load_len).collect();
        self.window.extend_from_slice(&load);
        self.ensure_header()?;
        let Some(resolved) = &self.resolved else {
            return Err(Error::InvalidState);
        };
        let prefix_len = resolved.prefix_len;
        let block_size_max = resolved.block_size_max;
        let target = resolved.target;
        let params = resolved.params;
        let checksum = resolved.header.checksum;
        if checksum {
            self.xxh.update(&load);
        }
        let start = self.consumed;
        encode_load_chunk(LoadChunkInput {
            window: &self.window,
            prefix_len,
            block_size_max,
            target,
            params,
            shared: self.shared.as_mut().ok_or(Error::InvalidState)?,
            workspace: &mut self.workspace,
            out: &mut self.out_buff,
            cancel: &self.cancel,
            external_seqs: None,
            load_start: start,
            load_end: start + load_len,
            is_last,
            first_block: &mut self.first_block,
            savings: &mut self.savings,
            buffered: true,
            in_buff_pos: &mut self.in_buff_pos,
            in_buff_wrap_next: &mut self.in_buff_wrap_next,
        })?;
        if let Some(shared) = &self.shared {
            self.workspace.row_hash_salt = shared.row_hash_salt;
            self.workspace.row_hash_salt_entropy = shared.row_hash_salt_entropy;
        }
        self.consumed += load_len;
        if is_last && !load.is_empty() {
            self.frame_progress.ended = true;
        }
        Ok(())
    }

    fn finish_epilogue(&mut self) -> Result<(), Error> {
        self.ensure_header()?;
        let checksum = match &self.resolved {
            Some(r) if r.header.checksum => {
                Some(u32::try_from(self.xxh.digest() & 0xFFFF_FFFF).unwrap_or(0))
            }
            _ => None,
        };
        write_epilogue(self.frame_progress.ended, checksum, &mut self.out_buff);
        self.frame_progress.frame_ended = true;
        Ok(())
    }

    /// Compresses `src` into `dst` under `directive`.
    /// # Errors
    ///
    /// Returns `Error` when cancelled, the pledged size mismatches the input, or encoding fails.
    pub fn compress(
        &mut self,
        src: &[u8],
        dst: &mut [u8],
        directive: EndDirective,
    ) -> Result<IncrementalResult, Error> {
        #[cfg(feature = "parallel")]
        if self.nb_workers > 1 {
            let mt = self.mt.get_or_insert_with(|| {
                IncrementalMtState::new(
                    self.settings,
                    self.level,
                    self.window_log,
                    self.pledged,
                    self.src_size_hint,
                    self.frame_flags.include_contentsize,
                    self.frame_flags.with_checksum,
                )
            });
            return mt.compress_stream2(src, dst, directive, &self.cancel);
        }
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if self.stage == Stage::FrameComplete {
            self.reset_session();
        }
        if self.frame_progress.frame_ended {
            let produced = self.flush_out(dst);
            if self.out_buff.is_empty() {
                self.stage = Stage::FrameComplete;
                if src.is_empty() {
                    return Ok(IncrementalResult {
                        consumed: 0,
                        produced,
                        remaining: 0,
                    });
                }
                self.reset_session();
            } else {
                return Ok(IncrementalResult {
                    consumed: 0,
                    produced,
                    remaining: self.out_buff.len(),
                });
            }
        }
        if self.stage == Stage::Uninitialized {
            self.init_frame(src.len(), directive)?;
        }
        self.in_buff
            .try_reserve(src.len())
            .map_err(Error::OutOfMemory)?;
        self.in_buff.extend_from_slice(src);
        self.fed += src.len();
        if pledged_mismatch(self.frame_pledged, self.fed, directive) {
            return Err(Error::InvalidArgument(
                "pledged size does not match actual input size",
            ));
        }
        match directive {
            EndDirective::Continue => {
                while self.in_buff.len() >= self.in_target {
                    let load_len = self.in_target;
                    self.encode_pending_load(load_len, false)?;
                    self.in_target = self.resolved.as_ref().map_or(0, |r| r.block_size_max);
                }
            }
            EndDirective::Flush => {
                if !self.in_buff.is_empty() {
                    let load_len = self.in_buff.len();
                    self.encode_pending_load(load_len, false)?;
                }
            }
            EndDirective::End => {
                if !self.in_buff.is_empty() {
                    let load_len = self.in_buff.len();
                    self.encode_pending_load(load_len, true)?;
                }
                self.finish_epilogue()?;
            }
        }
        let produced = self.flush_out(dst);
        let remaining = self.out_buff.len();
        if directive == EndDirective::End && remaining == 0 {
            self.stage = Stage::FrameComplete;
        }
        Ok(IncrementalResult {
            consumed: src.len(),
            produced,
            remaining,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::FrameSettings;
    use crate::compress::block::DEFAULT_MAX_BLOCK_SIZE;
    use crate::dict::state::DictState;
    use crate::error::Error;
    use crate::test_util::{decompress_golden, no_dict_settings, raw_dict_settings};
    use std::assert_matches;
    use std::borrow::Cow;
    use std::path::PathBuf;

    fn kind0(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| b'A' + u8::try_from(i % 26).unwrap_or(0))
            .collect()
    }

    fn kind2(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| {
                if i % 97 == 0 {
                    b'X'
                } else {
                    b'a' + u8::try_from(i % 23).unwrap_or(0)
                }
            })
            .collect()
    }

    fn dict_src() -> (Vec<u8>, Vec<u8>) {
        let dict = kind0(4096);
        let mut src = dict.clone();
        for i in 4096..5000 {
            src.push(b'B' + u8::try_from(i % 26).unwrap_or(0));
        }
        (dict, src)
    }

    fn settings_for(
        pledged: Option<u64>,
        include_contentsize: bool,
        block_size_max: usize,
        dictionary: Option<DictState<'_>>,
    ) -> FrameSettings<'_> {
        FrameSettings {
            block_size_max,
            magicbytes: true,
            content_size: if include_contentsize { pledged } else { None },
            dictionary,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(format!("../../tests/data/compressStream2/{name}")),
        )
        .unwrap()
    }

    fn run_stream(
        settings: &FrameSettings<'_>,
        pledged: Option<u64>,
        hint: u32,
        with_checksum: bool,
        steps: &[(usize, EndDirective)],
        data: &[u8],
    ) -> Vec<u8> {
        run_stream_nb(settings, pledged, hint, with_checksum, steps, data, 0)
    }

    fn compress_steps(
        comp: &mut IncrementalCompressor<'_, NeverCancelled>,
        data: &[u8],
        steps: &[(usize, EndDirective)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dst = vec![0u8; 1 << 20];
        let mut off = 0usize;
        for &(len, dir) in steps {
            let r = comp.compress(&data[off..off + len], &mut dst, dir).unwrap();
            assert_eq!(r.consumed, len);
            assert_eq!(r.remaining, 0);
            out.extend_from_slice(&dst[..r.produced]);
            off += len;
        }
        assert_eq!(off, data.len());
        out
    }

    fn run_stream_nb(
        settings: &FrameSettings<'_>,
        pledged: Option<u64>,
        hint: u32,
        with_checksum: bool,
        steps: &[(usize, EndDirective)],
        data: &[u8],
        nb_workers: u32,
    ) -> Vec<u8> {
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings,
                pledged,
                src_size_hint: hint,
                include_contentsize: settings.content_size.is_some(),
                with_checksum,
                nb_workers,
            },
            NeverCancelled,
        );
        compress_steps(&mut comp, data, steps)
    }

    fn one_shot(data: &[u8], settings: &FrameSettings<'_>, with_checksum: bool) -> Vec<u8> {
        crate::compress::encode_frame_with_settings(
            data,
            with_checksum,
            3,
            None,
            settings,
            NeverCancelled,
        )
        .unwrap()
    }

    #[test]
    fn golden_cont1000_unknown() {
        let data = kind0(5000);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::End),
        ];
        assert_eq!(
            run_stream(&settings, None, 0, false, &steps, &data),
            fixture("cont1000-unknown-l3.zst")
        );
    }

    #[test]
    fn golden_flush1000_pledged_header_once_and_flush_forces_block() {
        let data = kind0(5000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: Some(5000),
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 1 << 20];
        let mut out = Vec::new();
        let mut produced = Vec::new();
        for (chunk, dir) in [
            (&data[..1000], EndDirective::Flush),
            (&data[1000..2000], EndDirective::Continue),
            (&data[2000..3000], EndDirective::Continue),
            (&data[3000..4000], EndDirective::Continue),
            (&data[4000..], EndDirective::End),
        ] {
            let r = comp.compress(chunk, &mut dst, dir).unwrap();
            produced.push(r.produced);
            out.extend_from_slice(&dst[..r.produced]);
        }
        // Header+first block on flush; nothing until e_end (header written once).
        assert_eq!(produced, [44, 0, 0, 0, 11]);
        assert_eq!(out, fixture("flush1000-pledged-l3.zst"));
    }

    #[test]
    fn golden_flush32768_pledged() {
        let data = kind2(200_000);
        let settings = settings_for(Some(200_000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (32768, EndDirective::Flush),
            (32768, EndDirective::Flush),
            (32768, EndDirective::Flush),
            (32768, EndDirective::Flush),
            (32768, EndDirective::Flush),
            (32768, EndDirective::Flush),
            (3392, EndDirective::End),
        ];
        assert_eq!(
            run_stream(&settings, Some(200_000), 0, false, &steps, &data),
            fixture("flush32768-pledged-l3.zst")
        );
    }

    #[test]
    fn golden_cont50k_pledged_byte_identical_to_one_shot() {
        let data = kind2(200_000);
        let settings = settings_for(Some(200_000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::End),
        ];
        let golden = fixture("cont50k-pledged-l3.zst");
        assert_eq!(
            run_stream(&settings, Some(200_000), 0, false, &steps, &data),
            golden
        );
        assert_eq!(
            one_shot(&data, &no_dict_settings(&data), false),
            golden,
            "e_continue-only pledged stream equals the Rust one-shot frame"
        );
    }

    #[test]
    fn golden_cont50k_unknown_hint200_000() {
        let data = kind2(200_000);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::End),
        ];
        assert_eq!(
            run_stream(&settings, None, 200_000, false, &steps, &data),
            fixture("cont50k-unknown-hint200000-l3.zst")
        );
    }

    #[test]
    fn golden_cont50k_unknown_hint1000_adapts_parameters() {
        let data = kind2(200_000);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::End),
        ];
        let out = run_stream(&settings, None, 1000, false, &steps, &data);
        assert_eq!(out, fixture("cont50k-unknown-hint1000-l3.zst"));
        assert_ne!(out.len(), fixture("cont50k-pledged-l3.zst").len());
    }

    #[test]
    fn hint_ignored_when_pledged_known() {
        let data = kind2(200_000);
        let settings = settings_for(Some(200_000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::Continue),
            (50000, EndDirective::End),
        ];
        assert_eq!(
            run_stream(&settings, Some(200_000), 1000, false, &steps, &data),
            fixture("cont50k-pledged-l3.zst")
        );
    }

    #[test]
    fn golden_maxblock4096_cont_byte_identical_to_one_shot() {
        let data = kind0(20000);
        let settings = settings_for(Some(20000), true, 4096, None);
        let steps = [
            (4096, EndDirective::Continue),
            (4096, EndDirective::Continue),
            (4096, EndDirective::Continue),
            (4096, EndDirective::Continue),
            (3616, EndDirective::End),
        ];
        let golden = fixture("maxblock4096-cont-pledged-l3.zst");
        assert_eq!(
            run_stream(&settings, Some(20000), 0, false, &steps, &data),
            golden
        );
        let one_shot_settings = FrameSettings {
            block_size_max: 4096,
            ..no_dict_settings(&data)
        };
        assert_eq!(one_shot(&data, &one_shot_settings, false), golden);
    }

    #[test]
    fn golden_maxblock4096_flush1024() {
        let data = kind0(20000);
        let settings = settings_for(Some(20000), true, 4096, None);
        let mut steps: Vec<(usize, EndDirective)> = vec![(1024, EndDirective::Flush); 19];
        steps.push((544, EndDirective::End));
        assert_eq!(
            run_stream(&settings, Some(20000), 0, false, &steps, &data),
            fixture("maxblock4096-flush1024-pledged-l3.zst")
        );
    }

    #[test]
    fn golden_checksum_flush1000_checksum_only_at_end() {
        let data = kind0(5000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: Some(5000),
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: true,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 1 << 20];
        let first = comp
            .compress(&data[..1000], &mut dst, EndDirective::Flush)
            .unwrap();
        assert_eq!(first.produced, 44);
        assert_eq!(first.remaining, 0);
        let mut out = dst[..first.produced].to_vec();
        let mut idx = 0usize;
        for chunk in data[1000..].chunks(1000) {
            idx += 1;
            let dir = if idx < 4 {
                EndDirective::Continue
            } else {
                EndDirective::End
            };
            let r = comp.compress(chunk, &mut dst, dir).unwrap();
            out.extend_from_slice(&dst[..r.produced]);
        }
        assert_eq!(out, fixture("checksum-flush1000-pledged-l3.zst"));
        // Checksum (XXH64 truncated) appears only as the final 4 bytes.
        let checksum = crate::format::checksum::checksum(&data);
        assert_eq!(&out[out.len() - 4..], &checksum.to_le_bytes());
    }

    #[test]
    fn golden_dict_raw_flush1000() {
        let (dict, data) = dict_src();
        let dict_state = DictState::Raw(Cow::Borrowed(&dict));
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, Some(dict_state));
        let steps = [
            (1000, EndDirective::Flush),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::End),
        ];
        assert_eq!(
            run_stream(&settings, Some(5000), 0, false, &steps, &data),
            fixture("dict-raw-flush1000-pledged-l3.zst")
        );
    }

    #[test]
    fn golden_dict_raw_cont_byte_identical_to_one_shot() {
        let (dict, data) = dict_src();
        let dict_state = DictState::Raw(Cow::Borrowed(&dict));
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, Some(dict_state));
        let steps = [(2500, EndDirective::Continue), (2500, EndDirective::End)];
        let golden = fixture("dict-raw-cont-pledged-l3.zst");
        assert_eq!(
            run_stream(&settings, Some(5000), 0, false, &steps, &data),
            golden
        );
        assert_eq!(
            one_shot(&data, &raw_dict_settings(&dict, &data), false),
            golden
        );
    }

    #[test]
    fn golden_contentflag0_cont() {
        let data = kind0(5000);
        let settings = settings_for(Some(5000), false, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [(2500, EndDirective::Continue), (2500, EndDirective::End)];
        assert_eq!(
            run_stream(&settings, Some(5000), 0, false, &steps, &data),
            fixture("contentflag0-cont-pledged-l3.zst")
        );
    }

    #[test]
    fn empty_end_writes_empty_last_raw_block() {
        let data = kind0(1000);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: None,
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 64];
        let r = comp.compress(&[], &mut dst, EndDirective::End).unwrap();
        assert_eq!(r.produced, 9);
        assert_eq!(r.remaining, 0);
        assert_eq!(&dst[..r.produced], &fixture("empty-end-l3.zst"));
        // Second e_end starts a fresh frame.
        let r2 = comp.compress(&data, &mut dst, EndDirective::End).unwrap();
        assert_eq!(r2.produced, 44);
        assert_eq!(
            &dst[..r2.produced],
            &crate::compress::encode_frame(&data, false, 3).unwrap()
        );
    }

    #[test]
    fn remaining_to_flush_with_small_dst() {
        let data = kind0(5000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: Some(5000),
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 10];
        let mut out = Vec::new();
        let first = comp.compress(&data, &mut dst, EndDirective::Flush).unwrap();
        assert_eq!(first.consumed, 5000);
        assert_eq!(first.produced, 10);
        assert_eq!(first.remaining, 34);
        out.extend_from_slice(&dst[..first.produced]);
        let remaining_seq = [24usize, 14, 4, 0];
        for expected in remaining_seq {
            let r = comp.compress(&[], &mut dst, EndDirective::Flush).unwrap();
            assert_eq!(r.consumed, 0);
            assert_eq!(r.remaining, expected);
            out.extend_from_slice(&dst[..r.produced]);
        }
        // e_end after a flush with no new data writes an empty last block.
        let end = comp.compress(&[], &mut dst, EndDirective::End).unwrap();
        assert_eq!(end.produced, 3);
        assert_eq!(end.remaining, 0);
        out.extend_from_slice(&dst[..end.produced]);
        assert_eq!(out.len(), 47);
        assert_eq!(&out[out.len() - 3..], &[1, 0, 0]);
        assert_eq!(decompress_golden(&out, None), data);
    }

    #[test]
    fn flush_empty_first_produces_nothing_then_end() {
        let data = kind0(1000);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: None,
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 64];
        let r = comp.compress(&[], &mut dst, EndDirective::Flush).unwrap();
        assert_eq!(r.produced, 0);
        assert_eq!(r.remaining, 0);
        let r2 = comp.compress(&data, &mut dst, EndDirective::End).unwrap();
        assert_eq!(r2.produced, 43);
        assert_eq!(decompress_golden(&dst[..r2.produced], None), data);
    }

    #[test]
    fn pledged_mismatch_at_end_errors() {
        let data = kind0(2000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: Some(5000),
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 64];
        comp.compress(&data[..1000], &mut dst, EndDirective::Continue)
            .unwrap();
        assert_matches!(
            comp.compress(&data[1000..], &mut dst, EndDirective::End),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: pledged size does not match actual input size"
        );
    }

    #[test]
    fn pledged_exceeded_errors() {
        let data = kind0(6000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: Some(5000),
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 0,
            },
            NeverCancelled,
        );
        let mut dst = vec![0u8; 64];
        assert_matches!(
            comp.compress(&data, &mut dst, EndDirective::Continue),
            Err(e) if matches!(e, Error::InvalidArgument(_))
                && e.to_string() == "invalid argument: pledged size does not match actual input size"
        );
    }

    #[test]
    fn nb_workers_1_byte_exact_vs_serial() {
        let data = kind0(5000);
        let settings = settings_for(Some(5000), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::Continue),
            (1000, EndDirective::End),
        ];
        let serial = run_stream_nb(&settings, Some(5000), 0, false, &steps, &data, 0);
        let one = run_stream_nb(&settings, Some(5000), 0, false, &steps, &data, 1);
        assert_eq!(one, serial);
        assert_eq!(decompress_golden(&serial, None), data);
    }

    #[cfg(feature = "parallel")]
    fn run_stream_nb_window(
        settings: &FrameSettings<'_>,
        pledged: Option<u64>,
        steps: &[(usize, EndDirective)],
        data: &[u8],
        nb_workers: u32,
        window_log: Option<NonZeroU8>,
    ) -> Vec<u8> {
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log,
                settings,
                pledged,
                src_size_hint: 0,
                include_contentsize: settings.content_size.is_some(),
                with_checksum: false,
                nb_workers,
            },
            NeverCancelled,
        );
        compress_steps(&mut comp, data, steps)
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn nb_workers_gt_1_roundtrip_not_byte_exact_vs_serial() {
        let data = kind2(2 * 1024 * 1024);
        let settings = settings_for(Some(data.len() as u64), true, DEFAULT_MAX_BLOCK_SIZE, None);
        let steps = [
            (512 * 1024, EndDirective::Continue),
            (512 * 1024, EndDirective::Continue),
            (512 * 1024, EndDirective::Continue),
            (512 * 1024, EndDirective::End),
        ];
        // Window 17 forces 1 MiB jobs (target_job_log floor 20), so MT
        // splits the frame while serial encodes it in one pass.
        let window = NonZeroU8::new(17);
        let serial =
            run_stream_nb_window(&settings, Some(data.len() as u64), &steps, &data, 0, window);
        let mt = run_stream_nb_window(&settings, Some(data.len() as u64), &steps, &data, 2, window);
        assert_ne!(mt, serial);
        assert_eq!(decompress_golden(&mt, None), data);
        assert_eq!(decompress_golden(&serial, None), data);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn nb_workers_gt_1_cancel_abandon_then_reset_reusable() {
        use crate::cancel::CancelFlag;
        let first = kind2(512 * 1024);
        let second = kind0(4096);
        let settings = settings_for(None, true, DEFAULT_MAX_BLOCK_SIZE, None);
        let flag = std::sync::Arc::new(CancelFlag::default());
        let mut comp = IncrementalCompressor::new(
            IncrementalCompressorConfig {
                level: 3,
                window_log: None,
                settings: &settings,
                pledged: None,
                src_size_hint: 0,
                include_contentsize: true,
                with_checksum: false,
                nb_workers: 2,
            },
            std::sync::Arc::clone(&flag),
        );
        let mut dst = vec![0u8; 1 << 20];
        comp.compress(&first, &mut dst, EndDirective::Continue)
            .unwrap();
        flag.cancel();
        assert_matches!(
            comp.compress(&[], &mut dst, EndDirective::Continue),
            Err(e) if matches!(e, Error::Cancelled) && e.to_string() == "operation cancelled"
        );
        flag.reset();
        assert!(!flag.is_cancelled());
        let r = comp.compress(&second, &mut dst, EndDirective::End).unwrap();
        assert_eq!(r.remaining, 0);
        assert_eq!(decompress_golden(&dst[..r.produced], None), second);
    }
}
