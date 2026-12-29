//! FSE-mode Huffman tree parsing and symbol decoding.

use crate::decompress::fse::{FseDecoder, parse_ncount_body};
use crate::decompress::huffman::StreamBitReader;
use crate::error::Error;

/// Parses a Huffman tree description (RFC 8878 §4.2.1 / C reference `HUF_readStats_body`).
///
/// Layout: a 1-byte size header. If `iSize >= 128` (direct mode), the header
/// encodes `oSize = iSize - 127` weights packed two per byte (high nibble for the
/// even symbol, low nibble for the odd symbol). Otherwise (FSE mode), the
/// header is an FSE-compressed `NCount` table describing the weights, decoded
/// with a 6-bit table log.
///
/// Writes `weights` (including the implied last symbol; length = number of decoded symbols + 1)
/// into `weights_out`. Returns `(table_log, rest)` where `rest` is the stream after the header.
///
/// # Errors
/// Returns `InvalidHuffmanTable` if the header is malformed or truncated.
pub fn parse_huffman_tree<'a>(
    src: &'a [u8],
    weights_out: &mut Vec<u8>,
    counter_out: &mut Vec<i16>,
) -> Result<(u8, &'a [u8]), Error> {
    let Some(&i_size_byte) = src.first() else {
        return Err(Error::InvalidHuffmanTable);
    };
    weights_out.clear();
    let weights = weights_out;
    let consumed = if i_size_byte >= 128 {
        // Direct mode.
        let o_size = usize::from(i_size_byte) - 127;
        let i_size = o_size.div_ceil(2);
        if i_size + 1 > src.len() {
            return Err(Error::InvalidHuffmanTable);
        }
        if o_size >= 256 {
            return Err(Error::InvalidHuffmanTable);
        }
        let ip = &src[1..];
        weights.reserve(o_size);
        let full = o_size / 2;
        let (chunks, rem) = ip[..full].as_chunks::<2>();
        for &[first, second] in chunks {
            weights.push(first >> 4);
            weights.push(first & 15);
            weights.push(second >> 4);
            weights.push(second & 15);
        }
        if let Some(&byte) = rem.first() {
            weights.push(byte >> 4);
            weights.push(byte & 15);
        }
        if o_size % 2 == 1 {
            weights.push(ip[full] >> 4);
        }
        i_size + 1
    } else {
        // FSE mode.
        let i_size = usize::from(i_size_byte);
        if i_size + 1 > src.len() {
            return Err(Error::InvalidHuffmanTable);
        }
        let body = &src[1..=i_size];
        let (table_log, max_sv, ncount_consumed) = parse_ncount_body(body, 255, counter_out)?;
        if table_log > 6 {
            return Err(Error::InvalidHuffmanTable);
        }
        let decoder = FseDecoder::new(table_log, max_sv, &counter_out[..=usize::from(max_sv)])?;
        // parse_ncount_body validates consumed <= body.len() (== i_size),
        // so this split always succeeds; split_at_checked keeps the
        // failure as an error rather than a panic.
        let Some((_, weights_stream)) = body.split_at_checked(ncount_consumed) else {
            return Err(Error::InvalidHuffmanTable);
        };
        let mut reader = StreamBitReader::new(weights_stream)?;
        decode_fse_weights(&decoder, &mut reader, 255, weights)?;
        1 + i_size
    };

    // Collect weight stats.
    let mut rank_stats = [0u32; 13];
    let mut weight_total = 0u32;
    for &w in weights.iter() {
        if usize::from(w) > 12 {
            return Err(Error::InvalidHuffmanTable);
        }
        rank_stats[usize::from(w)] += 1;
        weight_total += (1u32 << w) >> 1;
    }
    if weight_total == 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    let table_log = weight_total.ilog2() + 1;
    if table_log > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    let rest_total = (1u32 << table_log) - weight_total;
    let verif = 1u32 << rest_total.ilog2();
    let last_weight = rest_total.ilog2() + 1;
    if verif != rest_total {
        return Err(Error::InvalidHuffmanTable);
    }
    weights.push(u8::try_from(last_weight).map_err(|_| Error::InvalidHuffmanTable)?);
    rank_stats[last_weight as usize] += 1;
    if rank_stats[1] < 2 || rank_stats[1] & 1 != 0 {
        return Err(Error::InvalidHuffmanTable);
    }
    Ok((
        u8::try_from(table_log).map_err(|_| Error::InvalidHuffmanTable)?,
        &src[consumed..],
    ))
}

