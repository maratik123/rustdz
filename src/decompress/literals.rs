//! Literals & sequences decoding.

use crate::compress::consts::BLOCKSIZE_MAX;
use crate::error::Error;

/// A decoded sequence: literal copy + match copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sequence {
    /// Number of literal bytes to copy from the literals section.
    pub literals_length: u32,
    /// Resolved offset (distance back into the output, >= 1).
    pub offset_value: u32,
    /// Number of bytes to copy from the previous output.
    pub match_length: u32,
}

/// Returns `(baseline, number_of_bits)` for a literals length code (0–35).
#[must_use]
pub fn literals_length_params(code: u8) -> Option<(u32, u8)> {
    match code {
        0..=15 => Some((u32::from(code), 0)),
        16 => Some((16, 1)),
        17 => Some((18, 1)),
        18 => Some((20, 1)),
        19 => Some((22, 1)),
        20 => Some((24, 2)),
        21 => Some((28, 2)),
        22 => Some((32, 3)),
        23 => Some((40, 3)),
        24 => Some((48, 4)),
        25 => Some((64, 6)),
        26 => Some((128, 7)),
        27 => Some((256, 8)),
        28 => Some((512, 9)),
        29 => Some((1024, 10)),
        30 => Some((2048, 11)),
        31 => Some((4096, 12)),
        32 => Some((8192, 13)),
        33 => Some((16384, 14)),
        34 => Some((32768, 15)),
        35 => Some((65536, 16)),
        _ => None,
    }
}

/// Returns `(baseline, number_of_bits)` for a match length code (0–52).
#[must_use]
pub fn match_length_params(code: u8) -> Option<(u32, u8)> {
    match code {
        0..=31 => Some((u32::from(code) + 3, 0)),
        32 => Some((35, 1)),
        33 => Some((37, 1)),
        34 => Some((39, 1)),
        35 => Some((41, 1)),
        36 => Some((43, 2)),
        37 => Some((47, 2)),
        38 => Some((51, 3)),
        39 => Some((59, 3)),
        40 => Some((67, 4)),
        41 => Some((83, 4)),
        42 => Some((99, 5)),
        43 => Some((131, 7)),
        44 => Some((259, 8)),
        45 => Some((515, 9)),
        46 => Some((1027, 10)),
        47 => Some((2051, 11)),
        48 => Some((4099, 12)),
        49 => Some((8195, 13)),
        50 => Some((16387, 14)),
        51 => Some((32771, 15)),
        52 => Some((65539, 16)),
        _ => None,
    }
}

/// Decodes a literals length code: `baseline + readNBits(number_of_bits)`.
///
/// # Errors
/// Returns `InvalidBlock` if the code is out of range or `extra_bits` does not fit in `number_of_bits` bits.
pub fn literals_length(code: u8, extra_bits: u32) -> Result<u32, Error> {
    let (baseline, nb_bits) = literals_length_params(code).ok_or(Error::InvalidBlock)?;
    if nb_bits > 0 && extra_bits >= (1u32 << nb_bits) {
        return Err(Error::InvalidBlock);
    }
    Ok(baseline + extra_bits)
}

/// Decodes a match length code: `baseline + readNBits(number_of_bits)`.
///
/// # Errors
/// Returns `InvalidBlock` if the code is out of range or `extra_bits` does not fit in `number_of_bits` bits.
pub fn match_length(code: u8, extra_bits: u32) -> Result<u32, Error> {
    let (baseline, nb_bits) = match_length_params(code).ok_or(Error::InvalidBlock)?;
    if nb_bits > 0 && extra_bits >= (1u32 << nb_bits) {
        return Err(Error::InvalidBlock);
    }
    Ok(baseline + extra_bits)
}

