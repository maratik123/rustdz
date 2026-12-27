use crate::dict::{DecoderDictionary, DictState, EncoderDictionary};
use crate::error::Error;
#[cfg(feature = "rayon")]
use crate::parallel::RayonExecutor;
#[cfg(feature = "parallel")]
use crate::parallel::{BlockExecutor, SequentialExecutor};
use crate::parameters::validate_level;
#[cfg(feature = "parallel")]
use crate::stream::sync_parallel::{self, ParallelState};
use std::borrow::Cow;
use std::fmt;
use std::io::{self, Write};
#[cfg(feature = "parallel")]
use std::sync::Arc;

use super::decoder::{Decoder, decoder_base};
#[cfg(not(feature = "parallel"))]
use super::encoder::reserved_buffer;
use super::encoder::{Encoder, encoder_base};

/// Runs the work that a wrapper does when it is dropped.
///
/// This work calls the wrapped writer and the callback, which may panic. If
/// the wrapper is being dropped by a panic that unwinds the stack, a second
/// panic leaving `drop()` would abort the process: it stops here instead.
fn run_on_drop<F: FnOnce()>(f: F) {
    if !std::thread::panicking() {
        return f();
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    if let Err(panic) = result {
        // Dropping a payload runs arbitrary code, which could panic too.
        std::mem::forget(panic);
    }
}

/// Error returned by [`Encoder::try_finish`] on failure.
///
/// Carries the unfinished `Encoder<W>` (wrapped in a box) and the underlying
/// [`Error`] so the caller can retry after fixing the underlying writer, e.g.
/// to resume a failed write. Boxing the tuple keeps the error variant small,
/// matching the `std::io::IntoInnerError` pattern.
pub struct FinishError<'a, W> {
    inner: Box<(Encoder<'a, W>, Error)>,
}

impl<'a, W> FinishError<'a, W> {
    /// Unwraps the error and returns the unfinished encoder plus the error.
    #[must_use]
    pub fn into_parts(self) -> (Encoder<'a, W>, Error) {
        *self.inner
    }

    /// Returns the underlying error.
    #[must_use]
    pub fn error(&self) -> &Error {
        &self.inner.1
    }
}

impl<W> fmt::Display for FinishError<'_, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(f)
    }
}

impl<W> fmt::Debug for FinishError<'_, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FinishError")
            .field("error", self.error())
            .finish()
    }
}

impl<W: Send + fmt::Debug> std::error::Error for FinishError<'_, W> {}

impl<'a, W> From<FinishError<'a, W>> for Error {
    fn from(fe: FinishError<'a, W>) -> Self {
        fe.into_parts().1
    }
}

/// A wrapper around an `Encoder<W>` that is intended to finish the stream on drop.
///
/// This can be created by the [`auto_finish()`] method on the [`Encoder`].
///
/// If it is dropped because the wrapped writer panicked, the stream is left
/// unfinished and the writer is not used again.
///
/// If it is dropped by any other panic, the stream is still finished; should
/// the writer or the callback panic in turn, that second panic is discarded.
///
/// [`auto_finish()`]: Encoder::auto_finish
/// [`Encoder`]: Encoder
pub struct AutoFinishEncoder<
    'a,
    W,
    F: FnMut(Result<W, Error>) = Box<dyn Send + FnMut(Result<W, Error>)>,
> where
    W: Write,
{
    // We wrap this in an option to take it during drop.
    encoder: Option<Encoder<'a, W>>,
    on_finish: Option<F>,
}

/// A wrapper around a `Decoder<W>` that is intended to flush the stream on drop.
///
/// This can be created by the [`auto_flush()`] method on the [`Decoder`].
///
/// If it is dropped by any other panic, the stream is still flushed; should
/// the writer or the callback panic in turn, that second panic is discarded.
///
///
/// [`auto_flush()`]: Decoder::auto_flush
/// [`Decoder`]: Decoder
pub struct AutoFlushDecoder<
    'a,
    W,
    F: FnMut(Result<(), Error>) = Box<dyn Send + FnMut(Result<(), Error>)>,
> where
    W: Write,
{
    // We wrap this in an option to take it during drop.
    pub(super) decoder: Option<Decoder<'a, W>>,
    pub(super) on_flush: Option<F>,
}