pub(crate) fn decode_fse_weights(
    decoder: &FseDecoder,
    reader: &mut StreamBitReader,
    dst_capacity: usize,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let mut state1 = reader.read_bits_unchecked(decoder.table_log);
    let _ = reader.is_unfinished();
    let mut state2 = reader.read_bits_unchecked(decoder.table_log);
    let _ = reader.is_unfinished();
    if reader.is_overflow() {
        return Err(Error::InvalidHuffmanTable);
    }

    let omax = dst_capacity;
    let olimit = omax - 3;

    while reader.is_unfinished() && out.len() < olimit {
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        out.push(decode_symbol(decoder, reader, &mut state2)?);
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        out.push(decode_symbol(decoder, reader, &mut state2)?);
    }

    loop {
        if out.len() > omax - 2 {
            return Err(Error::InvalidHuffmanTable);
        }
        out.push(decode_symbol(decoder, reader, &mut state1)?);
        if reader.is_overflow() {
            out.push(decode_symbol(decoder, reader, &mut state2)?);
            break;
        }
        if out.len() > omax - 2 {
            return Err(Error::InvalidHuffmanTable);
        }
        out.push(decode_symbol(decoder, reader, &mut state2)?);
        if reader.is_overflow() {
            out.push(decode_symbol(decoder, reader, &mut state1)?);
            break;
        }
    }
    Ok(())
}

pub(crate) fn decode_symbol(
    decoder: &FseDecoder,
    reader: &mut StreamBitReader,
    state: &mut u32,
) -> Result<u8, Error> {
    let cell = decoder
        .table
        .get(*state as usize)
        .ok_or(Error::InvalidHuffmanTable)?;
    let low_bits = reader.read_bits_unchecked(cell.nb_bits);
    *state = u32::from(cell.new_state) + low_bits;
    Ok(cell.symbol)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::direct_tree;
    use std::assert_matches;

    #[test]
    fn empty_src_rejected() {
        assert_matches!(
            parse_huffman_tree(&[], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn direct_mode_truncated_header_rejected() {
        // Header says o_size=2 (i_size=1) but the body is missing.
        assert_matches!(
            parse_huffman_tree(&[129], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
        // Single-byte direct header with no body.
        assert_matches!(
            parse_huffman_tree(&[128], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn direct_mode_oversized_weight_rejected() {
        // Weight 13 > 12 is rejected.
        let src = [128u8, 0x0D];
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn direct_mode_all_zero_weights_rejected() {
        // o_size=2, both weights zero -> weight_total == 0.
        let src = [129u8, 0x00];
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn direct_mode_verif_mismatch_rejected() {
        // weights [1,2,2]: sum=5, table_log=3, rest_total=3, verif=2 -> mismatch.
        let src = [130u8, 0x12, 0x20];
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn direct_mode_valid_header() {
        let src = direct_tree(&[1, 1, 2, 2]);
        let mut weights = Vec::new();
        let (table_log, rest) = parse_huffman_tree(&src, &mut weights, &mut Vec::new()).unwrap();
        assert_eq!(table_log, 3);
        assert_eq!(weights, vec![1, 1, 2, 2, 2]);
        assert_eq!(rest, []);
    }

    #[test]
    fn fse_mode_truncated_header_rejected() {
        // FSE header claims 255 bytes of NCount but none follow.
        assert_matches!(
            parse_huffman_tree(&[255], &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }

    #[test]
    fn fse_mode_table_log_too_large_rejected() {
        // Low nibble 2 -> nb_bits=7 -> table_log=7 > 6.
        let src = [0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_matches!(
            parse_huffman_tree(&src, &mut Vec::new(), &mut Vec::new()),
            Err(Error::InvalidHuffmanTable)
        );
    }
}
