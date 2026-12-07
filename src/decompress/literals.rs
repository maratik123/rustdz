//! Literals & sequences decoding.

use crate::Error;

/// A decoded sequence: literal copy + match copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sequence {
    /// Number of literal bytes to copy from the literals section.
    pub literals_length: u32,
    /// Raw offset value (1–3 are repeat codes).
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

/// Recency-ordered repeat offsets (`Repeated_Offset1/2/3`).
///
/// First block starts with RO1=1, RO2=4, RO3=8 (RFC 8878 §3.1.1.5).
#[derive(Debug, Clone, Copy)]
struct RepeatOffsets {
    ro1: u32,
    ro2: u32,
    ro3: u32,
}

impl RepeatOffsets {
    const fn new() -> Self {
        Self {
            ro1: 1,
            ro2: 4,
            ro3: 8,
        }
    }

    /// Returns the offset used for a repeat code, and updates the history.
    ///
    /// # Errors
    /// Returns `InvalidBlock` if the derived offset is 0 or exceeds the output produced so far.
    fn resolve(
        &mut self,
        offset_value: u32,
        literals_length: u32,
        out_len: usize,
    ) -> Result<usize, Error> {
        let lit0 = literals_length == 0;
        let used = match offset_value {
            1 => {
                // ofBits == 0: offset = prevOffset[ll0]; prevOffset[1] = prevOffset[!ll0]; prevOffset[0] = offset.
                let used = if lit0 { self.ro2 } else { self.ro1 };
                if lit0 {
                    self.ro2 = self.ro1;
                    self.ro1 = used;
                }
                used
            }
            2 | 3 => {
                // ofBits == 1: internal offset = 1 + ll0 + bit; temp = (internal==3) ? RO1 - 1 : prevOffset[internal].
                let bit = offset_value - 2;
                let internal = 1 + u32::from(lit0) + bit;
                let temp = if internal == 3 {
                    self.ro1.saturating_sub(1)
                } else {
                    match internal {
                        1 => self.ro2,
                        2 => self.ro3,
                        _ => return Err(Error::InvalidBlock),
                    }
                };
                if temp == 0 {
                    return Err(Error::InvalidBlock);
                }
                if internal != 1 {
                    self.ro3 = self.ro2;
                }
                self.ro2 = self.ro1;
                self.ro1 = temp;
                temp
            }
            _ => return Err(Error::InvalidBlock),
        };
        let offset = usize::try_from(used).map_err(|_| Error::InvalidBlock)?;
        if offset == 0 || offset > out_len {
            return Err(Error::InvalidBlock);
        }
        Ok(offset)
    }
}

