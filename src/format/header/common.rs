//! Shared window-descriptor and dict-id helpers for header parse/write.

use crate::error::Error;
use std::num::NonZeroU32;

use crate::format::{read_fixed_le8, read_fixed_le16, read_fixed_le32};

/// C reference `ZSTD_WINDOWLOG_MAX`: 31 on 64-bit, 30 on 32-bit.
pub(crate) const WINDOWLOG_MAX: u32 = crate::parameters::WINDOWLOG_MAX;

/// Largest representable window size with `window_log <= WINDOWLOG_MAX`.
pub(crate) const MAX_WINDOW_SIZE: u64 =
    (1u64 << WINDOWLOG_MAX) + 7 * ((1u64 << WINDOWLOG_MAX) >> 3);

/// Decodes a window-descriptor byte into a window size.
///
/// # Errors
/// Returns an error if the encoded `window_log` exceeds `WINDOWLOG_MAX`.
pub(crate) const fn decode_window_descriptor(byte: u8) -> Result<u64, Error> {
    let window_log = 10 + (byte >> 3) as u32;
    if window_log > WINDOWLOG_MAX {
        return Err(Error::InvalidHeader);
    }
    let window_base = 1u64 << window_log;
    Ok(window_base + (window_base >> 3) * (byte & 0x07) as u64)
}

/// Encodes a window size into a window-descriptor byte.
///
/// # Errors
/// Returns an error if the size is outside `1024..=MAX_WINDOW_SIZE`, its
/// `window_log` exceeds `WINDOWLOG_MAX`, or it is not representable as
/// `base + mantissa * (base >> 3)` with `mantissa <= 7`.
pub(crate) fn encode_window_descriptor(window_size: u64) -> Result<u8, Error> {
    if !(1024..=MAX_WINDOW_SIZE).contains(&window_size) {
        return Err(Error::InvalidHeader);
    }
    let window_log = window_size.ilog2();
    if window_log > WINDOWLOG_MAX {
        return Err(Error::InvalidHeader);
    }
    let window_base = 1u64 << window_log;
    let mantissa_raw = window_size - window_base;
    if !mantissa_raw.is_multiple_of(window_base >> 3) || mantissa_raw / (window_base >> 3) > 7 {
        return Err(Error::InvalidHeader);
    }
    let mantissa = mantissa_raw / (window_base >> 3);
    Ok(
        (u8::try_from(window_log - 10).map_err(Error::InvalidHeaderConversion)? << 3)
            | u8::try_from(mantissa).map_err(Error::InvalidHeaderConversion)?,
    )
}

/// Dict-ID code (bits 0-1 of the frame header descriptor) for `id`.
///
/// Returns 0 for no dict ID, 1 for IDs < 256, 2 for IDs < 65536, and 3 otherwise.
#[must_use]
pub(crate) const fn dict_id_code(id: Option<NonZeroU32>) -> u8 {
    match id {
        None => 0,
        Some(id) if id.get() < 256 => 1,
        Some(id) if id.get() < 65536 => 2,
        Some(_) => 3,
    }
}

/// Appends the dict-ID field bytes for `id` to `out`, matching `dict_id_code`.
///
/// # Errors
/// Returns an error if the ID cannot be represented in the field width.
pub(crate) fn write_dict_id(id: Option<NonZeroU32>, out: &mut Vec<u8>) -> Result<(), Error> {
    match id {
        None => {}
        Some(id) if id.get() < 256 => {
            out.push(u8::try_from(id.get()).map_err(Error::InvalidHeaderConversion)?);
        }
        Some(id) if id.get() < 65536 => {
            out.extend_from_slice(
                &u16::try_from(id.get())
                    .map_err(Error::InvalidHeaderConversion)?
                    .to_le_bytes(),
            );
        }
        Some(id) => out.extend_from_slice(&id.get().to_le_bytes()),
    }
    Ok(())
}