impl<W: Write, F: FnMut(Result<W, Error>)> AutoFinishEncoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub fn get_ref(&self) -> &W {
        match self.encoder {
            Some(ref e) => e.get_ref(),
            None => unreachable!("encoder taken only in drop, so get_ref cannot be called then"),
        }
    }

    /// Acquires a mutable reference to the underlying writer.
    pub fn get_mut(&mut self) -> &mut W {
        match self.encoder {
            Some(ref mut e) => e.get_mut(),
            None => unreachable!("encoder taken only in drop, so get_mut cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> AutoFlushDecoder<'_, W, F> {
    /// Acquires a reference to the underlying writer.
    pub fn get_ref(&self) -> &W {
        match self.decoder {
            Some(ref d) => d.get_ref(),
            None => unreachable!("decoder taken only in drop, so get_ref cannot be called then"),
        }
    }

    /// Acquires a mutable reference to the underlying writer.
    pub fn get_mut(&mut self) -> &mut W {
        match self.decoder {
            Some(ref mut d) => d.get_mut(),
            None => unreachable!("decoder taken only in drop, so get_mut cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<W, Error>)> Drop for AutoFinishEncoder<'_, W, F> {
    fn drop(&mut self) {
        let Some(encoder) = self.encoder.take() else {
            return;
        };
        let on_finish = self.on_finish.take();
        run_on_drop(move || {
            let result = encoder.finish();
            if let Some(mut on_finish) = on_finish {
                on_finish(result);
            }
        });
    }
}

impl<W: Write, F: FnMut(Result<W, Error>)> Write for AutoFinishEncoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.encoder {
            Some(ref mut e) => e.write(buf),
            None => unreachable!("encoder taken only in drop, so write cannot be called then"),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.encoder {
            Some(ref mut e) => e.flush(),
            None => unreachable!("encoder taken only in drop, so flush cannot be called then"),
        }
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> Drop for AutoFlushDecoder<'_, W, F> {
    fn drop(&mut self) {
        let Some(mut decoder) = self.decoder.take() else {
            return;
        };
        let on_flush = self.on_flush.take();
        run_on_drop(move || {
            let result = decoder.flush().map_err(Error::from);
            if let Some(mut on_flush) = on_flush {
                on_flush(result);
            }
        });
    }
}

impl<W: Write, F: FnMut(Result<(), Error>)> Write for AutoFlushDecoder<'_, W, F> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.decoder {
            Some(ref mut d) => d.write(buf),
            None => unreachable!("decoder taken only in drop, so write cannot be called then"),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.decoder {
            Some(ref mut d) => d.flush(),
            None => unreachable!("decoder taken only in drop, so flush cannot be called then"),
        }
    }
}

#[cfg(not(feature = "parallel"))]
fn new_state<W: Write>(
    writer: W,
    level: i32,
    dictionary: Option<DictState<'_>>,
) -> Result<Encoder<'_, W>, Error> {
    let mut encoder = encoder_base(writer, level, dictionary);
    encoder.buffer = reserved_buffer()?;
    Ok(encoder)
}

#[cfg(feature = "parallel")]
fn new_state<W: Write>(writer: W, level: i32, dictionary: Option<DictState<'_>>) -> Encoder<'_, W> {
    let dictionary_bytes = sync_parallel::dict_bytes_and_id(dictionary.clone());
    let mut encoder = encoder_base(writer, level, dictionary);
    encoder.parallel = Some(ParallelState::new(
        Arc::new(SequentialExecutor),
        Arc::default(),
        dictionary_bytes,
    ));
    encoder
}

impl<W: Write> Encoder<'static, W> {
    /// Creates a new encoder.
    ///
    /// `level`: compression level (1-22). A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn new(writer: W, level: i32) -> Result<Self, Error> {
        Self::with_dictionary(writer, level, &[])
    }

    /// Creates a new encoder, using an existing dictionary.
    ///
    /// A level of `0` uses zstd's default (currently `3`).
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_dictionary(writer: W, level: i32, dictionary: &[u8]) -> Result<Self, Error> {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(dictionary.to_vec()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(dictionary.to_owned()))),
            )
        }
    }

    /// Creates a new encoder with a prefix it owns, as single-use dictionary.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_prefix<P>(writer: W, level: i32, prefix: P) -> Result<Self, Error>
    where
        P: std::ops::Deref + Send + Sync + 'static,
        P::Target: AsRef<[u8]>,
    {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(prefix.as_ref().to_vec()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(prefix.as_ref().to_owned()))),
            )
        }
    }
}

impl<'a, W: Write> Encoder<'a, W> {
    /// Creates a new encoder from a prepared writer.
    pub fn with_writer(writer: W) -> Self {
        encoder_base(writer, 0, None)
    }