/// Decodes an offset code: `Offset_Value = (1 << code) + extra_bits`.
/// Returns the raw `Offset_Value` (1–3 are repeat codes).
///
/// # Errors
/// Returns `InvalidBlock` if the code is out of range or `extra_bits` does not fit in `code` bits.
pub const fn offset_value(code: u8, extra_bits: u32) -> Result<u32, Error> {
    if code > 31 {
        return Err(Error::InvalidBlock);
    }
    if code > 0 && extra_bits >= (1u32 << code) {
        return Err(Error::InvalidBlock);
    }
    Ok((1u32 << code) + extra_bits)
}

/// Copies `match_len` bytes from the window ending at `start` into
/// `out[start..start + match_len]`. `offset` is the distance back into the
/// output (>= 1). Overlapping matches (`offset < match_len`) are built by
/// doubling the copied region, so the number of `copy_within` calls is
/// `O(log2(match_len / offset))` instead of `O(match_len / offset)`. Byte-for-byte
/// identical to the naive per-chunk loop.
fn copy_match(out: &mut [u8], start: usize, offset: usize, match_len: usize) {
    if offset >= match_len {
        out.copy_within(start - offset..start - offset + match_len, start);
        return;
    }
    if offset == 1 {
        let byte = out[start - 1];
        out[start..start + match_len].fill(byte);
        return;
    }
    out.copy_within(start - offset..start, start);
    let mut copied = offset;
    while copied < match_len {
        let step = copied.min(match_len - copied);
        out.copy_within(start..start + step, start + copied);
        copied += step;
    }
}

/// Executes sequences against `literals`, writing the block output into `out`
/// (which starts empty).
///
/// Remaining literals after the last sequence are appended at the end.
///
/// # Errors
/// Returns `InvalidBlock` if literals are overrun, the offset exceeds the
/// output produced so far, or the match length is out of range.
pub fn execute(literals: &[u8], sequences: &[Sequence], out: &mut Vec<u8>) -> Result<(), Error> {
    execute_with_prev(out, literals, sequences, u64::MAX, 0)
}

