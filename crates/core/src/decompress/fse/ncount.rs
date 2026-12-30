//! FSE `NCount` header parsing.

use crate::error::Error;

/// Reads the 4-byte little-endian word at `ip` and shifts it by `bit_count`.
fn read_le_u32_at(src: &[u8], ip: i32, bit_count: i32) -> Result<u32, Error> {
    let ip = usize::try_from(ip).map_err(|_| Error::UnexpectedEof)?;
    let Some(arr4) = src.get(ip..).and_then(|s| s.first_chunk::<4>()) else {
        return Err(Error::UnexpectedEof);
    };
    Ok(u32::from_le_bytes(*arr4) >> bit_count)
}

/// Advances `ip` past the low bytes of `bit_count` and reloads the
/// little-endian stream at the new position. Returns the 4-byte read at the
/// new position shifted by the remaining `bit_count`.
fn advance_stream(src: &[u8], ip: &mut i32, bit_count: &mut i32, iend: i32) -> Result<u32, Error> {
    if *ip <= iend - 7 || *ip + (*bit_count >> 3) <= iend - 4 {
        *ip += *bit_count >> 3;
        *bit_count &= 7;
    } else {
        *bit_count -= 8 * (iend - 4 - *ip);
        *bit_count &= 31;
        *ip = iend - 4;
    }
    let bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
    Ok(bit_stream)
}

// Number of 0b11 repeats encoded in `bit_stream`: the high bit is forced
// to 1 so the trailing-zero count is bounded by 31, halved to <= 15.
fn trailing_repeats(bit_stream: u32) -> Result<i32, Error> {
    i32::try_from((!bit_stream | 0x8000_0000).trailing_zeros() >> 1)
        .map_err(|_| Error::InvalidHuffmanTable)
}

// Faithful port of the `previous0` branch in C FSE_readNCount_body. Returns
// `true` when the loop should terminate (charnum >= max_sv1).
fn handle_previous0(
    src: &[u8],
    ip: &mut i32,
    bit_count: &mut i32,
    iend: i32,
    bit_stream: &mut u32,
    charnum: &mut usize,
    max_sv1: usize,
) -> Result<bool, Error> {
    let mut repeats = trailing_repeats(*bit_stream)?;
    while repeats >= 12 {
        *charnum += 3 * 12;
        if *ip <= iend - 7 {
            *ip += 3;
        } else {
            *bit_count -= 8 * (iend - 7 - *ip);
            *bit_count &= 31;
            *ip = iend - 4;
        }
        *bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
        repeats = trailing_repeats(*bit_stream)?;
    }
    *charnum += usize::try_from(3 * repeats).map_err(|_| Error::InvalidHuffmanTable)?;
    *bit_stream >>= 2 * repeats;
    *bit_count += 2 * repeats;
    *charnum += usize::try_from(*bit_stream & 3).map_err(|_| Error::InvalidHuffmanTable)?;
    *bit_count += 2;
    if *charnum >= max_sv1 {
        return Ok(true);
    }
    *bit_stream = advance_stream(src, ip, bit_count, iend)?;
    Ok(false)
}

// Faithful port of the count-update branch in C FSE_readNCount_body. Returns
// `true` when the loop should terminate.
fn process_count(state: &mut NCountState<'_>) -> Result<bool, Error> {
    let max = (2 * state.threshold - 1) - state.remaining;
    let threshold_mask =
        u32::try_from(state.threshold - 1).map_err(|_| Error::InvalidHuffmanTable)?;
    let max_u32 = u32::try_from(max).map_err(|_| Error::InvalidHuffmanTable)?;
    let count = if (state.bit_stream & threshold_mask) < max_u32 {
        let c = i32::try_from(state.bit_stream & threshold_mask)
            .map_err(|_| Error::InvalidHuffmanTable)?;
        state.bit_count += state.nb_bits - 1;
        c
    } else {
        let wide_mask =
            u32::try_from(2 * state.threshold - 1).map_err(|_| Error::InvalidHuffmanTable)?;
        let mut c =
            i32::try_from(state.bit_stream & wide_mask).map_err(|_| Error::InvalidHuffmanTable)?;
        if c >= state.threshold {
            c -= max;
        }
        state.bit_count += state.nb_bits;
        c
    };
    let count = count - 1;
    if count >= 0 {
        state.remaining -= count;
    } else {
        state.remaining += count;
    }
    // `threshold` is a power of two <= 4096, so the masked value is < 8192
    // and `count` lies in [-1, 8190], fitting in `i16`.
    state.normalized_counter[state.charnum] =
        i16::try_from(count).map_err(|_| Error::InvalidHuffmanTable)?;
    state.charnum += 1;
    state.previous0 = count == 0;
    if state.remaining < state.threshold {
        if state.remaining <= 1 {
            return Ok(true);
        }
        state.nb_bits =
            i32::try_from(state.remaining.ilog2() + 1).map_err(|_| Error::InvalidHuffmanTable)?;
        state.threshold = 1 << (state.nb_bits - 1);
    }
    if state.charnum >= state.max_sv1 {
        return Ok(true);
    }
    state.bit_stream = advance_stream(state.src, &mut state.ip, &mut state.bit_count, state.iend)?;
    Ok(false)
}

