//! FSE `NCount` header parsing.

use crate::error::Error;

/// Reads the 4-byte little-endian word at `ip` and shifts it by `bit_count`.
fn read_le_u32_at(src: &[u8], ip: usize, bit_count: i32) -> Result<u32, Error> {
    let Some(arr4) = src.get(ip..).and_then(|s| s.first_chunk::<4>()) else {
        return Err(Error::UnexpectedEof);
    };
    Ok(u32::from_le_bytes(*arr4) >> bit_count)
}

/// Advances `ip` past the low bytes of `bit_count` and reloads the
/// little-endian stream at the new position. Returns the 4-byte read at the
/// new position shifted by the remaining `bit_count`.
fn advance_stream(
    src: &[u8],
    ip: &mut usize,
    bit_count: &mut i32,
    iend: usize,
) -> Result<u32, Error> {
    #[expect(
        clippy::cast_possible_wrap,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "i/ip/iend are small, bounded indices mirroring C FSE_readNCount_body"
    )]
    {
        if *ip <= iend - 7 || *ip as i32 + (*bit_count >> 3) <= iend as i32 - 4 {
            *ip += (*bit_count >> 3) as usize;
            *bit_count &= 7;
        } else {
            *bit_count -= 8 * (iend as i32 - 4 - *ip as i32);
            *bit_count &= 31;
            *ip = iend - 4;
        }
    }
    let bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
    Ok(bit_stream)
}

// Faithful port of the `previous0` branch in C FSE_readNCount_body. Returns
// `true` when the loop should terminate (charnum >= max_sv1).
fn handle_previous0(
    src: &[u8],
    ip: &mut usize,
    bit_count: &mut i32,
    iend: usize,
    bit_stream: &mut u32,
    charnum: &mut usize,
    max_sv1: usize,
) -> Result<bool, Error> {
    let mut repeats = (!*bit_stream | 0x8000_0000).trailing_zeros() >> 1;
    while repeats >= 12 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
        )]
        {
            *charnum += 3 * 12;
            if *ip <= iend - 7 {
                *ip += 3;
            } else {
                *bit_count -= 8 * (iend as i32 - 7 - *ip as i32);
                *bit_count &= 31;
                *ip = iend - 4;
            }
        }
        *bit_stream = read_le_u32_at(src, *ip, *bit_count)?;
        repeats = (!*bit_stream | 0x8000_0000).trailing_zeros() >> 1;
    }
    #[expect(
        clippy::cast_possible_wrap,
        reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
    )]
    {
        *charnum += 3 * repeats as usize;
        *bit_stream >>= 2 * repeats;
        *bit_count += 2 * repeats as i32;
        *charnum += (*bit_stream & 3) as usize;
        *bit_count += 2;
    }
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
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss,
        reason = "faithful port of C FSE_readNCount_body; indices are small and bounded"
    )]
    let count = if (state.bit_stream & (state.threshold as u32 - 1)) < max as u32 {
        let c = (state.bit_stream & (state.threshold as u32 - 1)) as i32;
        state.bit_count += state.nb_bits as i32 - 1;
        c
    } else {
        let mut c = (state.bit_stream & (2 * state.threshold - 1) as u32) as i32;
        if c >= state.threshold {
            c -= max;
        }
        state.bit_count += state.nb_bits as i32;
        c
    };
    let count = count - 1;
    if count >= 0 {
        state.remaining -= count;
    } else {
        state.remaining += count;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "normalized counts fit in i16"
    )]
    {
        state.normalized_counter[state.charnum] = count as i16;
    }
    state.charnum += 1;
    state.previous0 = count == 0;
    if state.remaining < state.threshold {
        if state.remaining <= 1 {
            return Ok(true);
        }
        state.nb_bits = (state.remaining.ilog2() + 1) as usize;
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
    iend: usize,
    ip: usize,
    bit_stream: u32,
    bit_count: i32,
    nb_bits: usize,
    remaining: i32,
    threshold: i32,
    normalized_counter: &'a mut Vec<i16>,
    charnum: usize,
    previous0: bool,
    max_sv1: usize,
}

// Faithful port of the C FSE_readNCount_body control flow; casts mirror the
// C reference (small, bounded indices).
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

const fn validate_and_finalize(
    state: &NCountState<'_>,
    orig_len: usize,
    istart: usize,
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
    let max_sv = charnum - 1;
    #[expect(
        clippy::cast_sign_loss,
        reason = "bit_count is non-negative by construction"
    )]
    {
        ip += (bit_count as usize + 7) >> 3;
    }
    let consumed = ip - istart;
    if consumed > orig_len {
        return Err(Error::InvalidHuffmanTable);
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "max_sv is a byte-bounded symbol index"
    )]
    let max_sv_u8 = max_sv as u8;
    Ok((table_log, max_sv_u8, consumed))
}

/// Faithful port of the C `FSE_readNCount_body` control flow; casts mirror the
/// C reference (small, bounded indices).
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
    let istart = 0usize;
    let iend = src.len();
    let Some(arr4) = src.first_chunk::<4>() else {
        return Err(Error::UnexpectedEof);
    };
    let bit_stream = u32::from_le_bytes(*arr4);
    out.clear();
    out.try_reserve_exact(usize::from(max_symbol_value) + 1)
        .map_err(Error::OutOfMemory)?;
    out.resize(usize::from(max_symbol_value) + 1, 0);
    let nb_bits = (bit_stream & 0xF) as usize + 5;
    if nb_bits > 12 {
        return Err(Error::InvalidHuffmanTable);
    }
    let bit_stream = bit_stream >> 4;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "nb_bits is bounded to <= 12 by the earlier check"
    )]
    let table_log = nb_bits as u8;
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