/// Same as `execute`, but the caller's output buffer already holds the
/// reference window (dictionary prefix + already-decoded output).
///
/// `out` starts with the reference-window bytes; `base` is the number of
/// reference bytes at the start of `out` (0 for the standalone `execute`).
/// Matches may reference those bytes; only the new bytes are appended to `out`.
///
/// # Errors
/// Returns `InvalidBlock` for a corrupt sequence.
pub(crate) fn execute_with_prev(
    out: &mut Vec<u8>,
    literals: &[u8],
    sequences: &[Sequence],
    window_size: u64,
    base: usize,
) -> Result<(), Error> {
    let limit = window_size.min(u64::from(BLOCKSIZE_MAX));
    let mut lit_pos = 0usize;
    let new_out = |len: usize| len - base;
    for seq in sequences {
        if seq.match_length < 3 {
            return Err(Error::InvalidBlock);
        }
        let need = usize::try_from(seq.literals_length).map_err(|_| Error::InvalidBlock)?;
        if lit_pos + need > literals.len() {
            return Err(Error::InvalidBlock);
        }
        if new_out(out.len()) + need > usize::try_from(limit).unwrap_or(usize::MAX) {
            return Err(Error::InvalidBlock);
        }
        out.extend_from_slice(&literals[lit_pos..lit_pos + need]);
        lit_pos += need;
        let offset = usize::try_from(seq.offset_value).map_err(|_| Error::InvalidBlock)?;
        if offset == 0 || offset > out.len() {
            return Err(Error::InvalidBlock);
        }
        let match_len = usize::try_from(seq.match_length).map_err(|_| Error::InvalidBlock)?;
        if new_out(out.len()) + match_len > usize::try_from(limit).unwrap_or(usize::MAX) {
            return Err(Error::InvalidBlock);
        }
        let start = out.len();
        out.resize(start + match_len, 0);
        copy_match(out.as_mut_slice(), start, offset, match_len);
    }
    let rest = literals.len() - lit_pos;
    if new_out(out.len()) + rest > usize::try_from(limit).unwrap_or(usize::MAX) {
        return Err(Error::InvalidBlock);
    }
    out.extend_from_slice(&literals[lit_pos..]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn literals_length_params_table() {
        assert_eq!(literals_length_params(0), Some((0, 0)));
        assert_eq!(literals_length_params(15), Some((15, 0)));
        assert_eq!(literals_length_params(16), Some((16, 1)));
        assert_eq!(literals_length_params(20), Some((24, 2)));
        assert_eq!(literals_length_params(25), Some((64, 6)));
        assert_eq!(literals_length_params(35), Some((65536, 16)));
        assert_eq!(literals_length_params(36), None);
    }

    #[test]
    fn match_length_params_table() {
        assert_eq!(match_length_params(0), Some((3, 0)));
        assert_eq!(match_length_params(31), Some((34, 0)));
        assert_eq!(match_length_params(32), Some((35, 1)));
        assert_eq!(match_length_params(42), Some((99, 5)));
        assert_eq!(match_length_params(52), Some((65539, 16)));
        assert_eq!(match_length_params(53), None);
    }

    #[test]
    fn literals_length_decodes_baseline_plus_bits() {
        assert_eq!(literals_length(0, 0).unwrap(), 0);
        assert_eq!(literals_length(15, 0).unwrap(), 15);
        assert_eq!(literals_length(16, 1).unwrap(), 17);
        assert_eq!(literals_length(35, 0xFFFF).unwrap(), 65536 + 0xFFFF);
        assert_matches!(literals_length(36, 0), Err(Error::InvalidBlock));
    }

    #[test]
    fn match_length_decodes_baseline_plus_bits() {
        assert_eq!(match_length(0, 0).unwrap(), 3);
        assert_eq!(match_length(31, 0).unwrap(), 34);
        assert_eq!(match_length(32, 1).unwrap(), 36);
        assert_eq!(match_length(52, 0xFFFF).unwrap(), 65539 + 0xFFFF);
        assert_matches!(match_length(53, 0), Err(Error::InvalidBlock));
    }

    #[test]
    fn offset_value_decodes_baseline_plus_bits() {
        assert_eq!(offset_value(0, 0).unwrap(), 1);
        assert_eq!(offset_value(1, 1).unwrap(), 3);
        assert_eq!(offset_value(2, 3).unwrap(), 7);
        assert_eq!(offset_value(5, 31).unwrap(), 63);
        assert_matches!(offset_value(32, 0), Err(Error::InvalidBlock));
    }

    #[test]
    fn execute_literals_only() {
        let mut out = Vec::new();
        execute(&[1, 2, 3], &[], &mut out).unwrap();
        assert_eq!(out, vec![1, 2, 3]);
    }

    #[test]
    fn execute_sequence_copies_match() {
        // "ab" + match 3 bytes from offset 1
        let seq = Sequence {
            literals_length: 2,
            offset_value: 1,
            match_length: 3,
        };
        let mut out = Vec::new();
        execute(b"ab", &[seq], &mut out).unwrap();
        assert_eq!(out, b"abbbb".to_vec());
    }

    #[test]
    fn execute_mixed_literals_and_sequences() {
        // "he" + match 3 from offset 1 ("ee"->"eee") + remaining "llo"
        let seqs = [Sequence {
            literals_length: 2,
            offset_value: 1,
            match_length: 3,
        }];
        let mut out = Vec::new();
        execute(b"hello", &seqs, &mut out).unwrap();
        assert_eq!(out, b"heeeello".to_vec());
    }

    #[test]
    fn execute_match_length_too_small_errors() {
        let seq = Sequence {
            literals_length: 0,
            offset_value: 1,
            match_length: 0,
        };
        assert_matches!(
            execute(&[], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_literals_overrun_errors() {
        let seq = Sequence {
            literals_length: 5,
            offset_value: 1,
            match_length: 3,
        };
        assert_matches!(
            execute(&[1, 2], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_offset_too_large_errors() {
        let seq = Sequence {
            literals_length: 1,
            offset_value: 100,
            match_length: 3,
        };
        assert_matches!(
            execute(&[1, 2, 3], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_zero_offset_errors() {
        let seq = Sequence {
            literals_length: 1,
            offset_value: 0,
            match_length: 3,
        };
        assert_matches!(
            execute(&[1, 2, 3], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_with_prev_output_over_128k_errors() {
        let seq = Sequence {
            literals_length: 1,
            offset_value: 1,
            match_length: 131_074,
        };
        assert_matches!(
            execute_with_prev(&mut Vec::new(), &[0x41], &[seq], 1 << 30, 0),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_with_prev_output_over_window_size_errors() {
        let seq = Sequence {
            literals_length: 1,
            offset_value: 1,
            match_length: 10,
        };
        assert_matches!(
            execute_with_prev(&mut Vec::new(), &[0x41], &[seq], 8, 0),
            Err(Error::InvalidBlock)
        );
    }

    fn naive_copy_match(out: &mut [u8], start: usize, offset: usize, match_len: usize) {
        let mut done = 0usize;
        while done < match_len {
            let chunk = (match_len - done).min(offset);
            out.copy_within(
                start + done - offset..start + done - offset + chunk,
                start + done,
            );
            done += chunk;
        }
    }

    #[test]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "i < start = 30, always < 256"
    )]
    fn copy_match_matches_naive_overlapping() {
        for offset in [1usize, 2, 3, 5, 7, 13] {
            for match_len in [
                1usize, 2, 3, 4, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 100, 127, 128, 129, 255,
                256, 257, 500,
            ] {
                let start = 30usize;
                let mut a = vec![0xABu8; start + match_len];
                for (i, b) in a.iter_mut().enumerate().take(start) {
                    *b = (i % 256) as u8;
                }
                let mut b = a.clone();
                copy_match(&mut a, start, offset, match_len);
                naive_copy_match(&mut b, start, offset, match_len);
                assert_eq!(a, b, "offset={offset} match_len={match_len}");
            }
        }
    }

    #[test]
    fn copy_match_offset_zero_error_reachable() {
        // offset must be validated by the caller; copy_match itself requires offset >= 1.
        // execute() guards the offset == 0 case.
        let seq = Sequence {
            literals_length: 1,
            offset_value: 0,
            match_length: 3,
        };
        assert_matches!(
            execute(&[1, 2, 3], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
    }

    #[test]
    fn execute_offset_at_or_beyond_start_errors() {
        // offset > current position (after the literals) is a corrupt sequence.
        let seq = Sequence {
            literals_length: 2,
            offset_value: 3,
            match_length: 3,
        };
        assert_matches!(
            execute(&[1, 2, 3], &[seq], &mut Vec::new()),
            Err(Error::InvalidBlock)
        );
        // offset == out.len() is legal and produces a valid output.
        let seq = Sequence {
            literals_length: 2,
            offset_value: 2,
            match_length: 3,
        };
        let mut out = Vec::new();
        execute(&[1, 2, 3], &[seq], &mut out).unwrap();
        assert_eq!(out, vec![1, 2, 1, 2, 1, 3]);
    }

    #[test]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "(i % 256) < 256 by construction"
    )]
    fn copy_match_non_overlapping_matches_naive() {
        for match_len in [3usize, 8, 16, 100, 257] {
            let offset = match_len + 2;
            let start = offset;
            let mut a = vec![0xABu8; start + match_len];
            for (i, b) in a.iter_mut().enumerate().take(start) {
                *b = (i % 256) as u8;
            }
            let mut b = a.clone();
            copy_match(&mut a, start, offset, match_len);
            naive_copy_match(&mut b, start, offset, match_len);
            assert_eq!(a, b, "offset={offset} match_len={match_len}");
        }
    }

    #[test]
    fn execute_match_wraps_within_output() {
        // "abc" + match 5 from offset 2 => "ccac" pattern... keep simple: offset 2, match 5
        let seq = Sequence {
            literals_length: 3,
            offset_value: 2,
            match_length: 5,
        };
        let mut out = Vec::new();
        execute(b"abc", &[seq], &mut out).unwrap();
        assert_eq!(out, b"abcbcbcb".to_vec());
    }
}