    /// Creates a new encoder, using an existing prepared `EncoderDictionary`.
    ///
    /// # Errors
    ///
    /// Returns an error if the prepared dictionary's level is invalid.
    pub fn with_prepared_dictionary<'b>(
        writer: W,
        dictionary: &'a EncoderDictionary<'b>,
    ) -> Result<Self, Error>
    where
        'b: 'a,
    {
        validate_level(dictionary.level())?;
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                dictionary.level(),
                Some(DictState::Prepared(dictionary)),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                dictionary.level(),
                Some(DictState::Prepared(dictionary)),
            )
        }
    }

    /// Creates a new encoder, using a ref prefix.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated.
    pub fn with_ref_prefix<'b>(writer: W, level: i32, ref_prefix: &'b [u8]) -> Result<Self, Error>
    where
        'b: 'a,
    {
        #[cfg(feature = "parallel")]
        {
            Ok(new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(ref_prefix.to_owned()))),
            ))
        }
        #[cfg(not(feature = "parallel"))]
        {
            new_state(
                writer,
                level,
                Some(DictState::Raw(Cow::Owned(ref_prefix.to_owned()))),
            )
        }
    }

    /// Creates a new encoder with a caller-provided executor.
    ///
    /// Requires the `parallel` feature. Output is dispatched as chunked frames
    /// through the shared ring-buffer queue (an executor that returns inline
    /// is the fast path).
    ///
    #[cfg(feature = "parallel")]
    pub fn with_executor(writer: W, executor: Arc<dyn BlockExecutor>) -> Self {
        let custom = Some(Arc::clone(&executor));
        let mut encoder = Self::build_parallel(writer, 0, None, Some(executor), &Arc::default());
        encoder.custom_executor = custom;
        encoder
    }

    /// Creates a new encoder using the Rayon thread pool.
    ///
    /// Requires the `rayon` feature.
    #[cfg(feature = "rayon")]
    pub fn with_rayon(writer: W) -> Self {
        Self::build_parallel(
            writer,
            0,
            None,
            Some(Arc::new(RayonExecutor)),
            &Arc::default(),
        )
    }

    /// Returns a wrapper around `self` that is intended to finish the stream on drop.
    ///
    /// The wrapper finishes the stream (and invokes `finish()`) when it is dropped.
    pub const fn auto_finish(self) -> AutoFinishEncoder<'a, W> {
        AutoFinishEncoder {
            encoder: Some(self),
            on_finish: None,
        }
    }

    /// Returns an encoder that is intended to finish the stream on drop.
    ///
    /// Calls the given callback with the result from `finish()`. This runs during drop,
    /// so it's important that the provided callback doesn't panic. It is not called if
    /// the wrapped writer panicked.
    pub const fn on_finish<F: FnMut(Result<W, Error>)>(self, f: F) -> AutoFinishEncoder<'a, W, F> {
        AutoFinishEncoder {
            encoder: Some(self),
            on_finish: Some(f),
        }
    }

    /// **Required**: Finishes the stream.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated,
    /// or an error from the underlying writer.
    pub fn finish(self) -> Result<W, Error> {
        self.try_finish().map_err(Error::from)
    }

    /// **Required**: Attempts to finish the stream.
    ///
    /// You *need* to finish the stream when you're done writing, either with
    /// this method or with [`finish(self)`](#method.finish).
    ///
    /// This returns the inner writer if the finish was successful, or a
    /// [`FinishError`] carrying the unfinished encoder plus the error if it
    /// wasn't.
    ///
    /// Do not write more data after calling `try_finish`, even if it failed:
    /// call it again instead. Once the end of the frame is being written,
    /// `write` returns an error.
    ///
    /// # Errors
    ///
    /// Returns an `OutOfMemory` error if the reserved buffer cannot be allocated,
    /// or an error from the underlying writer.
    pub fn try_finish(mut self) -> Result<W, FinishError<'a, W>> {
        match self.do_finish() {
            Ok(()) => {
                let Encoder { writer, .. } = self;
                Ok(writer)
            }
            Err(e) => Err(FinishError {
                inner: Box::new((self, e)),
            }),
        }
    }

    /// Attempts to finish the stream.
    ///
    /// You *need* to finish the stream when you're done writing, either with
    /// this method or with [`finish(self)`](#method.finish).
    ///
    /// # Errors
    ///
    /// Returns an error if the stream is already finished, or if the final
    /// frame write fails.
    pub fn do_finish(&mut self) -> Result<(), Error> {
        #[cfg(feature = "parallel")]
        return self.do_finish_parallel();
        #[cfg(not(feature = "parallel"))]
        {
            if self.finished {
                return Ok(());
            }
            self.flush()?;
            self.finished = true;
            Ok(())
        }
    }
}

impl<W: Write> Decoder<'static, W> {
    /// Creates a new decoder.
    pub const fn new(writer: W) -> Self {
        decoder_base(writer, None)
    }

    /// Creates a new decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(writer: W, dictionary: &[u8]) -> Result<Self, Error> {
        DecoderDictionary::try_copy(dictionary)?;
        Ok(decoder_base(
            writer,
            Some(DictState::Raw(Cow::Owned(dictionary.to_owned()))),
        ))
    }
}

impl<'a, W: Write> Decoder<'a, W> {
    /// Creates a new decoder around the given prepared writer.
    pub const fn with_writer(writer: W) -> Self {
        decoder_base(writer, None)
    }

    /// Creates a new decoder, using an existing prepared `DecoderDictionary`.
    ///
    pub const fn with_prepared_dictionary<'b>(
        writer: W,
        dictionary: &'a DecoderDictionary<'b>,
    ) -> Self
    where
        'b: 'a,
    {
        decoder_base(writer, Some(DictState::DecoderPrepared(dictionary)))
    }

    /// Finishes the stream.
    ///
    /// # Errors
    ///
    /// Returns an error if the final decompression write fails.
    pub fn finish(mut self) -> Result<W, Error> {
        self.do_finish()?;
        Ok(self.into_inner())
    }

    /// Attempts to finish the stream.
    ///
    /// This is idempotent: a finished decoder is a no-op.
    ///
    /// # Errors
    ///
    /// Returns an error if the final decompression write fails.
    pub fn do_finish(&mut self) -> Result<(), Error> {
        if self.finished {
            return Ok(());
        }
        self.flush()?;
        self.finished = true;
        Ok(())
    }
}
