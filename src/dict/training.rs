//! Dictionary content + assembly: `best_segment`/`build_content`/
//! `assemble_dict` (fastcover common-segment learning and header assembly).

use super::entropy::write_entropy_tables;
use super::state::ZSTD_MAGIC_DICTIONARY;
use super::stats::TrainingStats;
use crate::common::highbit32;
use crate::compress::hash_table::hash_ptr;
use crate::compress::params::MinMatch::MinMatch8;
use crate::error::Error;
use xxhash_rust::xxh64::xxh64;

// C `zdict.h`: ZDICT_DICTSIZE_MIN / ZDICT_CONTENTSIZE_MIN / MINRATIO.
const ZDICT_DICTSIZE_MIN: usize = 256;
const ZDICT_CONTENTSIZE_MIN: usize = 128;
const MIN_SAMPLES_SIZE: usize = ZDICT_CONTENTSIZE_MIN * 4;

// Fastcover defaults (C `ZDICT_trainFromBuffer`): d=8, steps=4, f=20 (DEFAULT_F),
// accel=1, splitPoint=0.75 (DEFAULT_SPLITPOINT). We build a single common-segment
// cover over the training samples rather than the full optimize-params sweep; this
// is the chosen implementation for 4.1.3.3.
const FASTCOVER_D: usize = 8;
const FASTCOVER_F: u8 = 20;
const FASTCOVER_K: usize = 2000;

/// Slides a window over `[begin, end)` and returns the highest-scoring segment
/// `(best_begin, best_end, best_score)`. `segment_freqs` is reused across epochs.
pub(crate) fn best_segment(
    data: &[u8],
    freqs: &[u32],
    segment_freqs: &mut [u32],
    begin: usize,
    end: usize,
) -> (usize, usize, u32) {
    segment_freqs.fill(0);
    let mut best_begin = begin;
    let mut best_end = begin;
    let mut best_score = 0u32;
    let mut seg_begin = begin;
    let mut score = 0u32;
    for e in begin..end {
        let h = hash_ptr(&data[e..], FASTCOVER_F, MinMatch8) as usize;
        if segment_freqs[h] == 0 {
            score += freqs[h];
        }
        segment_freqs[h] += 1;
        // Drop first position once window exceeds k.
        if e - seg_begin + 1 > FASTCOVER_K - FASTCOVER_D + 1 {
            let del = hash_ptr(&data[seg_begin..], FASTCOVER_F, MinMatch8) as usize;
            segment_freqs[del] -= 1;
            if segment_freqs[del] == 0 {
                score -= freqs[del];
            }
            seg_begin += 1;
        }
        if score > best_score {
            best_score = score;
            best_begin = seg_begin;
            best_end = e + 1;
        }
    }
    (best_begin, best_end, best_score)
}

/// Mirrors C `ZDICT_maxRep`: largest repStartValue (8). The final dictionary
/// content must be at least this many bytes.
const MIN_CONTENT_SIZE: usize = 8;

/// Greedy common-segment content learner mirroring the fastcover approach:
/// compute dmer frequencies, sweep epochs selecting the highest-score segment,
/// zero out covered dmers, and keep the best segments until the content reaches
/// `max_size`. Capped to `max_size`.
pub(crate) fn build_content(data: &[u8], max_size: usize) -> Vec<u8> {
    if data.len() < FASTCOVER_D || max_size == 0 {
        return Vec::new();
    }
    let n_dmers = data.len() - FASTCOVER_D + 1;
    let mut freqs = vec![0u32; 1usize << FASTCOVER_F];
    for window in data.windows(FASTCOVER_D) {
        freqs[hash_ptr(window, FASTCOVER_F, MinMatch8) as usize] += 1;
    }
    let mut segment_freqs = vec![0u32; 1usize << FASTCOVER_F];
    // Epochs: one per target dictionary chunk, mirroring COVER_computeEpochs.
    let epochs_num = (max_size / FASTCOVER_K).max(1);
    let epoch_size = (n_dmers / epochs_num).max(1);
    let mut content = Vec::new();
    let mut epoch = 0usize;
    let mut zero_run = 0usize;
    loop {
        if content.len() >= max_size {
            break;
        }
        let begin = (epoch * epoch_size).min(n_dmers);
        let end = ((epoch + 1) * epoch_size).min(n_dmers);
        if begin >= end {
            break;
        }
        // Slide best segment over the epoch.
        let (best_begin, best_end, best_score) =
            best_segment(data, &freqs, &mut segment_freqs, begin, end);
        if best_score == 0 {
            zero_run += 1;
            if zero_run >= 10 {
                break;
            }
            epoch = (epoch + 1) % epochs_num.max(1);
            continue;
        }
        zero_run = 0;
        let segment_size = (best_end - best_begin + FASTCOVER_D - 1).min(max_size - content.len());
        if segment_size < FASTCOVER_D {
            break;
        }
        let take = best_end - best_begin;
        content.extend_from_slice(&data[best_begin..best_begin + take]);
        // Zero out covered dmers.
        for window in data[best_begin..]
            .windows(FASTCOVER_D)
            .take(best_end - best_begin)
        {
            let h = hash_ptr(window, FASTCOVER_F, MinMatch8) as usize;
            freqs[h] = 0;
        }
        epoch = (epoch + 1) % epochs_num.max(1);
    }
    content.truncate(max_size);
    content
}

