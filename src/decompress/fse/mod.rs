//! FSE decoding.

pub(crate) mod decoder;
pub(crate) mod ncount;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use decoder::Cell;
pub use decoder::FseDecoder;
pub(crate) use ncount::parse_ncount_body;
