//! Internal buffered decompressor wrapping `IncrementalDecoder`.
//!
//! Mirrors C `ZSTD_decompressStream`: input is accumulated until
//! `next_src_size()` bytes are available, blocks are decoded into a
//! staging buffer sized to the effective block cap, and staged output
//! is flushed to the caller `dst` when it fits. Internal only: no
//! public API (B.3.2a).

use crate::cancel::CancelCheck;
use crate::decompress::incremental::{IncrementalDecoder, NextInput, Stage};
use crate::dict::state::DictState;
use crate::error::Error;
use crate::parameters::DParameter;

/// Result of one `feed` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferedFeed {
    /// Bytes taken from `src` (all of it; buffered until the core chunk
    /// is complete).
    pub consumed: usize,
    /// Bytes written into `dst` by this call.
    pub produced: usize,
    /// C-style hint: 0 when the frame is complete and flushed, 1 when
    /// decoded but unflushed, otherwise an advisory next-input size.
    pub hint: usize,
    /// True only when the frame is complete and staged output is drained.
    pub frame_complete: bool,
}

/// Buffered decompressor wrapping `IncrementalDecoder`.
pub struct BufferedDecompressor<'a, C: CancelCheck + Copy> {
    core: IncrementalDecoder<'a, C>,
    in_buf: Vec<u8>,
    scratch: Vec<u8>,
    staged: Vec<u8>,
    stable_out: bool,
    expected_dst: Option<(usize, usize)>,
    failed: bool,
}

impl<'a, C: CancelCheck + Copy> BufferedDecompressor<'a, C> {
    /// Creates a buffered decompressor.
    pub fn new(magicless: bool, max_window_size: Option<u64>, stable_out: bool, cancel: C) -> Self {
        Self {
            core: IncrementalDecoder::new(magicless, max_window_size, cancel),
            in_buf: Vec::new(),
            scratch: vec![0u8; crate::compress::consts::BLOCKSIZE_MAX as usize],
            staged: Vec::new(),
            stable_out,
            expected_dst: None,
            failed: false,
        }
    }

    /// Begins a frame with an explicit dictionary.
    /// # Errors
    ///
    /// Currently always succeeds; the `Result` shape is retained for future dictionary validation.
    pub fn begin(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        self.core.begin(dict)?;
        self.in_buf.clear();
        self.staged.clear();
        self.expected_dst = None;
        self.failed = false;
        Ok(())
    }

    /// Begins a frame using the registered dictionary.
    /// # Errors
    ///
    /// Currently always succeeds; the `Result` shape is retained for future dictionary validation.
    pub fn begin_with_registration(&mut self) -> Result<(), Error> {
        self.core.begin_with_registration()?;
        self.in_buf.clear();
        self.staged.clear();
        self.expected_dst = None;
        self.failed = false;
        Ok(())
    }

