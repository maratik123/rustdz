//! Double-fast matchfinder — faithful port of the C reference
//! `ZSTD_compressBlock_doubleFast_noDict_generic` (`zstd_double_fast.c`,
//! `ZSTD_dfast = 2`).
//!
//! Unlike the fast path, the double-fast path searches two positions per
//! iteration (ip and ip1), uses `kStepIncr = 1 << kSearchStrength` (256) and
//! two hash tables (long: hashLog / 8 bytes; small: chainLog / minMatch). No
//! chain table. It returns sequences carrying the raw C `offBase` values
//! (1..3 for repcodes, `offset + 3` for plain offsets).

use crate::error::Error;

use super::hash_table::hash_ptr;
use super::params::CParams;
use super::sequences::CompressSeq;

const HASH_READ_SIZE: usize = 8;
const K_STEP_INCR: usize = 1 << 8; // 1 << kSearchStrength (kSearchStrength = 8)

fn read_le64(data: &[u8], idx: usize) -> u64 {
    let bytes = data.get(idx..idx + 8).unwrap_or(&[0, 0, 0, 0, 0, 0, 0, 0]);
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn read_le32(data: &[u8], idx: usize) -> u32 {
    let bytes = data.get(idx..idx + 4).unwrap_or(&[0, 0, 0, 0]);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Number of bytes of match at `ins` starting at `match_pos`, capped at `iend`.
const fn count_match(data: &[u8], ins: usize, match_pos: usize, iend: usize) -> usize {
    let mut n = 0usize;
    while ins + n < iend && match_pos + n < data.len() && data[ins + n] == data[match_pos + n] {
        n += 1;
    }
    n
}

fn hash_long(data: &[u8], index: usize, hlog: u32) -> usize {
    usize::try_from(hash_ptr(&data[index..], hlog, 8)).unwrap_or(0)
}

fn hash_small(data: &[u8], index: usize, hlog: u32, mls: u32) -> usize {
    usize::try_from(hash_ptr(&data[index..], hlog, mls)).unwrap_or(0)
}

/// Shared, frame-level double-fast state. The C reference keeps the hash
/// tables and repcodes in the match state across blocks within a frame, so a
/// match may point back into a previous block of the same frame.
pub(crate) struct DoubleFastShared {
    hash_long: Vec<u32>,
    hash_small: Vec<u32>,
    offset_1: u32,
    offset_2: u32,
    offset_saved1: u32,
    offset_saved2: u32,
}

impl DoubleFastShared {
    pub(crate) fn new(hlog_long: u32, hlog_small: u32) -> Self {
        Self {
            hash_long: vec![0u32; 1usize << hlog_long],
            hash_small: vec![0u32; 1usize << hlog_small],
            offset_1: 1, // repStartValue[0]
            offset_2: 4, // repStartValue[1]
            offset_saved1: 0,
            offset_saved2: 0,
        }
    }
}

struct DoubleFastState<'a> {
    data: &'a [u8],
    hash_long: &'a mut Vec<u32>,
    hash_small: &'a mut Vec<u32>,
    anchor: usize,
    offset_1: u32,
    offset_2: u32,
    offset_saved1: u32,
    offset_saved2: u32,
    hlog_long: u32,
    hlog_small: u32,
    mls: u32,
    iend: usize,
    ilimit: usize,
}

impl DoubleFastState<'_> {
    /// Pushes a sequence (literals copied from `anchor..end`) into `sequences`.
    fn store_seq(
        &self,
        sequences: &mut Vec<CompressSeq>,
        literals: &mut Vec<u8>,
        end: usize,
        off_base: u32,
        match_length: usize,
    ) -> Result<(), Error> {
        let lit_len = end - self.anchor;
        literals.extend_from_slice(&self.data[self.anchor..end]);
        sequences.push(CompressSeq {
            literals_length: u32::try_from(lit_len).map_err(|_| Error::InvalidBlock)?,
            off_base,
            match_length: u32::try_from(match_length).map_err(|_| Error::InvalidBlock)?,
        });
        Ok(())
    }

    /// Complementary insertion + immediate repcode drain after a match.
    /// `curr` is the search position of the match (pre-backward-extension ip);
    /// the match ends at `ip` (already advanced past `m_length`).
    fn finish_match(
        &mut self,
        sequences: &mut Vec<CompressSeq>,
        curr: usize,
        mut ip: usize,
    ) -> Result<(), Error> {
        if ip > self.ilimit {
            return Ok(());
        }
        // Complementary insertion
        let index_to_insert = curr + 2;
        self.hash_long[hash_long(self.data, index_to_insert, self.hlog_long)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 1 {
            self.hash_long[hash_long(self.data, ip - 2, self.hlog_long)] =
                u32::try_from(ip - 2).map_err(|_| Error::InvalidBlock)?;
        }
        self.hash_small[hash_small(self.data, index_to_insert, self.hlog_small, self.mls)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 0 {
            self.hash_small[hash_small(self.data, ip - 1, self.hlog_small, self.mls)] =
                u32::try_from(ip - 1).map_err(|_| Error::InvalidBlock)?;
        }
        // Immediate repcode drain
        while ip <= self.ilimit
            && self.offset_2 > 0
            && read_le32(self.data, ip) == read_le32(self.data, ip - self.offset_2 as usize)
        {
            let r_length = count_match(
                self.data,
                ip + 4,
                ip + 4 - self.offset_2 as usize,
                self.iend,
            ) + 4;
            std::mem::swap(&mut self.offset_2, &mut self.offset_1);
            self.hash_small[hash_small(self.data, ip, self.hlog_small, self.mls)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            self.hash_long[hash_long(self.data, ip, self.hlog_long)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            sequences.push(CompressSeq {
                literals_length: 0,
                off_base: 1, // REPCODE1_TO_OFFBASE
                match_length: u32::try_from(r_length).map_err(|_| Error::InvalidBlock)?,
            });
            ip += r_length;
            self.anchor = ip;
        }
        Ok(())
    }
}

/// Runs the double-fast matchfinder on one block and returns `(literals, sequences)`.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the C double-fast loop structure; splitting would obscure the branch shape"
)]
pub(crate) fn double_fast_sequences(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    params: &CParams,
    shared: &mut DoubleFastShared,
) -> Result<(Vec<u8>, Vec<CompressSeq>), Error> {
    if block_end <= block_start {
        return Ok((Vec::new(), Vec::new()));
    }

    let hlog_long = params.hash_log;
    let hlog_small = params.chain_log;
    let mls = params.min_match;
    let window_size = 1usize << params.window_log;

    let iend = block_end;
    let ilimit = iend.saturating_sub(HASH_READ_SIZE);
    let prefix_start = iend.saturating_sub(window_size);

    let mut state = DoubleFastState {
        data,
        hash_long: &mut shared.hash_long,
        hash_small: &mut shared.hash_small,
        anchor: block_start,
        offset_1: shared.offset_1,
        offset_2: shared.offset_2,
        offset_saved1: shared.offset_saved1,
        offset_saved2: shared.offset_saved2,
        hlog_long,
        hlog_small,
        mls,
        iend,
        ilimit,
    };

    let mut literals = Vec::new();
    let mut sequences = Vec::new();

    let mut ip = block_start;
    if ip == prefix_start {
        ip += 1;
    }
    {
        let window_low = ip.saturating_sub(window_size);
        let max_rep = ip - window_low;
        if state.offset_2 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            state.offset_saved2 = state.offset_2;
            state.offset_2 = 0;
        }
        if state.offset_1 > u32::try_from(max_rep).map_err(|_| Error::InvalidBlock)? {
            state.offset_saved1 = state.offset_1;
            state.offset_1 = 0;
        }
    }

    'outer: loop {
        let mut step = 1usize;
        let mut next_step = ip + K_STEP_INCR;
        let mut ip1 = ip + step;
        if ip1 > ilimit {
            break 'outer;
        }

        let mut hl0 = hash_long(data, ip, hlog_long);
        let mut long_idx0 = state.hash_long[hl0] as usize;

        loop {
            let hs0 = hash_small(data, ip, hlog_small, mls);
            let small_idx0 = state.hash_small[hs0] as usize;
            let curr = ip;

            let curr_u32 = u32::try_from(curr).map_err(|_| Error::InvalidBlock)?;
            state.hash_long[hl0] = curr_u32;
            state.hash_small[hs0] = curr_u32;

            // noDict repcode check (offset_1)
            if state.offset_1 > 0
                && read_le32(data, ip + 1 - state.offset_1 as usize) == read_le32(data, ip + 1)
            {
                let m_length =
                    count_match(data, ip + 1 + 4, ip + 1 + 4 - state.offset_1 as usize, iend) + 4;
                ip += 1;
                state.store_seq(&mut sequences, &mut literals, ip, 1, m_length)?; // REPCODE1_TO_OFFBASE = 1
                state.anchor = ip + m_length;
                ip = state.anchor;
                state.finish_match(&mut sequences, curr, ip)?;
                ip = state.anchor;
                continue 'outer;
            }

            let hl1 = hash_long(data, ip1, hlog_long);

            // First matchFound: prefix long match (uses dummy address if long_idx0 < prefix_start)
            if long_idx0 > prefix_start && read_le64(data, long_idx0) == read_le64(data, ip) {
                let mut m_length = count_match(data, ip + 8, long_idx0 + 8, iend) + 8;
                let offset = u32::try_from(ip - long_idx0).map_err(|_| Error::InvalidBlock)?;
                while ip > state.anchor
                    && long_idx0 > prefix_start
                    && data[ip - 1] == data[long_idx0 - 1]
                {
                    ip -= 1;
                    long_idx0 -= 1;
                    m_length += 1;
                }
                state.store_seq(
                    &mut sequences,
                    &mut literals,
                    ip,
                    offset.saturating_add(3),
                    m_length,
                )?; // OFFSET_TO_OFFBASE
                state.offset_2 = state.offset_1;
                state.offset_1 = offset;
                if step < 4 {
                    state.hash_long[hl1] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
                }
                state.anchor = ip + m_length;
                ip = state.anchor;
                state.finish_match(&mut sequences, curr, ip)?;
                ip = state.anchor;
                continue 'outer;
            }

            let idx_l1 = state.hash_long[hl1] as usize;

            // Second matchFound: prefix short match
            if small_idx0 > prefix_start && read_le32(data, small_idx0) == read_le32(data, ip) {
                // short match found; check long match at +1
                let mut m_length = count_match(data, ip + 4, small_idx0 + 4, iend) + 4;
                let mut offset = u32::try_from(ip - small_idx0).map_err(|_| Error::InvalidBlock)?;
                let mut match_pos = small_idx0;

                if idx_l1 > prefix_start && read_le64(data, idx_l1) == read_le64(data, ip1) {
                    let l1_len = count_match(data, ip1 + 8, idx_l1 + 8, iend) + 8;
                    if l1_len > m_length {
                        ip = ip1;
                        m_length = l1_len;
                        offset = u32::try_from(ip - idx_l1).map_err(|_| Error::InvalidBlock)?;
                        match_pos = idx_l1;
                    }
                }

                while ip > state.anchor
                    && match_pos > prefix_start
                    && data[ip - 1] == data[match_pos - 1]
                {
                    ip -= 1;
                    match_pos -= 1;
                    m_length += 1;
                }

                state.store_seq(
                    &mut sequences,
                    &mut literals,
                    ip,
                    offset.saturating_add(3),
                    m_length,
                )?;
                state.offset_2 = state.offset_1;
                state.offset_1 = offset;
                if step < 4 {
                    state.hash_long[hl1] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
                }
                state.anchor = ip + m_length;
                ip = state.anchor;
                state.finish_match(&mut sequences, curr, ip)?;
                ip = state.anchor;
                continue 'outer;
            }

            if ip1 >= next_step {
                step += 1;
                next_step += K_STEP_INCR;
            }
            ip = ip1;
            ip1 += step;
            hl0 = hl1;
            long_idx0 = idx_l1;

            if ip1 > ilimit {
                break;
            }
        }
        break 'outer;
    }

    if state.anchor < iend {
        literals.extend_from_slice(&data[state.anchor..iend]);
    }
    shared.offset_1 = state.offset_1;
    shared.offset_2 = state.offset_2;
    shared.offset_saved1 = state.offset_saved1;
    shared.offset_saved2 = state.offset_saved2;
    Ok((literals, sequences))
}