/// Mirrors C `ZDICT_finalizeDictionary` content finalize + assembly.
///
/// `samples` are contiguous slices; `max_size` is the buffer capacity.
/// Returns the full dictionary bytes (magic + dictID + entropy tables +
/// padding + content) or an error.
pub(crate) fn assemble_dict(
    stats: &TrainingStats,
    samples: &[&[u8]],
    max_size: usize,
) -> Result<Vec<u8>, Error> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();

    // Checks (mirroring ZDICT_finalizeDictionary + fastcover).
    let total = data.len();
    if total < MIN_SAMPLES_SIZE {
        return Err(Error::InvalidArgument(
            "not enough source to create dictionary",
        ));
    }
    if max_size < ZDICT_DICTSIZE_MIN {
        return Err(Error::InvalidArgument(
            "requested dictionary size is too small",
        ));
    }
    let dictbuffer_capacity = max_size;

    // Entropy tables.
    let max_size_u32 = u32::try_from(max_size).unwrap_or(u32::MAX);
    let offcode_max = highbit32(max_size_u32.saturating_add(128 << 10));
    let mut header = Vec::new();
    let offcode_max_u8 = u8::try_from(offcode_max).unwrap_or(u8::MAX);
    write_entropy_tables(stats, offcode_max_u8, &mut header)?;

    // Content learner.
    let content = build_content(&data, dictbuffer_capacity);

    // dictID over content (C: compliantID).
    let random_id = xxh64(&content, 0);
    let dict_id = u32::try_from(random_id % ((1u64 << 31) - 32768))
        .unwrap_or(0)
        .wrapping_add(32768);

    // Build header: magic + dictID + entropy tables.
    let mut full_header_bytes = Vec::new();
    full_header_bytes.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
    full_header_bytes.extend_from_slice(&dict_id.to_le_bytes());
    full_header_bytes.extend_from_slice(&header);
    let h_size = full_header_bytes.len();

    // Shrink content if it doesn't fit.
    let content_size_cap = dictbuffer_capacity.saturating_sub(h_size);
    let content_size = content.len().min(content_size_cap);
    let content = content[..content_size].to_vec();

    // Padding.
    let min_content_size = MIN_CONTENT_SIZE;
    let padding_size = if content_size < min_content_size {
        if h_size + min_content_size > dictbuffer_capacity {
            return Err(Error::InvalidArgument(
                "dict buffer capacity too small to fit max repcode",
            ));
        }
        min_content_size - content_size
    } else {
        0
    };

    let total_size = h_size + padding_size + content_size;
    let mut out = vec![0u8; total_size];
    out[..h_size].copy_from_slice(&full_header_bytes);
    // padding stays zero
    let content_start = h_size + padding_size;
    out[content_start..total_size].copy_from_slice(&content);
    Ok(out)
}

#[cfg(test)]
pub(crate) fn valid_full_dict(dict_id: u32, content: &[u8]) -> Vec<u8> {
    // Build a real, valid header via the training path (mirroring
    // write_entropy_tables) instead of placeholder bytes.
    let mut stats = TrainingStats::default();
    stats.count_lit[b'a' as usize] = 40;
    stats.count_lit[b'b' as usize] = 30;
    stats.count_lit[b'c' as usize] = 20;
    stats.count_lit[b'd' as usize] = 10;
    stats.offcode_count[0] = 25;
    stats.offcode_count[1] = 20;
    stats.offcode_count[2] = 15;
    stats.offcode_count[3] = 10;
    stats.offcode_count[4] = 5;
    stats.match_length_count[0] = 30;
    stats.match_length_count[1] = 25;
    stats.match_length_count[2] = 20;
    stats.lit_length_count[0] = 35;
    stats.lit_length_count[1] = 30;
    stats.lit_length_count[2] = 25;
    let mut header = Vec::new();
    write_entropy_tables(&stats, 4, &mut header).expect("tables should build");
    let mut d = Vec::new();
    d.extend_from_slice(&ZSTD_MAGIC_DICTIONARY.to_le_bytes());
    d.extend_from_slice(&dict_id.to_le_bytes());
    d.extend_from_slice(&header);
    d.extend_from_slice(content);
    d
}