/// Parses the dict-ID field for `code` (bits 0-1 of the descriptor).
///
/// Returns the parsed dict ID and the remaining bytes.
///
/// # Errors
/// Returns an error if the code is not 0..=3 or the bytes are too short.
pub(crate) fn parse_dict_id(code: u8, bytes: &[u8]) -> Result<(Option<NonZeroU32>, &[u8]), Error> {
    match code {
        0 => Ok((None, bytes)),
        1 => {
            let (v, rest) = read_fixed_le8(bytes).ok_or(Error::InvalidHeader)?;
            Ok((NonZeroU32::new(u32::from(v)), rest))
        }
        2 => {
            let (v, rest) = read_fixed_le16(bytes).ok_or(Error::InvalidHeader)?;
            Ok((NonZeroU32::new(u32::from(v)), rest))
        }
        3 => {
            let (v, rest) = read_fixed_le32(bytes).ok_or(Error::InvalidHeader)?;
            Ok((NonZeroU32::new(v), rest))
        }
        _ => Err(Error::InvalidHeader),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;
    use std::num::NonZeroU32;

    #[test]
    fn decode_window_descriptor_minimum() {
        assert_eq!(decode_window_descriptor(0x00).unwrap(), 1024);
    }

    #[test]
    fn decode_window_descriptor_mantissa() {
        assert_eq!(decode_window_descriptor(0x01).unwrap(), 1152);
        assert_eq!(decode_window_descriptor(0x07).unwrap(), 1920);
    }

    #[test]
    fn decode_window_descriptor_rejects_above_max() {
        // Descriptor byte for windowLog 32..=41, above WINDOWLOG_MAX on both platforms.
        for window_log in 32..=41u32 {
            let byte = u8::try_from((window_log - 10) << 3).unwrap();
            assert_matches!(
                decode_window_descriptor(byte),
                Err(e) if matches!(e, Error::InvalidHeader)
                    && e.to_string() == "invalid frame header"
            );
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn decode_window_descriptor_accepts_log_31_max_mantissa() {
        let byte = ((31u32 - 10) << 3) | 7;
        assert_eq!(
            decode_window_descriptor(u8::try_from(byte).unwrap()).unwrap(),
            (1u64 << 31) + 7 * (1u64 << 28)
        );
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn decode_window_descriptor_rejects_log_31() {
        assert_matches!(
            decode_window_descriptor(u8::try_from((31u32 - 10) << 3).unwrap()),
            Err(e) if matches!(e, Error::InvalidHeader)
                && e.to_string() == "invalid frame header"
        );
    }

    #[test]
    fn encode_window_descriptor_known_values() {
        assert_eq!(encode_window_descriptor(1024).unwrap(), 0x00);
        assert_eq!(encode_window_descriptor(1152).unwrap(), 0x01);
        assert_eq!(encode_window_descriptor(1920).unwrap(), 0x07);
    }

    #[test]
    fn encode_window_descriptor_rejects_non_representable_and_small() {
        assert_matches!(encode_window_descriptor(1025), Err(Error::InvalidHeader));
        assert_matches!(
            encode_window_descriptor(1024 + 64),
            Err(Error::InvalidHeader)
        );
        assert_matches!(encode_window_descriptor(100), Err(Error::InvalidHeader));
        assert_matches!(
            encode_window_descriptor(1u64 << 32),
            Err(Error::InvalidHeader)
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn encode_window_descriptor_accepts_log_31_max_mantissa() {
        assert_eq!(
            encode_window_descriptor((1u64 << 31) + 7 * (1u64 << 28)).unwrap(),
            0xAF
        );
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn encode_window_descriptor_rejects_log_31() {
        assert_matches!(
            encode_window_descriptor(1u64 << 31),
            Err(e) if matches!(e, Error::InvalidHeader)
                && e.to_string() == "invalid frame header"
        );
    }

    #[test]
    fn window_descriptor_roundtrip_max_window_size() {
        let byte = encode_window_descriptor(MAX_WINDOW_SIZE).unwrap();
        assert_eq!(decode_window_descriptor(byte).unwrap(), MAX_WINDOW_SIZE);
    }

    #[test]
    fn dict_id_code_boundaries() {
        assert_eq!(dict_id_code(None), 0);
        assert_eq!(dict_id_code(NonZeroU32::new(1)), 1);
        assert_eq!(dict_id_code(NonZeroU32::new(255)), 1);
        assert_eq!(dict_id_code(NonZeroU32::new(256)), 2);
        assert_eq!(dict_id_code(NonZeroU32::new(65535)), 2);
        assert_eq!(dict_id_code(NonZeroU32::new(65536)), 3);
        assert_eq!(dict_id_code(NonZeroU32::new(u32::MAX)), 3);
    }

    #[test]
    fn write_dict_id_lengths() {
        let mut out = Vec::new();
        write_dict_id(None, &mut out).unwrap();
        assert_eq!(out, []);

        let mut out = Vec::new();
        write_dict_id(NonZeroU32::new(200), &mut out).unwrap();
        assert_eq!(out, [200]);

        let mut out = Vec::new();
        write_dict_id(NonZeroU32::new(300), &mut out).unwrap();
        assert_eq!(out, 300u16.to_le_bytes());

        let mut out = Vec::new();
        write_dict_id(NonZeroU32::new(70000), &mut out).unwrap();
        assert_eq!(out, 70000u32.to_le_bytes());
    }

    #[test]
    fn parse_dict_id_roundtrip() {
        assert_eq!(parse_dict_id(0, &[9]).unwrap(), (None, &[9][..]));
        assert_eq!(
            parse_dict_id(1, &[42, 9]).unwrap(),
            (NonZeroU32::new(42), &[9][..])
        );
        assert_eq!(
            parse_dict_id(2, &300u16.to_le_bytes()).unwrap(),
            (NonZeroU32::new(300), &[][..])
        );
        assert_eq!(
            parse_dict_id(3, &70000u32.to_le_bytes()).unwrap(),
            (NonZeroU32::new(70000), &[][..])
        );
        // A zero dict-id byte decodes to None (NonZeroU32::new(0)).
        assert_eq!(parse_dict_id(1, &[0]).unwrap(), (None, &[][..]));
    }

    #[test]
    fn parse_dict_id_rejects_invalid_code_and_short_bytes() {
        assert_matches!(parse_dict_id(4, &[]), Err(Error::InvalidHeader));
        assert_matches!(parse_dict_id(1, &[]), Err(Error::InvalidHeader));
        assert_matches!(parse_dict_id(2, &[0]), Err(Error::InvalidHeader));
        assert_matches!(parse_dict_id(3, &[0, 0]), Err(Error::InvalidHeader));
    }
}