/// Executes sequences against `literals`, producing the block output.
///
/// Remaining literals after the last sequence are appended at the end.
///
/// # Errors
/// Returns `InvalidBlock` if literals are overrun, the offset exceeds the
/// output produced so far, or the match length is out of range.
pub fn execute(literals: &[u8], sequences: &[Sequence]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut lit_pos = 0usize;
    let mut repeat = RepeatOffsets::new();
    for seq in sequences {
        if seq.match_length < 3 {
            return Err(Error::InvalidBlock);
        }
        let need = usize::try_from(seq.literals_length).map_err(|_| Error::InvalidBlock)?;
        if lit_pos + need > literals.len() {
            return Err(Error::InvalidBlock);
        }
        out.extend_from_slice(&literals[lit_pos..lit_pos + need]);
        lit_pos += need;
        let offset = if seq.offset_value <= 3 {
            repeat.resolve(seq.offset_value, seq.literals_length, out.len())?
        } else {
            let offset = usize::try_from(seq.offset_value - 3).map_err(|_| Error::InvalidBlock)?;
            if offset > out.len() {
                return Err(Error::InvalidBlock);
            }
            // Shift back: RO1 <- used offset, RO2 <- old RO1, RO3 <- old RO2.
            repeat.ro3 = repeat.ro2;
            repeat.ro2 = repeat.ro1;
            repeat.ro1 = seq.offset_value - 3;
            offset
        };
        let match_len = usize::try_from(seq.match_length).map_err(|_| Error::InvalidBlock)?;
        let start = out.len();
        out.resize(start + match_len, 0);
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
    out.extend_from_slice(&literals[lit_pos..]);
    Ok(out)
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
        let out = execute(&[1, 2, 3], &[]).unwrap();
        assert_eq!(out, vec![1, 2, 3]);
    }

    #[test]
    fn execute_sequence_copies_match() {
        // literals "abc", one sequence: 2 literals, offset_value 4 (>3) => offset 1, match 3
        let seq = Sequence {
            literals_length: 2,
            offset_value: 4,
            match_length: 3,
        };
        let out = execute(b"abc", &[seq]).unwrap();
        // "ab" + copy 3 bytes from offset 1 ("b","b","b")
        assert_eq!(out.len(), 6);
        assert_eq!(&out[..2], b"ab");
        assert_eq!(&out[2..], b"bbbc");
    }

    #[test]
    fn execute_mixed_literals_and_sequences() {
        // literals "hello", sequences: (2 lit, offset 4 => 1, match 3), then remaining literals appended
        let seqs = [Sequence {
            literals_length: 2,
            offset_value: 4,
            match_length: 3,
        }];
        let out = execute(b"hello", &seqs).unwrap();
        // "he" + copy 3 from offset 1 => "eee" => "heeee" + remaining literals "llo"
        assert_eq!(
            out,
            b"heeee"
                .to_vec()
                .into_iter()
                .chain(b"llo".iter().copied())
                .collect::<Vec<u8>>()
        );
    }

    #[test]
    fn execute_match_length_too_small_errors() {
        let seq = Sequence {
            literals_length: 0,
            offset_value: 4,
            match_length: 0,
        };
        assert_matches!(execute(&[], &[seq]), Err(Error::InvalidBlock));
    }

    #[test]
    fn execute_literals_overrun_errors() {
        let seq = Sequence {
            literals_length: 5,
            offset_value: 4,
            match_length: 3,
        };
        assert_matches!(execute(&[1, 2], &[seq]), Err(Error::InvalidBlock));
    }

    #[test]
    fn execute_offset_too_large_errors() {
        let seq = Sequence {
            literals_length: 1,
            offset_value: 100,
            match_length: 3,
        };
        assert_matches!(execute(&[1, 2, 3], &[seq]), Err(Error::InvalidBlock));
    }

    #[test]
    fn execute_repeat_code_1_uses_repeated_offset1() {
        // First block: RO1=1, RO2=4, RO3=8. 2 literals "ab", offset_value 1, lit_len>0 => offset RO1=1.
        let seq = Sequence {
            literals_length: 2,
            offset_value: 1,
            match_length: 3,
        };
        let out = execute(b"ab", &[seq]).unwrap();
        assert_eq!(out, b"abbbb".to_vec());
    }

    #[test]
    fn execute_repeat_code_2_uses_repeated_offset2() {
        // First block: RO1=1, RO2=4, RO3=8. 4 literals "abcd", offset_value 2, lit_len>0 => internal offset 1, temp = RO2 = 4.
        let seq = Sequence {
            literals_length: 4,
            offset_value: 2,
            match_length: 3,
        };
        let out = execute(b"abcd", &[seq]).unwrap();
        assert_eq!(out, b"abcdabc".to_vec());
    }

    #[test]
    fn execute_repeat_code_3_uses_repeated_offset3() {
        // First block: RO1=1, RO2=4, RO3=8. 8 literals "12345678", offset_value 3, lit_len>0 => internal offset 2, temp = RO3 = 8.
        let seq = Sequence {
            literals_length: 8,
            offset_value: 3,
            match_length: 3,
        };
        let out = execute(b"12345678", &[seq]).unwrap();
        assert_eq!(out, b"12345678123".to_vec());
    }

    #[test]
    fn execute_repeat_code_1_literals_length_zero_uses_repeated_offset2() {
        // Seq 1: 4 literals "abcd", offset_value 4 (>3) => offset 1, match 3. History: RO1=1, RO2=1, RO3=4.
        // Seq 2: 0 literals, offset_value 1, lit_len==0 => offset RO2 = 1. History: RO1=1, RO2=1, RO3=4.
        let seqs = [
            Sequence {
                literals_length: 4,
                offset_value: 4,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 1,
                match_length: 3,
            },
        ];
        let out = execute(b"abcd", &seqs).unwrap();
        // "abcd" + copy 3 from offset 1 ("d","d","d") = "abcdddd"; + copy 3 from offset 1 ("d","d","d") = "abcddddddd"
        assert_eq!(out, b"abcddddddd".to_vec());
    }

    #[test]
    fn execute_repeat_code_3_literals_length_zero_uses_repeated_offset1_minus_one() {
        // Seq 1: 4 literals "abcd", offset_value 7 (>3) => offset 4, match 3. History: RO1=4, RO2=1, RO3=4.
        // Seq 2: 0 literals, offset_value 3, lit_len==0 => internal offset 3, temp = RO1 - 1 = 3.
        let seqs = [
            Sequence {
                literals_length: 4,
                offset_value: 7,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 3,
                match_length: 3,
            },
        ];
        let out = execute(b"abcd", &seqs).unwrap();
        // "abcd" + copy 3 from offset 4 ("a","b","c") = "abcdabc"; + copy 3 from offset 3 ("a","b","c") = "abcdabcabc"
        assert_eq!(out, b"abcdabcabc".to_vec());
    }

    #[test]
    fn execute_repeat_code_recency_rotation() {
        // Seq 1: 4 literals "abcd", offset_value 4 (>3) => offset 1, match 3. History: RO1=1, RO2=1, RO3=4.
        // Seq 2: 0 literals, offset_value 2, lit_len==0 => internal offset 2, temp = RO3 = 4. History: RO1=4, RO2=1, RO3=1.
        // Seq 3: 0 literals, offset_value 1, lit_len==0 => offset RO2 = 1. History: RO1=1, RO2=4, RO3=1.
        let seqs = [
            Sequence {
                literals_length: 4,
                offset_value: 4,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 2,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 1,
                match_length: 3,
            },
        ];
        let out = execute(b"abcd", &seqs).unwrap();
        // "abcd" + copy 3 from offset 1 ("d","d","d") = "abcdddd"; + copy 3 from offset 4 ("d","d","d") = "abcddddddd"; + copy 3 from offset 1 ("d","d","d") = "abcddddddddd"
        assert_eq!(out, b"abcdddddddddd".to_vec());
    }

    #[test]
    fn execute_mixed_repeat_and_regular_sequences() {
        // Seq 1: 4 literals "abcd", offset_value 4 (>3) => offset 1, match 3. History: RO1=1, RO2=1, RO3=4.
        // Seq 2: 0 literals, offset_value 1, lit_len==0 => offset RO2 = 1. History: RO1=1, RO2=1, RO3=4.
        // Seq 3: 0 literals, offset_value 4 (>3) => offset 1, match 3. History: RO1=1, RO2=1, RO3=1.
        let seqs = [
            Sequence {
                literals_length: 4,
                offset_value: 4,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 1,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 4,
                match_length: 3,
            },
        ];
        let out = execute(b"abcd", &seqs).unwrap();
        // "abcd" + "ddd" = "abcdddd"; + "ddd" = "abcddddddd"; + "ddd" = "abcddddddddd"
        assert_eq!(out, b"abcdddddddddd".to_vec());
    }

    #[test]
    fn execute_repeat_code_offset_too_large_errors() {
        // First block: RO1=1, RO2=4, RO3=8. 1 literal "a", offset_value 3, lit_len>0 => offset RO3 = 8 > 1 => error.
        let seq = Sequence {
            literals_length: 1,
            offset_value: 3,
            match_length: 3,
        };
        assert_matches!(execute(b"a", &[seq]), Err(Error::InvalidBlock));
    }

    #[test]
    fn execute_repeat_code_zero_offset_errors() {
        // Seq 1: 4 literals "abcd", offset_value 4 (>3) => offset 1, match 3. History: RO1=1, RO2=1, RO3=4.
        // Seq 2: 0 literals, offset_value 3, lit_len==0 => internal offset 3, temp = RO1 - 1 = 0 => error.
        let seqs = [
            Sequence {
                literals_length: 4,
                offset_value: 4,
                match_length: 3,
            },
            Sequence {
                literals_length: 0,
                offset_value: 3,
                match_length: 3,
            },
        ];
        assert_matches!(execute(b"abcd", &seqs), Err(Error::InvalidBlock));
    }
}
