//! Sequences section encoding: first/loop sequence emission and the section header.

use super::entropy::{FseEntropy, build_sequences_statistics};
use super::seq_store::{CompressSeq, LONGNBSEQ, MINMATCH, SeqStore, seq_to_codes};
use crate::compress::consts::{LL_FSE_LOG, ML_FSE_LOG, OF_FSE_LOG};
use crate::compress::fse::{BitCStream, CState, encode_symbol, flush_c_state, init_c_state2};
use crate::decompress::sequences::{LL_BITS, ML_BITS};
use crate::error::Error;
use crate::parameters::Strategy;
use crate::workspace::EntropyScratch;

/// Slice-of-code views of a sequence store (used by the first-sequence and
/// loop-seq encoders).
struct SeqCodes<'a> {
    nb_seq: usize,
    ll_codes: &'a [u8],
    of_codes: &'a [u8],
    ml_codes: &'a [u8],
    sequences: &'a [CompressSeq],
}

fn seq_codes(store: &SeqStore) -> SeqCodes<'_> {
    SeqCodes {
        nb_seq: store.nb_seq(),
        ll_codes: &store.ll_code,
        of_codes: &store.of_code,
        ml_codes: &store.ml_code,
        sequences: &store.sequences,
    }
}

/// Initialize the three C states from the last sequence and emit its bit payload.
fn encode_first_seq(
    stream: &mut BitCStream,
    next: &FseEntropy,
    store: &SeqStore,
) -> Result<(CState, CState, CState), Error> {
    let seq = seq_codes(store);
    let nb_seq = seq.nb_seq;
    let ll_codes = seq.ll_codes;
    let of_codes = seq.of_codes;
    let ml_codes = seq.ml_codes;
    let sequences = seq.sequences;
    let mut ml_state = CState::default();
    let mut of_state = CState::default();
    let mut ll_state = CState::default();

    init_c_state2(
        &mut ml_state,
        &next.matchlength_c_table,
        u32::from(ml_codes[nb_seq - 1]),
    )?;
    init_c_state2(
        &mut of_state,
        &next.offcode_c_table,
        u32::from(of_codes[nb_seq - 1]),
    )?;
    init_c_state2(
        &mut ll_state,
        &next.litlength_c_table,
        u32::from(ll_codes[nb_seq - 1]),
    )?;

    let ll_bits_first = u32::from(LL_BITS[ll_codes[nb_seq - 1] as usize]);
    let ml_bits_first = u32::from(ML_BITS[ml_codes[nb_seq - 1] as usize]);

    stream.add_bits(sequences[nb_seq - 1].literals_length, ll_bits_first);
    stream.add_bits(
        sequences[nb_seq - 1].match_length.saturating_sub(MINMATCH),
        ml_bits_first,
    );
    stream.add_bits(
        sequences[nb_seq - 1].off_base,
        u32::from(of_codes[nb_seq - 1]),
    );
    stream.flush_bits();

    Ok((ml_state, of_state, ll_state))
}

/// Emit the remaining sequences (reversed order).
fn encode_loop_seq(
    stream: &mut BitCStream,
    store: &SeqStore,
    ml_state: &mut CState,
    of_state: &mut CState,
    ll_state: &mut CState,
) -> Result<(), Error> {
    let seq = seq_codes(store);
    let nb_seq = seq.nb_seq;
    let ll_codes = seq.ll_codes;
    let of_codes = seq.of_codes;
    let ml_codes = seq.ml_codes;
    let sequences = seq.sequences;
    for n in (0..nb_seq - 1).rev() {
        let ll_c = u32::from(ll_codes[n]);
        let of_c = of_codes[n];
        let ml_c = u32::from(ml_codes[n]);
        let ll_bits = u32::from(LL_BITS[ll_c as usize]);
        let of_bits = u32::from(of_c);
        let ml_bits = u32::from(ML_BITS[ml_c as usize]);
        encode_symbol(stream, of_state, u32::from(of_c))?;
        encode_symbol(stream, ml_state, ml_c)?;
        encode_symbol(stream, ll_state, ll_c)?;
        if of_bits + ml_bits + ll_bits >= 64 - 7 - (LL_FSE_LOG + ML_FSE_LOG + OF_FSE_LOG) {
            stream.flush_bits();
        }
        stream.add_bits(sequences[n].literals_length, ll_bits);
        stream.add_bits(sequences[n].match_length.saturating_sub(MINMATCH), ml_bits);
        if of_bits + ml_bits + ll_bits > 56 {
            stream.flush_bits();
        }
        stream.add_bits(sequences[n].off_base, of_bits);
        stream.flush_bits();
    }
    Ok(())
}