#[cfg(test)]
mod tests {
    use crate::compress::params::{Strategy, params_for_level_with_window};

    #[test]
    fn seq_count_fixture_like() {
        let mut state = 0x5EED_u64;
        let mut block = [0u8; 4096];
        for i in (0..4096).step_by(8) {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9u64);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EBu64);
            let v = z ^ (z >> 31);
            let r = (4096 - i).min(8);
            block[i..i + r].copy_from_slice(&v.to_le_bytes()[..r]);
        }
        let n = 131_072usize;
        let mut buf = Vec::with_capacity(n);
        let mut counter = 0u32;
        let mut done = 0;
        while done < n {
            let want = 4096usize.min(n - done);
            buf.extend_from_slice(&block[..want]);
            if want >= 4 {
                let last = buf.len() - 1;
                buf[last - 3] = (counter & 0xFF) as u8;
                buf[last - 2] = ((counter >> 8) & 0xFF) as u8;
                buf[last - 1] = ((counter >> 16) & 0xFF) as u8;
                buf[last] = ((counter >> 24) & 0xFF) as u8;
            }
            counter += 1;
            done += want;
        }
        let params = params_for_level_with_window(3, n, 17).unwrap();
        let mut shared = super::DoubleFastShared::new(params.hash_log, params.chain_log);
        let (lit, seq) =
            super::double_fast_sequences(&buf, 0, buf.len(), &params, &mut shared).unwrap();
        assert_eq!(params.strategy, Strategy::DFast);
        // Mirrors C `ZSTD_compressBlock_doubleFast_noDict_generic` output on
        // the identical splitmix64-derived block (see zstd_double_fast.c).
        assert_eq!(seq.len(), 31);
        assert_eq!(seq[0].literals_length, 4096);
        assert_eq!(seq[0].off_base, 4099);
        assert_eq!(seq[0].match_length, 4092);
        for s in seq.iter().skip(1) {
            assert_eq!(s.literals_length, 1);
            assert_eq!(s.off_base, 1); // REPCODE1
            assert_eq!(s.match_length, 4095);
        }
        assert_eq!(lit.len(), 4096 + 30 + 4);
    }
}
