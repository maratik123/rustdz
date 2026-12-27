//! Async (futures-io) wrappers — Phase 6.5 (docs/6.5-async-wrappers.md).
//!
//! [`AsyncEncoder`] mirrors the sync writer-side `Encoder` (`Write` impl) and
//! [`AsyncDecoder`] mirrors the sync reader-side `Decoder` (`Read` impl),
//! driven by `futures_io::AsyncWrite` / `futures_io::AsyncRead` instead of
//! `std::io` traits.
//!
//! Chunking strategy: input accumulates into a `job_size` (128 KiB) chunk;
//! each full chunk is compressed as a complete zstd frame and written to the
//! inner writer, so the output is a concatenation of valid frames (the zstd
//! format allows multiple concatenated frames). Each frame carries its own
//! header/blocks/epilogue, so there is no shared epilogue step on close — this
//! intentionally deviates from the single-frame sync layout.
//!
//! Only the entry points (`new`/`with_dictionary`/`into_inner`/`get_ref`/
//! `get_mut`/`recommended_input_size`/`single_frame`/`recommended_output_size`
//! and the I/O trait methods) are public; internals are private.
//!
//! Mirroring notes:
//! - sync `Encoder::finish(self) -> Result<W, Error>` is implemented as
//!   `finish(self) -> Result<(), Error>`: a `!Unpin` inner writer cannot be
//!   moved back out of a `Pin<Box<W>>` in safe code. The writer is available
//!   via `into_inner(self)` before finish.
//! - `AsyncEncoder` has no `auto_finish()` helper; the sync `AutoFinishEncoder`
//!   keeps a callback + panic-safe drop, which is not mirrored here.

mod decoder;
mod dispatch;
mod encoder;
#[cfg(test)]
mod tests;

pub use decoder::{AsyncDecoder, DecoderFinish};
pub use encoder::{AsyncEncoder, AsyncFinish};

#[cfg(feature = "parallel")]
use crate::parallel::queue::RingBuffer;

/// Suggested chunk size for dispatching jobs.
pub(super) const JOB_SIZE: usize = 128 * 1024;

#[cfg(feature = "parallel")]
pub(super) type QueueType = RingBuffer;
#[cfg(not(feature = "parallel"))]
pub(super) type QueueType = ();
