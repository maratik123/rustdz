//! Write-based `Write` interfaces for compressing and decompressing.

mod decoder;
mod encoder;
#[cfg(feature = "parallel")]
mod parallel;
#[cfg(test)]
mod tests;
mod wrappers;

pub use crate::stream::EncoderParamsView;
pub use decoder::Decoder;
pub use encoder::Encoder;
pub use wrappers::{AutoFinishEncoder, AutoFlushDecoder, FinishError};
