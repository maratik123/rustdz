use super::hash::{hash_long, hash_small};
use crate::common::{count_match, read_ne32, read_ne64};
use crate::compress::params::MinMatch;
use crate::compress::sequences::CompressSeq;
use crate::error::Error;

/// Shared match-search context for the `check_*_match` arms: the mutable
/// output vectors plus the search position/bookkeeping.
pub(crate) struct MatchSearchCtx<'a> {
    pub(crate) sequences: &'a mut Vec<CompressSeq>,
    pub(crate) literals: &'a mut Vec<u8>,
    pub(crate) ip: &'a mut usize,
    pub(crate) ip1: usize,
    pub(crate) hl1: usize,
    pub(crate) prefix_start: usize,
    pub(crate) step: usize,
    pub(crate) curr: usize,
    /// Native-endian read of the current position — reused for both checks
    /// instead of re-reading 4/8 bytes twice per iteration.
    pub(crate) cur64: u64,
    pub(crate) cur32: u32,
    /// Native-endian read of ip1 — reused for the `idx_l1` comparison instead of
    /// re-reading 8 bytes per iteration.
    pub(crate) ip1_native: u64,
}

pub(crate) struct DoubleFastState<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) hash_long: &'a mut Vec<u32>,
    pub(crate) hash_small: &'a mut Vec<u32>,
    pub(crate) anchor: usize,
    pub(crate) offset: [u32; 2],
    pub(crate) offset_saved: [u32; 2],
    pub(crate) hlog_long: u8,
    pub(crate) hlog_small: u8,
    pub(crate) mls: MinMatch,
    pub(crate) iend: usize,
    pub(crate) ilimit: usize,
    pub(crate) prefix_len: usize,
    pub(crate) dict_valid: bool,
    pub(crate) attach: bool,
    pub(crate) dict_hlog_long: u8,
    pub(crate) dict_hlog_small: u8,
    pub(crate) dict_long: &'a mut Vec<u32>,
    pub(crate) dict_small: &'a mut Vec<u32>,
}