    /// Registers a dictionary for the next frame.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_dict(&mut self, dict: Option<&'a DictState<'a>>) -> Result<(), Error> {
        self.core.ref_dict(dict)
    }

    /// Registers a dictionary prefix for the next frame.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn ref_prefix(&mut self, dict: &'a DictState<'a>) -> Result<(), Error> {
        self.core.ref_prefix(dict)
    }

    /// Resets session state, preserving the registration.
    pub fn reset_session_only(&mut self) {
        self.core.reset_session_only();
        self.in_buf.clear();
        self.staged.clear();
        self.expected_dst = None;
        self.failed = false;
    }

    /// Resets session and stored parameters.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame.
    pub fn reset_parameters(&mut self) -> Result<(), Error> {
        self.core.reset_parameters()?;
        self.in_buf.clear();
        self.staged.clear();
        self.expected_dst = None;
        self.failed = false;
        Ok(())
    }

    /// Resets session, registration and stored parameters.
    pub fn reset(&mut self) {
        self.core.reset();
        self.in_buf.clear();
        self.staged.clear();
        self.expected_dst = None;
        self.failed = false;
    }

    /// Sets a B.3.2b decompression parameter, returning the stored value.
    /// Delegates to the core's stage guard (`Uninitialized` /
    /// `FrameComplete` only); a `StableOutBuffer` change also updates
    /// this wrapper's stability flag.
    /// # Errors
    ///
    /// Returns `Error::InvalidState` when called mid-frame, and `Error::InvalidArgument` for unsupported or out-of-bounds parameters.
    pub fn set_d_parameter(&mut self, parameter: DParameter) -> Result<i32, Error> {
        let stored = self.core.set_d_parameter(parameter)?;
        if let DParameter::StableOutBuffer(enabled) = parameter {
            self.stable_out = enabled;
        }
        Ok(stored)
    }

    /// Reads a stored decompression parameter.
    /// # Errors
    ///
    /// Returns `Error::InvalidArgument` for an unsupported parameter.
    pub fn get_d_parameter(&self, parameter: DParameter) -> Result<i32, Error> {
        self.core.get_d_parameter(parameter)
    }

    fn sync_scratch_cap(&mut self) {
        let cap = self.core.effective_block_cap();
        if self.scratch.len() > cap {
            self.scratch.truncate(cap);
        }
    }

    /// Feeds `src` and writes decoded bytes into `dst`.
    /// # Errors
    ///
    /// Returns `Error` when the decoder has failed, `dst` violates stable-output, or decoding fails.
    pub fn feed(&mut self, src: &[u8], dst: &mut [u8]) -> Result<BufferedFeed, Error> {
        if self.failed {
            return Err(Error::InvalidState);
        }
        if self.stable_out {
            let key = (dst.as_ptr() as usize, dst.len());
            match self.expected_dst {
                None => self.expected_dst = Some(key),
                Some(prev) if prev != key => return Err(Error::InvalidState),
                _ => {}
            }
        }
        self.in_buf
            .try_reserve(src.len())
            .map_err(Error::OutOfMemory)?;
        self.in_buf.extend_from_slice(src);
        let consumed = src.len();
        loop {
            if matches!(self.core.stage(), Stage::Uninitialized) {
                self.core.begin_with_registration()?;
                continue;
            }
            if matches!(self.core.stage(), Stage::FrameComplete) {
                if self.in_buf.is_empty() {
                    break;
                }
                self.core.begin_with_registration()?;
                continue;
            }
            let need = self.core.next_src_size();
            if need == 0 || self.in_buf.len() < need {
                break;
            }
            self.sync_scratch_cap();
            let written = self
                .core
                .decompress_continue(&self.in_buf[..need], &mut self.scratch[..]);
            let written = match written {
                Ok(n) => n,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            };
            self.in_buf.drain(..need);
            if written > 0 {
                self.staged
                    .try_reserve(written)
                    .map_err(Error::OutOfMemory)?;
                self.staged.extend_from_slice(&self.scratch[..written]);
            }
            self.sync_scratch_cap();
        }
        let produced = self.staged.len().min(dst.len());
        dst[..produced].copy_from_slice(&self.staged[..produced]);
        self.staged.drain(..produced);
        let complete = matches!(self.core.stage(), Stage::FrameComplete) && self.staged.is_empty();
        let hint = if complete {
            0
        } else if matches!(self.core.stage(), Stage::FrameComplete) {
            1
        } else {
            let preload = match self.core.next_input() {
                NextInput::Block | NextInput::LastBlock => 3,
                _ => 0,
            };
            (self.core.next_src_size() + preload).saturating_sub(self.in_buf.len())
        };
        Ok(BufferedFeed {
            consumed,
            produced,
            hint,
            frame_complete: complete,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::NeverCancelled;
    use crate::compress::encode_frame_with_settings;
    use crate::dict::DictState;
    use crate::test_util::{
        prepared_dict_settings, raw_frame, repeating_text_data, skippable_frame,
    };
    use std::assert_matches;

    fn new_buffered<'a>(stable_out: bool) -> BufferedDecompressor<'a, NeverCancelled> {
        BufferedDecompressor::new(false, None, stable_out, NeverCancelled)
    }

    #[test]
    fn max_window_size_byte_cap_enforced_through_feed() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = BufferedDecompressor::new(false, Some(1024), false, NeverCancelled);
        let mut dst = vec![0u8; 32];
        assert_matches!(
            bd.feed(&frame, &mut dst),
            Err(e) if matches!(e, Error::InvalidHeader) && e.to_string() == "invalid frame header"
        );
        let mut ok = BufferedDecompressor::new(false, Some(1 << 27), false, NeverCancelled);
        assert_eq!(feed_all(&mut ok, &frame, 7, 32), data);
    }

    fn feed_all(
        bd: &mut BufferedDecompressor<'_, NeverCancelled>,
        frame: &[u8],
        src_chunk: usize,
        dst_len: usize,
    ) -> Vec<u8> {
        let mut dst = vec![0u8; dst_len];
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut last = BufferedFeed {
            consumed: 0,
            produced: 0,
            hint: 1,
            frame_complete: false,
        };
        while pos < frame.len() {
            let end = (pos + src_chunk).min(frame.len());
            last = bd.feed(&frame[pos..end], &mut dst).unwrap();
            assert_eq!(last.consumed, end - pos);
            out.extend_from_slice(&dst[..last.produced]);
            pos = end;
        }
        // Drain staged output with empty feeds until flushed.
        while !last.frame_complete {
            last = bd.feed(&[], &mut dst).unwrap();
            assert_eq!(last.consumed, 0);
            out.extend_from_slice(&dst[..last.produced]);
        }
        assert_eq!(last.hint, 0);
        out
    }

    fn drain_staged(
        bd: &mut BufferedDecompressor<'_, NeverCancelled>,
        dst: &mut [u8],
        out: &mut Vec<u8>,
    ) -> BufferedFeed {
        let mut last = BufferedFeed {
            consumed: 0,
            produced: 0,
            hint: 1,
            frame_complete: false,
        };
        while !last.frame_complete {
            last = bd.feed(&[], dst).unwrap();
            out.extend_from_slice(&dst[..last.produced]);
        }
        assert_eq!(last.hint, 0);
        last
    }

    #[test]
    fn byte_by_byte_feed_decodes_fully() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(false);
        let mut dst = vec![0u8; 16];
        let mut out = Vec::new();
        for byte in &frame {
            let r = bd.feed(std::slice::from_ref(byte), &mut dst).unwrap();
            assert_eq!(r.consumed, 1);
            out.extend_from_slice(&dst[..r.produced]);
        }
        let last = drain_staged(&mut bd, &mut dst, &mut out);
        assert_eq!(out, data);
        assert!(last.frame_complete);
    }

    #[test]
    fn hint_zero_only_when_complete_and_flushed() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(false);
        let mut dst = vec![0u8; 64];
        let first = bd.feed(&frame[..1], &mut dst).unwrap();
        assert_ne!(first.hint, 0);
        assert!(!first.frame_complete);
        let mut pos = 1usize;
        let mut last = first;
        while pos < frame.len() {
            let end = (pos + 8).min(frame.len());
            last = bd.feed(&frame[pos..end], &mut dst).unwrap();
            if pos + 8 < frame.len() {
                assert_ne!(last.hint, 0);
                assert!(!last.frame_complete);
            }
            pos = end;
        }
        if !last.frame_complete {
            let mut dummy = Vec::new();
            last = drain_staged(&mut bd, &mut dst, &mut dummy);
        }
        assert!(last.frame_complete);
    }

    #[test]
    fn stable_out_violation_rejected() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(true);
        let mut dst_a = vec![0u8; 16];
        bd.feed(&frame[..1], &mut dst_a).unwrap();
        let mut dst_b = vec![0u8; 16];
        assert_matches!(
            bd.feed(&frame[1..2], &mut dst_b),
            Err(e) if matches!(e, Error::InvalidState) && e.to_string() == "invalid state"
        );
        // Same buffer resumes (stability check made no core call).
        let produced = bd.feed(&frame[1..2], &mut dst_a).unwrap().produced;
        assert_eq!(produced, 0);
        assert_eq!(dst_a[..produced], []);
    }

    #[test]
    fn stable_out_same_dst_decodes() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(true);
        let mut dst = vec![0u8; 16];
        let mut out = Vec::new();
        for byte in &frame {
            let r = bd.feed(std::slice::from_ref(byte), &mut dst).unwrap();
            out.extend_from_slice(&dst[..r.produced]);
        }
        drain_staged(&mut bd, &mut dst, &mut out);
        assert_eq!(out, data);
    }

    #[test]
    fn multi_frame_stream_without_explicit_begin() {
        let data1 = repeating_text_data(5_000);
        let data2 = repeating_text_data(3_000);
        let frame1 = crate::compress::encode_frame(&data1, false, 3).unwrap();
        let frame2 = crate::compress::encode_frame(&data2, false, 3).unwrap();
        let mut bd = new_buffered(false);
        let out1 = feed_all(&mut bd, &frame1, 7, 32);
        assert_eq!(out1, data1);
        let out2 = feed_all(&mut bd, &frame2, 5, 32);
        assert_eq!(out2, data2);
    }

    #[test]
    fn dict_via_ref_dict() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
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
        let mut bd = new_buffered(false);
        bd.ref_dict(Some(&state)).unwrap();
        assert_eq!(feed_all(&mut bd, &frame, 7, 64), data);
    }

    #[test]
    fn dict_via_begin() {
        use crate::dict::{DictState, EncoderDictionary};
        let bytes = crate::dict::valid_full_dict(
            0xCAFE_BABE,
            b"some full-dictionary content shared by the data",
        );
        let dict = EncoderDictionary::try_copy(&bytes, 3).unwrap();
        let state = DictState::Prepared(&dict);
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
        let mut bd = new_buffered(false);
        bd.begin(Some(&state)).unwrap();
        assert_eq!(feed_all(&mut bd, &frame, 7, 64), data);
    }

    fn full_dict_frame_and_dict() -> (Vec<u8>, crate::dict::EncoderDictionary<'static>) {
        use crate::dict::EncoderDictionary;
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
        (frame, dict)
    }

    #[test]
    fn dict_via_ref_prefix_and_begin_with_registration() {
        let (frame, dict) = full_dict_frame_and_dict();
        let state = DictState::Prepared(&dict);
        let mut bd = new_buffered(false);
        bd.ref_prefix(&state).unwrap();
        bd.begin_with_registration().unwrap();
        assert_eq!(
            feed_all(&mut bd, &frame, 7, 64),
            b"some full-dictionary content shared by the data"
        );
        // Prefix is single-use; re-register before the next frame.
        let mut bd2 = new_buffered(false);
        bd2.ref_prefix(&state).unwrap();
        assert_eq!(
            feed_all(&mut bd2, &frame, 7, 64),
            b"some full-dictionary content shared by the data"
        );
    }

    #[test]
    fn reset_session_only_preserves_ref_dict() {
        let (frame, dict) = full_dict_frame_and_dict();
        let state = DictState::Prepared(&dict);
        let mut bd = new_buffered(false);
        bd.ref_dict(Some(&state)).unwrap();
        bd.reset_session_only();
        assert_eq!(
            feed_all(&mut bd, &frame, 7, 64),
            b"some full-dictionary content shared by the data"
        );
    }

    #[test]
    fn reset_parameters_clears_ref_dict_then_reset_restores() {
        let (frame, dict) = full_dict_frame_and_dict();
        let state = DictState::Prepared(&dict);
        let mut bd = new_buffered(false);
        bd.ref_dict(Some(&state)).unwrap();
        bd.reset_parameters().unwrap();
        let mut dst = vec![0u8; 16];
        let mut pos = 0usize;
        let mut err = None;
        while pos < frame.len() {
            let end = (pos + 7).min(frame.len());
            match bd.feed(&frame[pos..end], &mut dst) {
                Ok(_) => pos = end,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert_matches!(
            err,
            Some(e) if matches!(e, Error::InvalidHeader)
                && e.to_string() == "invalid frame header"
        );
        bd.reset();
        bd.ref_dict(Some(&state)).unwrap();
        assert_eq!(
            feed_all(&mut bd, &frame, 7, 64),
            b"some full-dictionary content shared by the data"
        );
    }

    #[test]
    fn skippable_then_frame() {
        let skip = skippable_frame(b"ignored");
        let mut bd = new_buffered(false);
        let mut dst = vec![0u8; 16];
        let mut last = BufferedFeed {
            consumed: 0,
            produced: 0,
            hint: 1,
            frame_complete: false,
        };
        for byte in &skip {
            last = bd.feed(std::slice::from_ref(byte), &mut dst).unwrap();
            assert_eq!(last.produced, 0);
        }
        assert_eq!(last.hint, 0);
        assert!(last.frame_complete);
        let frame = raw_frame(b"real", false);
        assert_eq!(feed_all(&mut bd, &frame, 1, 16), b"real");
    }

    #[test]
    fn dst_too_small_stages_without_poison() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(false);
        let mut tiny = vec![0u8; 1];
        let r = bd.feed(&frame, &mut tiny).unwrap();
        assert_eq!(r.produced, 1);
        assert_eq!(r.hint, 1);
        assert!(!r.frame_complete);
        let mut big = vec![0u8; 8_192];
        let r2 = bd.feed(&[], &mut big).unwrap();
        assert_eq!(r2.hint, 0);
        assert!(r2.frame_complete);
        let mut total = vec![tiny[0]];
        total.extend_from_slice(&big[..r2.produced]);
        assert_eq!(total, data);
        // Not poisoned: a fresh frame decodes afterwards.
        let frame2 = raw_frame(b"after", false);
        assert_eq!(feed_all(&mut bd, &frame2, 3, 16), b"after");
    }

    #[test]
    fn max_block_size_enforced_through_buffered_feed() {
        use crate::compress::{FrameSettings, encode_frame_with_settings};
        let data = repeating_text_data(5_000);
        let settings = FrameSettings {
            block_size_max: 1024,
            magicbytes: true,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            ..Default::default()
        };
        let capped =
            encode_frame_with_settings(&data, false, 3, None, &settings, NeverCancelled).unwrap();
        let mut bd = new_buffered(false);
        bd.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap();
        assert_eq!(feed_all(&mut bd, &capped, 7, 32), data);
        // Default frame (one 5000-byte block) exceeds the 1024 cap.
        let default_frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd2 = new_buffered(false);
        bd2.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap();
        let mut dst = vec![0u8; 32];
        let mut err = None;
        let mut pos = 0usize;
        while pos < default_frame.len() {
            let end = (pos + 7).min(default_frame.len());
            match bd2.feed(&default_frame[pos..end], &mut dst) {
                Ok(_) => pos = end,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert_matches!(err, Some(Error::InvalidBlock));
    }

    #[test]
    fn set_d_parameter_mid_frame_rejected() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(false);
        bd.set_d_parameter(DParameter::MaxBlockSize(1024)).unwrap();
        let mut dst = vec![0u8; 16];
        bd.feed(&frame[..1], &mut dst).unwrap();
        assert_matches!(
            bd.set_d_parameter(DParameter::MaxBlockSize(2048)),
            Err(Error::InvalidState)
        );
        assert_eq!(
            bd.get_d_parameter(DParameter::MaxBlockSize(2048)).unwrap(),
            1024
        );
    }

    #[test]
    fn partial_feeds_accumulate_exact_core_chunks() {
        let data = repeating_text_data(5_000);
        let frame = crate::compress::encode_frame(&data, false, 3).unwrap();
        let mut bd = new_buffered(false);
        let mut dst = vec![0u8; 16];
        let mut out = Vec::new();
        let mut pos = 0usize;
        let mut chunks = [2usize, 3, 4, 1, 5, 2][..].iter().cycle();
        while pos < frame.len() {
            let n = (*chunks.next().unwrap()).min(frame.len() - pos);
            let r = bd.feed(&frame[pos..pos + n], &mut dst).unwrap();
            assert_eq!(r.consumed, n);
            out.extend_from_slice(&dst[..r.produced]);
            pos += n;
        }
        drain_staged(&mut bd, &mut dst, &mut out);
        assert_eq!(out, data);
    }
}
