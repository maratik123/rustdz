use crate::error::Error;

use super::options::MTOptions;

/// Mirrors `ZSTDMT_serialState_reset` + `ZSTDMT_serialState_genSequences` (Stage 6.8.6 5a):
/// builds the per-job LDM sequence stores for a multi-job frame.
///
/// A virtual frame (`dict || chunk`) is used as the LDM source so the dict is
/// hashed with the same window-relative referential as the content (job 0's
/// prefix is the dict, exactly as the C reference). Generating sequentially in
/// job order with one persistent [`LdState`] is byte-identical to the C lazy
/// per-job pass, because jobs are contiguous. The result is only stored in
/// `BuiltJobs::serial_ldm` is consumed by the worker dispatch (5b).
pub(super) fn build_serial_ldm_state(
    chunk: &[u8],
    jobs: &[(usize, usize)],
    opts: &MTOptions,
    params: &crate::compress::params::CParams,
    job_size: usize,
) -> Result<Vec<crate::compress::ldm::RawSeqStore>, Error> {
    use crate::compress::ldm::{
        LdState, LdmParams, fill_dict_hash_table, generate_sequences, resolve_enable_ldm,
        window_update,
    };

    let enabled = opts
        .enable_ldm
        .unwrap_or_else(|| resolve_enable_ldm(params.strategy, u32::from(params.window_log.get())));
    if !enabled {
        return Ok(Vec::new());
    }
    let ldm_params = LdmParams::with_overrides(
        params,
        &crate::compress::params::LdmOverrides {
            hash_log: opts.ldm_hash_log,
            bucket_size_log: opts.ldm_bucket_size_log,
            min_match: opts.ldm_min_match,
            hash_rate_log: opts.ldm_hash_rate_log,
        },
    );
    let dict = opts.dictionary.as_deref().filter(|d| !d.is_empty());
    // Virtual frame: dict (prefix) || chunk, so content positions stay in the
    // same raw referential as the plain path (window base = -2).
    let mut owned_virtual;
    let frame: &[u8] = match dict {
        Some(d) => {
            owned_virtual = Vec::with_capacity(d.len() + chunk.len());
            owned_virtual.extend_from_slice(d);
            owned_virtual.extend_from_slice(chunk);
            &owned_virtual
        }
        None => chunk,
    };
    let dict_offset = dict.map_or(0, <[u8]>::len);

    let mut state = LdState::new(-2, &ldm_params);
    if let Some(d) = dict {
        // Mirror ZSTDMT_serialState_reset: window_update + fillHashTable, then
        // loadedDictEnd = dictEnd - window.base (window-relative). The dict
        // occupies virtual positions 0..dictSize (prefix), so local splits
        // are dict offsets.
        window_update(&mut state, 0, d.len(), false, true);
        fill_dict_hash_table(&mut state, d, &ldm_params);
        // C: loadedDictEnd = dictEnd - window.base (window-relative).
        let dict_offset_i64 = i64::try_from(dict_offset).map_err(|_| Error::InvalidBlock)?;
        state.loaded_dict_end =
            u32::try_from(dict_offset_i64 - state.base).map_err(|_| Error::InvalidBlock)?;
    }

    let mut stores = Vec::with_capacity(jobs.len());
    // Mirror ZSTD_ldm_getMaxNbSeq (C): capacity = targetSectionSize / minMatchLength.
    let capacity = job_size / ldm_params.min_match_length as usize;
    for (i, &(job_offset, job_len)) in jobs.iter().enumerate() {
        let start = dict_offset + job_offset;
        let end = start + job_len;
        // First update: marker case (or the dict-then-chunk segment boundary when
        // a dictionary is present) — emulate C's src != nextSrc pointer inequality.
        window_update(
            &mut state,
            i64::try_from(start).map_err(|_| Error::InvalidBlock)?,
            job_len,
            false,
            i == 0,
        );
        let mut store = crate::compress::ldm::RawSeqStore::new(capacity.max(1));
        generate_sequences(&mut state, &mut store, &ldm_params, frame, start, end)?;
        stores.push(store);
    }
    Ok(stores)
}