impl DoubleFastState<'_> {
    /// Pushes a sequence (literals copied from `anchor..end`) into `sequences`.
    pub(crate) fn store_seq(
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
    pub(crate) fn finish_match(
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
        self.hash_long[hash_long(&self.data[index_to_insert..], self.hlog_long)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 1 {
            self.hash_long[hash_long(&self.data[ip - 2..], self.hlog_long)] =
                u32::try_from(ip - 2).map_err(|_| Error::InvalidBlock)?;
        }
        self.hash_small[hash_small(&self.data[index_to_insert..], self.hlog_small, self.mls)] =
            u32::try_from(index_to_insert).map_err(|_| Error::InvalidBlock)?;
        if ip > 0 {
            self.hash_small[hash_small(&self.data[ip - 1..], self.hlog_small, self.mls)] =
                u32::try_from(ip - 1).map_err(|_| Error::InvalidBlock)?;
        }
        // Immediate repcode drain
        while ip <= self.ilimit && self.offset[1] > 0 {
            let Some(target) = ip.checked_sub(self.offset[1] as usize) else {
                break;
            };
            if !self.repcode_target_ok(target)
                || read_ne32(self.data, ip) != read_ne32(self.data, target)
            {
                break;
            }
            let r_length = count_match(self.data, ip + 4, target + 4, self.iend) + 4;
            self.offset.swap(1, 0);
            self.hash_small[hash_small(&self.data[ip..], self.hlog_small, self.mls)] =
                u32::try_from(ip).map_err(|_| Error::InvalidBlock)?;
            self.hash_long[hash_long(&self.data[ip..], self.hlog_long)] =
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

    /// Backward-extension bound for a match at `match_pos`: 0 for a
    /// dictionary match, `prefix_len` for an input match when the dict is
    /// valid (C extDict), otherwise the window-low `prefix_start`.
    pub(crate) const fn backward_bound(&self, match_pos: usize, prefix_start: usize) -> usize {
        if self.dict_valid {
            if match_pos < self.prefix_len {
                0
            } else {
                self.prefix_len
            }
        } else {
            prefix_start
        }
    }

    /// Back-extension of a match: compares 8 bytes at a time while at least 8
    /// bytes are common, then finishes with a byte-wise tail. `anchor` and
    /// `bound` are the limits.
    pub(crate) fn extend_backward(
        data: &[u8],
        mut ip_e: usize,
        mut match_pos: usize,
        mut m_length: usize,
        anchor: usize,
        bound: usize,
    ) -> (usize, usize) {
        loop {
            let d = ip_e
                .saturating_sub(anchor)
                .min(match_pos.saturating_sub(bound));
            if d < 8 {
                break;
            }
            // `d >= 8` keeps both `ip_e - 8` / `match_pos - 8` at or above
            // `anchor` / `bound`; callers only pass positions with an 8-byte
            // read, so the upper bounds hold too.
            let (Some(&a_bytes), Some(&b_bytes)) = (
                data[ip_e - 8..ip_e].first_chunk::<8>(),
                data[match_pos - 8..match_pos].first_chunk::<8>(),
            ) else {
                break;
            };
            let diff = u64::from_ne_bytes(a_bytes) ^ u64::from_ne_bytes(b_bytes);
            if diff == 0 {
                ip_e -= 8;
                match_pos -= 8;
                m_length += 8;
                continue;
            }
            // Matching suffix from the end: little-endian byte order puts the
            // end bytes in the MSB side, big-endian in the LSB side.
            let k = cfg_select! {
                target_endian = "little" => diff.leading_zeros(),
                target_endian = "big" => diff.trailing_zeros(),
            } as usize
                / 8;
            ip_e -= k;
            match_pos -= k;
            m_length += k;
            // The byte at the matched boundary is guaranteed to mismatch —
            // no further backward scan is needed.
            break;
        }
        while ip_e > anchor && match_pos > bound && data[ip_e - 1] == data[match_pos - 1] {
            ip_e -= 1;
            match_pos -= 1;
            m_length += 1;
        }
        (ip_e, m_length)
    }

    /// A repcode target in the last 4 bytes of the dictionary segment is
    /// rejected: C `ZSTD_index_overlap_check` requires the 4-byte read at
    /// the target to stay inside the (non-contiguous) dictionary buffer.
    /// The merged Rust window is contiguous, so the read would silently
    /// cross into the input and must be rejected to match C.
    pub(crate) const fn repcode_target_ok(&self, target: usize) -> bool {
        !(target < self.prefix_len && target + 4 > self.prefix_len)
    }

    /// Repcode check (`offset_1`): emit a `REPCODE1` match.
    pub(crate) fn check_repcode(
        &mut self,
        sequences: &mut Vec<CompressSeq>,
        literals: &mut Vec<u8>,
        data: &[u8],
        ip: &mut usize,
        curr: usize,
    ) -> Result<bool, Error> {
        let Some(target) = (*ip + 1).checked_sub(self.offset[0] as usize) else {
            return Ok(false);
        };
        if self.offset[0] > 0
            && self.repcode_target_ok(target)
            && read_ne32(data, target) == read_ne32(data, *ip + 1)
        {
            let m_length = count_match(data, *ip + 1 + 4, target + 4, self.iend) + 4;
            *ip += 1;
            self.store_seq(sequences, literals, *ip, 1, m_length)?; // REPCODE1_TO_OFFBASE = 1
            self.anchor = *ip + m_length;
            *ip = self.anchor;
            self.finish_match(sequences, curr, *ip)?;
            *ip = self.anchor;
            return Ok(true);
        }
        Ok(false)
    }

    /// First matchFound: long-hash match (using a dummy address if idx < `prefix_start`).
    pub(crate) fn check_long_match(
        &mut self,
        ctx: &mut MatchSearchCtx<'_>,
        long_idx0: usize,
        dict_idx0: usize,
    ) -> Result<bool, Error> {
        let data = self.data;
        let main_ok = if self.attach {
            long_idx0 >= self.prefix_len
        } else {
            self.dict_valid || long_idx0 > ctx.prefix_start
        };
        if main_ok && read_ne64(data, long_idx0) == ctx.cur64 {
            let mut m_length = count_match(data, *ctx.ip + 8, long_idx0 + 8, self.iend) + 8;
            let offset = u32::try_from(*ctx.ip - long_idx0).map_err(|_| Error::InvalidBlock)?;
            let match_pos = long_idx0;
            let mut ip_e = *ctx.ip;
            let (new_ip_e, new_m_length) = Self::extend_backward(
                data,
                ip_e,
                match_pos,
                m_length,
                self.anchor,
                self.backward_bound(match_pos, ctx.prefix_start),
            );
            ip_e = new_ip_e;
            m_length = new_m_length;
            *ctx.ip = ip_e;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?; // OFFSET_TO_OFFBASE
            self.offset[1] = self.offset[0];
            self.offset[0] = offset;
            if ctx.step < 4 && !self.attach {
                self.hash_long[ctx.hl1] =
                    u32::try_from(ctx.ip1).map_err(|_| Error::InvalidBlock)?;
            }
            self.anchor = *ctx.ip + m_length;
            *ctx.ip = self.anchor;
            self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
            *ctx.ip = self.anchor;
            return Ok(true);
        }
        if self.attach && dict_idx0 > 0 && read_ne64(data, dict_idx0) == ctx.cur64 {
            let mut m_length = count_match(data, *ctx.ip + 8, dict_idx0 + 8, self.iend) + 8;
            let offset = u32::try_from(*ctx.ip - dict_idx0).map_err(|_| Error::InvalidBlock)?;
            let (new_ip_e, new_m_length) = Self::extend_backward(
                data,
                *ctx.ip,
                dict_idx0,
                m_length,
                self.anchor,
                self.backward_bound(dict_idx0, ctx.prefix_start),
            );
            *ctx.ip = new_ip_e;
            m_length = new_m_length;
            self.store_seq(
                ctx.sequences,
                ctx.literals,
                *ctx.ip,
                offset.saturating_add(3),
                m_length,
            )?;
            self.offset[1] = self.offset[0];
            self.offset[0] = offset;
            if ctx.step < 4 && !self.attach {
                self.hash_long[ctx.hl1] =
                    u32::try_from(ctx.ip1).map_err(|_| Error::InvalidBlock)?;
            }
            self.anchor = *ctx.ip + m_length;
            *ctx.ip = self.anchor;
            self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
            *ctx.ip = self.anchor;
            return Ok(true);
        }
        Ok(false)
    }

    /// Short match, then `_search_next_long`: after a short candidate
    /// (main first, dict only in attach mode) check both long+1 candidates
    /// (main first, then dict). A long+1 match is taken unconditionally in
    /// attach mode (C `dictMatchState`); otherwise it must beat the short match.
    pub(crate) fn check_short_match(
        &mut self,
        ctx: &mut MatchSearchCtx<'_>,
        small_idx0: usize,
        idx_l1: usize,
        dict_small_idx0: usize,
        dict_idx_l1: usize,
    ) -> Result<bool, Error> {
        let data = self.data;
        let ip1 = ctx.ip1;

        let main_small_ok = if self.attach {
            small_idx0 > self.prefix_len
        } else {
            self.dict_valid || small_idx0 > ctx.prefix_start
        };
        let short_idx = if main_small_ok && read_ne32(data, small_idx0) == ctx.cur32 {
            small_idx0
        } else if self.attach
            && dict_small_idx0 > 0
            && read_ne32(data, dict_small_idx0) == ctx.cur32
        {
            dict_small_idx0
        } else {
            return Ok(false);
        };

        let mut m_length = count_match(data, *ctx.ip + 4, short_idx + 4, self.iend) + 4;
        let mut offset = u32::try_from(*ctx.ip - short_idx).map_err(|_| Error::InvalidBlock)?;
        let mut match_pos = short_idx;
        let mut ip_e = *ctx.ip;

        let main_l1_ok = if self.attach {
            idx_l1 >= self.prefix_len
        } else {
            self.dict_valid || idx_l1 > ctx.prefix_start
        };
        let mut long_selected = false;
        if main_l1_ok && read_ne64(data, idx_l1) == ctx.ip1_native {
            let l1_len = count_match(data, ip1 + 8, idx_l1 + 8, self.iend) + 8;
            if self.attach || l1_len > m_length {
                ip_e = ip1;
                m_length = l1_len;
                offset = u32::try_from(ip_e - idx_l1).map_err(|_| Error::InvalidBlock)?;
                match_pos = idx_l1;
                long_selected = true;
            }
        }
        if !long_selected && dict_idx_l1 > 0 && read_ne64(data, dict_idx_l1) == ctx.ip1_native {
            let l1_len = count_match(data, ip1 + 8, dict_idx_l1 + 8, self.iend) + 8;
            if self.attach || l1_len > m_length {
                ip_e = ip1;
                m_length = l1_len;
                offset = u32::try_from(ip_e - dict_idx_l1).map_err(|_| Error::InvalidBlock)?;
                match_pos = dict_idx_l1;
            }
        }

        let (new_ip_e, new_m_length) = Self::extend_backward(
            data,
            ip_e,
            match_pos,
            m_length,
            self.anchor,
            self.backward_bound(match_pos, ctx.prefix_start),
        );
        ip_e = new_ip_e;
        m_length = new_m_length;

        *ctx.ip = ip_e;
        self.store_seq(
            ctx.sequences,
            ctx.literals,
            *ctx.ip,
            offset.saturating_add(3),
            m_length,
        )?;
        self.offset[1] = self.offset[0];
        self.offset[0] = offset;
        if ctx.step < 4 && !self.attach {
            self.hash_long[ctx.hl1] = u32::try_from(ip1).map_err(|_| Error::InvalidBlock)?;
        }
        self.anchor = *ctx.ip + m_length;
        *ctx.ip = self.anchor;
        self.finish_match(ctx.sequences, ctx.curr, *ctx.ip)?;
        *ctx.ip = self.anchor;
        Ok(true)
    }
}