// Mutable state threaded through the `FSE_readNCount_body` loop.
struct NCountState<'a> {
    src: &'a [u8],
    iend: i32,
    ip: i32,
    bit_stream: u32,
    bit_count: i32,
    nb_bits: i32,
    remaining: i32,
    threshold: i32,
    normalized_counter: &'a mut Vec<i16>,
    charnum: usize,
    previous0: bool,
    max_sv1: usize,
}

// Faithful port of the C `FSE_readNCount_body` control flow.
fn run_bit_loop(state: &mut NCountState<'_>) -> Result<(), Error> {
    loop {
        if state.previous0
            && handle_previous0(
                state.src,
                &mut state.ip,
                &mut state.bit_count,
                state.iend,
                &mut state.bit_stream,
                &mut state.charnum,
                state.max_sv1,
            )?
        {
            break;
        }
        if process_count(state)? {
            break;
        }
    }
    Ok(())
}

fn validate_and_finalize(
    state: &NCountState<'_>,
    orig_len: usize,
    istart: i32,
    table_log: u8,
) -> Result<(u8, u8, usize), Error> {
    let mut ip = state.ip;
    let bit_count = state.bit_count;
    let remaining = state.remaining;
    let charnum = state.charnum;
    if remaining != 1 {
        return Err(Error::InvalidHuffmanTable);
    }
    if charnum > state.max_sv1 {
        return Err(Error::InvalidHuffmanTable);
    }
    if bit_count > 32 {
        return Err(Error::InvalidHuffmanTable);
    }
    // `charnum` is at least 1 here: the loop only exits after a count was
    // recorded or `charnum >= max_sv1 >= 1`.
    let max_sv = charnum - 1;
    ip += (bit_count + 7) >> 3;
    let consumed = usize::try_from(ip - istart).map_err(|_| Error::InvalidHuffmanTable)?;
    if consumed > orig_len {
        return Err(Error::InvalidHuffmanTable);
    }
    // `charnum <= max_sv1 <= 256`, so `max_sv <= 255` fits in `u8`.
    let max_sv_u8 = u8::try_from(max_sv).map_err(|_| Error::InvalidHuffmanTable)?;
    Ok((table_log, max_sv_u8, consumed))
}

/// Faithful port of the C `FSE_readNCount_body` control flow.
///
/// Parses an FSE `NCount` header (RFC 8878 §4.1.1 / C reference `FSE_readNCount_body`).
///
/// Writes the normalized counter table (length `max_symbol_value + 1`; entries are
/// the normalized counts: `-1` = low-probability symbol, `0` = absent, positive = count)
/// into `out`. Returns `(table_log, max_symbol_value, consumed_bytes)`.
///
/// # Errors
/// Returns `InvalidHuffmanTable` for a malformed or truncated header.
pub(crate) fn parse_ncount_body(
    src: &[u8],
    max_symbol_value: u8,
    out: &mut Vec<i16>,
) -> Result<(u8, u8, usize), Error> {
    let orig_len = src.len();
    let mut buffer;
    let src = if src.len() < 8 {
        buffer = [0u8; 8];
        buffer[..src.len()].copy_from_slice(src);
        &buffer
    } else {
        src
    };
    let istart = 0i32;
    let iend = i32::try_from(src.len()).map_err(|_| Error::InvalidHuffmanTable)?;
    let Some(arr4) = src.first_chunk::<4>() else {
        return Err(Error::UnexpectedEof);
    };
    let bit_stream = u32::from_le_bytes(*arr4);
    out.clear();
    out.try_reserve_exact(usize::from(max_symbol_value) + 1)
        .map_err(Error::OutOfMemory)?;
    out.resize(usize::from(max_symbol_value) + 1, 0);
    let nb_bits = i32::try_from((bit_stream & 0xF) + 5).map_err(|_| Error::InvalidHuffmanTable)?;
    if nb_bits > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    let bit_stream = bit_stream >> 4;
    // `nb_bits` is bounded to 5..=12 by the check above, fitting in `u8`.
    let table_log = u8::try_from(nb_bits).map_err(|_| Error::InvalidHuffmanTable)?;
    let mut state = NCountState {
        src,
        iend,
        ip: istart,
        bit_stream,
        bit_count: 4,
        nb_bits: nb_bits + 1,
        remaining: (1i32 << nb_bits) + 1,
        threshold: 1i32 << nb_bits,
        normalized_counter: out,
        charnum: 0,
        previous0: false,
        max_sv1: usize::from(max_symbol_value) + 1,
    };
    run_bit_loop(&mut state)?;
    validate_and_finalize(&state, orig_len, istart, table_log)
}
