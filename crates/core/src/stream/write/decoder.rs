use crate::cancel::NeverCancelled;
use crate::dict::DictState;
use crate::error::Error;
use crate::parameters::DParameter;
use crate::workspace::DecompressWorkspace;
use std::io::{self, Write};
use std::num::NonZeroU8;

use super::wrappers::AutoFlushDecoder;

/// A writer-side decoder.
///
/// Eager read-all: compressed bytes are buffered while written, and on
/// `flush`/`finish` the whole buffered input is decompressed and written to
/// the underlying writer. True incremental streaming lands in Phase 5.
pub struct Decoder<'a, W> {
    pub(super) writer: W,
    pub(super) dictionary: Option<DictState<'a>>,
    pub(super) input: Vec<u8>,
    pub(super) workspace: DecompressWorkspace,
    pub(super) out: Vec<u8>,
    pub(super) finished: bool,
    pub(super) window_log_max: Option<NonZeroU8>,
    pub(super) magicbytes: Option<bool>,
    pub(super) stable_out_buffer: bool,
    pub(super) max_block_size: u32,
    pub(super) pledged_src_size: Option<u64>,
}

/// Shared constructor state for `Decoder`: all fields that do not require
/// runtime allocation, with the given `writer` and `dictionary`.
pub(super) const fn decoder_base<W: Write>(
    writer: W,
    dictionary: Option<DictState<'_>>,
) -> Decoder<'_, W> {
    Decoder {
        writer,
        dictionary,
        input: Vec::new(),
        workspace: DecompressWorkspace::new(),
        out: Vec::new(),
        finished: false,
        window_log_max: Some(crate::stream::WINDOWLOG_LIMIT_DEFAULT),
        magicbytes: None,
        stable_out_buffer: false,
        max_block_size: 0,
        pledged_src_size: None,
    }
}

impl<'a, W: Write> Decoder<'a, W> {
    /// Acquires a reference to the underlying writer.
    pub const fn get_ref(&self) -> &W {
        &self.writer
    }

    /// Acquires a mutable reference to the underlying writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    /// Returns the inner `Write`.
    pub fn into_inner(self) -> W {
        self.writer
    }

    /// Return a recommendation for the size of data to write at once.
    #[must_use]
    pub const fn recommended_input_size() -> usize {
        128 * 1024
    }

    /// Returns a wrapper around `self` that is intended to flush the stream on drop.
    pub const fn auto_flush(self) -> AutoFlushDecoder<'a, W> {
        AutoFlushDecoder {
            decoder: Some(self),
            on_flush: None,
        }
    }

    /// Returns a decoder that is intended to flush the stream on drop.
    ///
    /// Calls the given callback with the result from `flush()`. This runs during drop,
    /// so it's important that the provided callback doesn't panic. It is not called if
    /// the wrapped writer panicked.
    pub const fn on_flush<F: FnMut(Result<(), Error>)>(self, f: F) -> AutoFlushDecoder<'a, W, F> {
        AutoFlushDecoder {
            decoder: Some(self),
            on_flush: Some(f),
        }
    }

    /// Sets the given zstd decompression parameter.
    ///
    /// Applied parameters: `WindowLogMax` (stored; eager decompression enforces
    /// the bound at decompress time), `MaxBlockSize` (stored; enforced at
    /// decompress time) and `Format` (magicbytes expectation).
    ///
    /// # Errors
    ///
    /// Returns an error if the parameter is out of range.
    pub const fn set_parameter(&mut self, parameter: DParameter) -> Result<(), Error> {
        let Self {
            window_log_max,
            magicbytes,
            stable_out_buffer,
            max_block_size,
            ..
        } = &mut *self;
        crate::stream::apply_dparam_to(
            window_log_max,
            magicbytes,
            stable_out_buffer,
            max_block_size,
            parameter,
        )
    }

    /// Sets the expected size of the input.
    ///
    /// The pledged size is validated at flush/finish time: a decompressed
    /// size that differs from the pledged size errors.
    pub const fn set_pledged_src_size(&mut self, size: Option<u64>) {
        self.pledged_src_size = size;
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

impl<W: Write> Write for Decoder<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.finished {
            return Err(Error::InvalidState.into());
        }
        self.input.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.input.is_empty() {
            return Ok(());
        }
        self.workspace.clear();
        self.out.clear();
        crate::decompress::frame::decompress_all_with_dict_into_workspace(
            crate::decompress::frame::DecoderPipeline {
                data: &self.input,
                single_frame: false,
                dict: self.dictionary.as_ref(),
                max_window_size: crate::decompress::frame::window_log_max_bytes(
                    self.window_log_max,
                ),
                magicbytes: self.magicbytes,
                max_block_size: self.max_block_size,
                cancel: NeverCancelled,
            },
            &mut self.workspace,
            &mut self.out,
        )
        .map_err(io::Error::from)?;
        if let Some(pledged) = self.pledged_src_size
            && pledged != self.out.len() as u64
        {
            return Err(
                Error::InvalidArgument("pledged size does not match decompressed size").into(),
            );
        }
        self.writer.write_all(&self.out)?;
        self.writer.flush()?;
        self.input.clear();
        Ok(())
    }
}