/// Mirrors C `ZSTD_encodeSequences_body` (`MEM_64bits`, no longOffsets).
pub(crate) fn encode_sequences_body(
    store: &SeqStore,
    next: &FseEntropy,
    out: &mut Vec<u8>,
    entropy: &mut EntropyScratch,
) -> Result<usize, Error> {
    let nb_seq = store.nb_seq();
    let bound = nb_seq * 3 + 4096;
    let mut stream = BitCStream::new(&mut entropy.bitstream_buf, bound)?;

    let (mut ml_state, mut of_state, mut ll_state) = encode_first_seq(&mut stream, next, store)?;

    encode_loop_seq(
        &mut stream,
        store,
        &mut ml_state,
        &mut of_state,
        &mut ll_state,
    )?;

    flush_c_state(&mut stream, &ml_state);
    flush_c_state(&mut stream, &of_state);
    flush_c_state(&mut stream, &ll_state);
    let total_size = stream.close_stream()?;
    let bytes = stream.bytes();
    if bytes.len() < total_size {
        return Err(Error::DestinationTooSmall);
    }
    out.extend_from_slice(&bytes[..total_size]);
    Ok(total_size)
}

/// Mirrors C `ZSTD_entropyCompressSeqStore_internal` sequences section:
/// nbSeq header + seqHead + per-type table bodies + bitstream.
///
/// Returns (`bytes_written`, `lastCountSize`).
pub(crate) fn encode_sequences_section(
    store: &mut SeqStore,
    // note: `store` is mutated via `seq_to_codes` below
    prev: &FseEntropy,
    next: &mut FseEntropy,
    strategy: Strategy,
    out: &mut Vec<u8>,
    entropy: &mut EntropyScratch,
) -> Result<(usize, usize), Error> {
    let nb_seq = store.nb_seq();
    if nb_seq < 128 {
        out.push(u8::try_from(nb_seq).map_err(|_| Error::InvalidBlock)?);
    } else if nb_seq < LONGNBSEQ {
        out.push(u8::try_from((nb_seq >> 8) + 0x80).map_err(|_| Error::InvalidBlock)?);
        out.push(u8::try_from(nb_seq & 0xFF).map_err(|_| Error::InvalidBlock)?);
    } else {
        out.push(0xFF);
        let low = u16::try_from(nb_seq - LONGNBSEQ).map_err(|_| Error::InvalidBlock)?;
        out.push(low.to_le_bytes()[0]);
        out.push(low.to_le_bytes()[1]);
    }
    if nb_seq == 0 {
        // C: keep the nbSeq header, reuse prev tables, return (nbSeq bytes, 0).
        *next = prev.clone();
        return Ok((out.len(), 0));
    }

    seq_to_codes(store)?;

    let seq_head_pos = out.len();
    out.push(0); // seqHead placeholder

    let (ll_type, of_type, ml_type, last_count_size) =
        build_sequences_statistics(store, nb_seq, prev, next, strategy, out, entropy)?;

    let seq_head = ((ll_type as u8) << 6) | ((of_type as u8) << 4) | ((ml_type as u8) << 2);
    out[seq_head_pos] = seq_head;

    let bitstream_size = encode_sequences_body(store, next, out, entropy)?;

    // C `ZSTD_entropyCompressSeqStore_internal`: `lastCountSize &&
    // lastCountSize + bitstreamSize < 4` returns 0 (decline; caller emits
    // a raw block, entropy tables not confirmed).
    if last_count_size > 0 && last_count_size + bitstream_size < 4 {
        return Ok((0, last_count_size));
    }

    Ok((out.len(), last_count_size))
}
