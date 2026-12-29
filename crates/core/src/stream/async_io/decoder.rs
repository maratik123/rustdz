use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_io::AsyncRead;
use pin_project_lite::pin_project;

use crate::cancel::NeverCancelled;
use crate::decompress::frame::{
    DecoderPipeline, decompress_all_with_dict_into_workspace, window_log_max_bytes,
};
use crate::dict::DictState;
use crate::error::Error;
use crate::workspace::DecompressWorkspace;

/// Scratch buffer size used by the eager async decoder.
const READ_CHUNK: usize = 16 * 1024;

pin_project! {
    /// Async reader-side decoder.
    pub struct AsyncDecoder<R> {
        #[pin]
        pub(super) inner: R,
        pub(super) state: DecoderState,
    }
}

pin_project! {
    /// Future driving [`AsyncDecoder::finish`] to completion.
    ///
    /// Awaiting it drains the remaining input and discards the decoder.
    /// Yields `Poll::Pending` while the inner reader wants more data.
    pub struct DecoderFinish<R> {
        #[pin]
        pub(super) encoder: AsyncDecoder<R>,
    }
}

impl<R: AsyncRead> Future for DecoderFinish<R> {
    type Output = Result<(), Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let mut p = self.project();
        let mut buf = [0u8; READ_CHUNK];
        loop {
            match p.encoder.as_mut().poll_read(cx, &mut buf) {
                Poll::Ready(Ok(0) | Err(_)) => return Poll::Ready(Ok(())),
                Poll::Ready(Ok(_)) => {}
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// State for an async decoder. `AsyncDecoder` has no `pledged_src_size`
/// (eager read-all); the sync writers expose `set_pledged_src_size` for
/// callers that want the size checked up front.
struct DecoderState {
    dictionary: Option<DictState<'static>>,
    single_frame: bool,
    input: Vec<u8>,
    workspace: DecompressWorkspace,
    decoded: Vec<u8>,
    decoded_ready: bool,
    pos: usize,
    window_log_max: Option<std::num::NonZeroU8>,
    magicbytes: Option<bool>,
    /// `maxBlockSize` (`0` = default). No setter exists on `AsyncDecoder`
    /// yet, so this stays default; the field keeps the async path on the
    /// same `DecoderPipeline` enforcement as the other eager decoders.
    max_block_size: u32,
}

impl<R: AsyncRead> AsyncDecoder<R> {
    fn base(reader: R, dictionary: Option<Vec<u8>>) -> Self {
        Self {
            inner: reader,
            state: DecoderState::new(dictionary),
        }
    }

    /// Creates a new async decoder.
    ///
    /// Construction does not read from or consume the reader. Decoding happens
    /// lazily on the first read: the whole input is buffered and decompressed,
    /// then served from the output buffer (eager read-all, mirroring the sync decoder).
    pub fn new(reader: R) -> Self {
        Self::base(reader, None)
    }

    /// Creates a new async decoder, using an existing dictionary.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary cannot be loaded.
    pub fn with_dictionary(reader: R, dictionary: &[u8]) -> Result<Self, Error> {
        crate::dict::EncoderDictionary::try_new(dictionary, 0)?;
        Ok(Self::base(reader, Some(dictionary.to_vec())))
    }

    /// Sets this `AsyncDecoder` to stop after the first frame.
    ///
    /// By default, it keeps concatenating frames until EOF is reached.
    #[must_use]
    pub const fn single_frame(mut self) -> Self {
        self.state.single_frame = true;
        self
    }

    /// Recommendation for the size of the output buffer.
    #[must_use]
    pub const fn recommended_output_size() -> usize {
        READ_CHUNK
    }

    /// Acquires a reference to the underlying reader.
    #[must_use]
    pub const fn get_ref(&self) -> &R {
        &self.inner
    }

    /// Acquires a mutable reference to the underlying reader.
    #[must_use]
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Returns the inner reader without consuming additional input.
    pub fn into_inner(self) -> R {
        let Self { inner, .. } = self;
        inner
    }

    /// Reads the remaining input and closes the decoder.
    ///
    /// Errors during the final drain are ignored (mirrors the sync decoder's
    /// `finish`).
    pub const fn finish(self) -> DecoderFinish<R> {
        DecoderFinish { encoder: self }
    }
}

impl DecoderState {
    fn new(dictionary: Option<Vec<u8>>) -> Self {
        Self {
            dictionary: dictionary.map(|d| DictState::Raw(std::borrow::Cow::Owned(d))),
            single_frame: false,
            input: Vec::new(),
            workspace: DecompressWorkspace::new(),
            decoded: Vec::new(),
            decoded_ready: false,
            pos: 0,
            window_log_max: Some(crate::stream::WINDOWLOG_LIMIT_DEFAULT),
            magicbytes: None,
            max_block_size: 0,
        }
    }
}

impl<R: AsyncRead> AsyncRead for AsyncDecoder<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut p = self.project();
        let state = &mut *p.state;
        if !state.decoded_ready {
            loop {
                let inner = p.inner.as_mut();
                let mut tmp = [0u8; READ_CHUNK];
                match inner.poll_read(cx, &mut tmp) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                    Poll::Ready(Ok(0)) => break,
                    Poll::Ready(Ok(n)) => state.input.extend_from_slice(&tmp[..n]),
                }
            }
            let workspace = &mut state.workspace;
            let decoded = &mut state.decoded;
            let result = decompress_all_with_dict_into_workspace(
                DecoderPipeline {
                    data: &state.input,
                    single_frame: state.single_frame,
                    dict: state.dictionary.as_ref(),
                    max_window_size: window_log_max_bytes(state.window_log_max),
                    magicbytes: state.magicbytes,
                    max_block_size: state.max_block_size,
                    cancel: NeverCancelled,
                },
                workspace,
                decoded,
            );
            if let Err(e) = result {
                state.decoded.clear();
                return Poll::Ready(Err(io::Error::from(e)));
            }
            state.decoded_ready = true;
            state.input.clear();
            state.pos = 0;
        }
        let out = &state.decoded;
        let out_len = out.len();
        if state.pos >= out_len {
            return Poll::Ready(Ok(0));
        }
        let n = buf.len().min(out_len - state.pos);
        buf[..n].copy_from_slice(&out[state.pos..state.pos + n]);
        state.pos += n;
        Poll::Ready(Ok(n))
    }
}
