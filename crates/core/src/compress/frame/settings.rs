// Parameter resolution and header settings for frame encoding.

use crate::cancel::CancelCheck;
use crate::dict::state::{DictState, dict_prefix};
use crate::error::Error;
use crate::format::header::FrameHeader;
use crate::format::header::write::write_header;
use crate::format::magic::MAGIC;
use crate::parameters::Strategy;
use std::num::NonZeroU8;
use std::num::NonZeroU32;

use super::core::{FrameCoreInput, encode_frame_with_settings};
use crate::compress::block::{DEFAULT_MAX_BLOCK_SIZE, max_block_size};
use crate::compress::params::{
    adjust_cparams, attach_dict_cutoff, attach_main_params_for_level, cdict_params_for_level,
    clamp_params, params_for_level_and_size, resolve_row_match_finder,
};

/// Additional frame-level options beyond level/checksum/window.
#[derive(Debug, Clone)]
pub struct FrameSettings<'a> {
    /// Emit the 4-byte magic bytes at the start of the frame. `None` (default)
    /// means magic bytes are present.
    pub(crate) magicbytes: bool,
    /// Store the content size in the header (None = unknown).
    pub(crate) content_size: Option<u64>,
    /// Dictionary state for this frame.
    pub(crate) dictionary: Option<DictState<'a>>,
    /// Explicit dictionary ID to emit in the header. This override exists only
    /// for the sync-parallel flush path: its dispatch closures are `'static`
    /// and cannot borrow the dictionary, so the dict id is injected here.
    /// Bulk and async callers pass `None` and have the id read from the
    /// prepared dictionary inside `dict_id_for`.
    pub(crate) dict_id: Option<NonZeroU32>,
    /// Raw `maxBlockSize` config value; 0 selects the C reference default
    /// (`ZSTD_resolveMaxBlockSize`).
    pub(crate) block_size_max: usize,
    /// Store the dictionary ID in the header (default true).
    pub(crate) include_dictid: bool,
    /// Explicit override for long-distance matching (`None` = internal default).
    pub(crate) enable_ldm: Option<bool>,
    /// Target raw size per cblock (`None`/`Some(0)` = no constraint; otherwise
    /// each block's raw size is capped at this budget).
    pub(crate) target_cblock_size: Option<NonZeroU32>,
    /// Explicit strategy override (`None` = level heuristic).
    pub(crate) strategy: Option<Strategy>,
    /// Explicit hash-log override (`None` = level heuristic).
    pub(crate) hash_log: Option<NonZeroU8>,
    /// Explicit chain-log override (`None` = level heuristic).
    pub(crate) chain_log: Option<NonZeroU8>,
    /// Explicit search-log override (`None` = level heuristic).
    pub(crate) search_log: Option<NonZeroU8>,
    /// Explicit minimum-match override (`None` = level heuristic).
    pub(crate) min_match: Option<crate::compress::params::MinMatch>,
    /// Explicit target-length override (`None` = level heuristic).
    pub(crate) target_length: Option<u32>,
    /// Explicit LDM hash-log override (`None` = derived from `CParams`).
    pub(crate) ldm_hash_log: Option<NonZeroU8>,
    /// Explicit LDM bucket-size-log override (`None` = derived from `CParams`).
    pub(crate) ldm_bucket_size_log: Option<NonZeroU8>,
    /// Explicit LDM minimum-match override (`None` = derived from `CParams`).
    pub(crate) ldm_min_match: Option<u32>,
    /// Explicit LDM hash-rate-log override (`None` = derived from `CParams`).
    pub(crate) ldm_hash_rate_log: Option<NonZeroU8>,
}

impl Default for FrameSettings<'_> {
    fn default() -> Self {
        Self {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes: true,
            content_size: None,
            dictionary: None,
            dict_id: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            strategy: None,
            hash_log: None,
            chain_log: None,
            search_log: None,
            min_match: None,
            target_length: None,
            ldm_hash_log: None,
            ldm_bucket_size_log: None,
            ldm_min_match: None,
            ldm_hash_rate_log: None,
        }
    }
}

impl FrameSettings<'_> {
    pub(crate) const fn overrides(&self) -> crate::compress::params::ParamOverrides {
        let Self {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
            ..
        } = *self;
        crate::compress::params::ParamOverrides {
            hash_log,
            chain_log,
            search_log,
            min_match,
            target_length,
            ldm_hash_log,
            ldm_bucket_size_log,
            ldm_min_match,
            ldm_hash_rate_log,
        }
    }
}

/// `header_magicbytes`: the effective emit-magic flag (`false` => no magic bytes).
pub(crate) const fn header_magicbytes(settings: &FrameSettings<'_>) -> bool {
    settings.magicbytes
}

/// Reference-window prefix for match-finding: raw dictionary bytes are inserted
/// verbatim (no magic framing); a prepared full dictionary exposes only its
/// content (after the entropy header).
/// Dictionary content size (raw prefix length) as used for parameter
/// derivation: a raw dictionary counts verbatim; a prepared full dictionary
/// counts only its content bytes.
pub(crate) fn dict_content_size(settings: &FrameSettings<'_>) -> u64 {
    match &settings.dictionary {
        Some(d) => dict_prefix(d).len() as u64,
        None => 0,
    }
}

/// dictId for the frame header: only full dictionaries (magic-carrying) emit
/// one. Raw dictionaries carry no dictId (C raw-dictionary framing).
const fn dict_id_for(settings: &FrameSettings<'_>) -> Option<NonZeroU32> {
    if !settings.include_dictid {
        return None;
    }
    if let Some(id) = settings.dict_id {
        return Some(id);
    }
    match &settings.dictionary {
        Some(DictState::Prepared(d)) if d.full_magic() => NonZeroU32::new(d.dict_id()),
        Some(DictState::DecoderPrepared(d)) if d.full_magic() => NonZeroU32::new(d.dict_id()),
        _ => None,
    }
}

/// Encodes `data` as a zstd frame with an explicit window-log override
/// (as set via `ZSTD_c_windowLog` in the C reference; 0 = C default).
pub(crate) fn encode_frame_with_window(
    data: &[u8],
    with_checksum: bool,
    level: i32,
    window_log: Option<NonZeroU8>,
    magicbytes: bool,
    cancel: impl CancelCheck,
) -> Result<Vec<u8>, Error> {
    encode_frame_with_settings(
        data,
        with_checksum,
        level,
        window_log,
        &FrameSettings {
            block_size_max: DEFAULT_MAX_BLOCK_SIZE,
            magicbytes,
            content_size: Some(data.len() as u64),
            dictionary: None,
            include_dictid: true,
            enable_ldm: None,
            target_cblock_size: None,
            dict_id: None,
            strategy: None,
            ..Default::default()
        },
        cancel,
    )
}

/// Number of bytes `write_header` emits for `header` (used for fhSize bookkeeping).
fn header_buf_len(header: &FrameHeader) -> Result<usize, Error> {
    let mut tmp = Vec::new();
    write_header(header, &mut tmp)?;
    Ok(tmp.len())
}

/// Resolved frame staging: header bits, the window/prefix bookkeeping and
/// the sizing knobs derived from the input, ready for worker dispatch.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the bool flags mirror distinct C matchState/dict decisions (attach, copy, row matchfinder, LDM fill)"
)]
pub(crate) struct ResolvedFrame {
    pub(crate) header: FrameHeader,
    pub(crate) fh_size: usize,
    pub(crate) params: crate::compress::params::CParams,
    pub(crate) prefix_len: usize,
    pub(crate) block_size_max: usize,
    pub(crate) target: Option<usize>,
    /// Prefix+data window contents (empty when no dictionary prefix).
    pub(crate) full: Vec<u8>,
    /// `AttachDict` path (C `ZSTD_resetCCtx_byAttachingCDict`): main finder
    /// searches only the input and a separate `CDict` finder searches the dict.
    pub(crate) attach_dict: bool,
    /// `CDict` parameters used for the separate dict finder, when attaching.
    pub(crate) dict_params: Option<crate::compress::params::CParams>,
    /// `CDict` copied into the `CCtx` (`ZSTD_resetCCtx_byCopyingCDict`):
    /// the row matchfinder then seeds the prefix with `hashSalt = 0`
    /// (the `CDict` salt) instead of the advanced `CCtx` salt.
    pub(crate) dict_copy: bool,
    /// Row matchfinder decision taken from the `CDict` parameters (attach/
    /// copy): C overrides `useRowMatchFinder` with the `CDict`'s, whose
    /// window log is shrunk for the small-source assumption, so a 4096-byte
    /// dict always uses the chain matchfinder even at W17. `false` when
    /// no `CDict` path is taken (dispatch falls back to the main params).
    pub(crate) dict_row_matchfinder: bool,
    /// Fill the LDM hash table with the dictionary prefix in `seed_prefix`:
    /// only for MT overlap prefixes (`dict_size == 0`, the `insertDictionary`
    /// path with `ls != NULL`). Real dictionaries (Raw or Prepared) go
    /// through a `CDict` attach/copy, whose `resetCCtx_internal` leaves the
    /// LDM state empty (`loadedDictEnd = 0`), so they never fill it.
    pub(crate) fill_ldm_dict: bool,
}

/// `CDict` parameters for a copy (`ZSTD_resetCCtx_byCopyingCDict`): the
/// `CDict` window log is replaced by the main context's window log.
fn copy_cdict_params(
    params: crate::compress::params::CParams,
    level: i32,
    dict_size: u64,
    window_log: Option<NonZeroU8>,
    settings: &FrameSettings<'_>,
    overrides: crate::compress::params::ParamOverrides,
    is_raw: bool,
) -> Result<crate::compress::params::CParams, Error> {
    let mut cdict = cdict_params_for_level(
        level,
        dict_size,
        window_log,
        settings.strategy,
        overrides,
        is_raw,
    )?;
    cdict.window_log = params.window_log;
    Ok(cdict)
}

/// Greedy/Lazy/Lazy2 with a `CDict` (Raw `loadDictionary` builds one
/// internally, Prepared `refCDict`): attach at or below the 32 KiB cutoff
/// (separate `dictMatchState` tables), copy above it
/// (`ZSTD_resetCCtx_usingCDict`: the `CDict` gate passes for
/// `compressionLevel == 0` `CDicts`, so copy is unconditional here). The
/// row/chain decision follows the `CDict` parameters, not the main ones:
/// the `CDict` window log is shrunk for the small-source assumption, so a
/// 4096-byte dict uses the chain matchfinder.
struct RowDictInput<'a> {
    params: crate::compress::params::CParams,
    data_len: usize,
    level: i32,
    dict_size: u64,
    window_log: Option<NonZeroU8>,
    settings: &'a FrameSettings<'a>,
    overrides: crate::compress::params::ParamOverrides,
    is_raw: bool,
}

fn row_dict_params(
    input: &RowDictInput<'_>,
) -> Result<
    (
        crate::compress::params::CParams,
        bool,
        Option<crate::compress::params::CParams>,
        bool,
        bool,
    ),
    Error,
> {
    let dict_params = cdict_params_for_level(
        input.level,
        input.dict_size,
        input.window_log,
        input.settings.strategy,
        input.overrides,
        input.is_raw,
    )?;
    let dict_row_matchfinder = resolve_row_match_finder(
        None,
        input.params.strategy,
        u32::from(dict_params.window_log.get()),
    );
    if input.data_len as u64 <= attach_dict_cutoff(input.params.strategy) {
        let main = attach_main_params_for_level(
            input.level,
            input.data_len as u64,
            input.dict_size,
            input.window_log,
            input.settings.strategy,
            input.overrides,
            input.is_raw,
        )?;
        return Ok((main, true, Some(dict_params), false, dict_row_matchfinder));
    }
    let mut cdict = dict_params;
    cdict.window_log = input.params.window_log;
    Ok((cdict, false, None, true, dict_row_matchfinder))
}

/// Dictionary parameters: attachDict for opt/DFast small inputs (C
/// `ZSTD_resetCCtx_byAttachingCDict`), copy for large `BtOpt` inputs
/// (C `ZSTD_resetCCtx_byCopyingCDict`), otherwise the main params.
fn resolve_dict_params(
    params: crate::compress::params::CParams,
    data_len: usize,
    level: i32,
    dict_size: u64,
    window_log: Option<NonZeroU8>,
    settings: &FrameSettings<'_>,
) -> Result<
    (
        crate::compress::params::CParams,
        bool,
        Option<crate::compress::params::CParams>,
        bool,
        bool,
    ),
    Error,
> {
    let overrides = settings.overrides();
    let has_cdict = matches!(
        settings.dictionary,
        Some(DictState::Raw(_) | DictState::Prepared(_))
    );
    // MT overlap prefixes are passed as a Raw dictionary with `dict_size = 0`
    // (noAttachDict mode); only a real Raw dictionary uses the two-stage
    // `createCDict_advanced2` adjust.
    let is_raw = matches!(settings.dictionary, Some(DictState::Raw(_))) && dict_size > 0;
    if has_cdict
        && matches!(
            params.strategy,
            Strategy::BtOpt | Strategy::BtUltra | Strategy::BtUltra2 | Strategy::DFast
        )
        && data_len as u64 <= attach_dict_cutoff(params.strategy)
    {
        let dict_params = cdict_params_for_level(
            level,
            dict_size,
            window_log,
            settings.strategy,
            overrides,
            is_raw,
        )?;
        let main = attach_main_params_for_level(
            level,
            data_len as u64,
            dict_size,
            window_log,
            settings.strategy,
            overrides,
            is_raw,
        )?;
        return Ok((main, true, Some(dict_params), false, false));
    }
    if params.strategy == Strategy::BtOpt && has_cdict && data_len as u64 > 32 * 1024 {
        let cdict = copy_cdict_params(
            params, level, dict_size, window_log, settings, overrides, is_raw,
        )?;
        return Ok((cdict, false, None, false, false));
    }
    // Real dictionaries only: MT jobs use `dict_size == 0` (noAttachDict
    // mode) and keep the main params, as before.
    if matches!(params.strategy, Strategy::BtUltra | Strategy::BtUltra2)
        && has_cdict
        && dict_size > 0
        && data_len as u64 > attach_dict_cutoff(params.strategy)
    {
        let cdict = copy_cdict_params(
            params, level, dict_size, window_log, settings, overrides, is_raw,
        )?;
        return Ok((cdict, false, None, false, false));
    }
    // Greedy/Lazy/Lazy2 with a `CDict` (see `row_dict_params`).
    if has_cdict
        && dict_size > 0
        && matches!(
            params.strategy,
            Strategy::Greedy | Strategy::Lazy | Strategy::Lazy2
        )
    {
        return row_dict_params(&RowDictInput {
            params,
            data_len,
            level,
            dict_size,
            window_log,
            settings,
            overrides,
            is_raw,
        });
    }
    // `DFast` above the attach cutoff but inside the CDict range
    // (`ZSTD_compressBegin_internal`: pledged < 128 KiB or < dict*6):
    // C copies the CDict into the CCtx (`ZSTD_resetCCtx_byCopyingCDict`),
    // so the matchfinder uses CDict hash/chain/min-match, with the
    // window restored from the pre-copy parameters.
    if params.strategy == Strategy::DFast
        && has_cdict
        && data_len as u64 > attach_dict_cutoff(params.strategy)
        && ((data_len as u64) < 128 * 1024 || (data_len as u64) < dict_size.saturating_mul(6))
    {
        let cdict = copy_cdict_params(
            params, level, dict_size, window_log, settings, overrides, is_raw,
        )?;
        return Ok((cdict, false, None, false, false));
    }
    Ok((params, false, None, false, false))
}

/// Inputs for [`resolve_header_init`]: the C `ZSTD_getCParamsFromCCtxParams`
/// input set (`level`, `window_log`, `settings`, `dict_size`, `effective_size`,
/// header content/single-check sizes, `job_first`, `checksum`).
pub(crate) struct ResolveHeaderInitInput<'a> {
    pub(crate) level: i32,
    pub(crate) window_log: Option<NonZeroU8>,
    pub(crate) settings: &'a FrameSettings<'a>,
    pub(crate) dict_size: u64,
    pub(crate) effective_size: u64,
    pub(crate) header_content_size: Option<u64>,
    pub(crate) single_check_size: Option<u64>,
    pub(crate) job_first: bool,
    pub(crate) with_checksum: bool,
}

impl<'a> ResolveHeaderInitInput<'a> {
    /// First-chunk init from a pledged/hint `effective_size`: the incremental
    /// and MT compressors both pass `job_first = true` and derive `dict_size`
    /// from `settings`.
    pub(crate) fn from_pledged(
        level: i32,
        window_log: Option<NonZeroU8>,
        settings: &'a FrameSettings<'a>,
        effective_size: u64,
        header_content_size: Option<u64>,
        single_check_size: Option<u64>,
        with_checksum: bool,
    ) -> Self {
        Self {
            level,
            window_log,
            settings,
            dict_size: dict_content_size(settings),
            effective_size,
            header_content_size,
            single_check_size,
            job_first: true,
            with_checksum,
        }
    }
}

/// Determination stage: derives params, header and fhSize from an effective
/// size (pledged, or `srcSizeHint` when pledged is unknown; `0` = UNKNOWN),
/// without any data. The whole-frame `resolve_header` wrapper passes
/// `data.len()`; the incremental compressor passes the pledged/hint size.
pub(crate) fn resolve_header_init(
    input: &ResolveHeaderInitInput<'_>,
) -> Result<ResolvedFrame, Error> {
    let mut params = params_for_level_and_size(
        input.level,
        input.effective_size,
        input.window_log,
        None,
        input.dict_size,
        input.settings.overrides(),
    )?;
    if let Some(strategy) = input.settings.strategy {
        params.strategy = strategy;
        // Re-derive the strategy-dependent knobs (cycle_log, hash_log, search_log
        // clamp) for the overridden strategy so they match the C reference, whose
        // ZSTD_c_strategy is applied before ZSTD_adjustCParams.
        let r_size = if input.effective_size == 0 {
            u64::MAX
        } else {
            input.effective_size
        };
        params = adjust_cparams(clamp_params(params), r_size, input.dict_size);
    }
    let effective_len = usize::try_from(input.effective_size).unwrap_or(usize::MAX);
    let (params, attach_dict, dict_params, dict_copy, dict_row_matchfinder) = resolve_dict_params(
        params,
        effective_len,
        input.level,
        input.dict_size,
        input.window_log,
        input.settings,
    )?;
    let prefix_len = match &input.settings.dictionary {
        Some(d) => dict_prefix(d).len(),
        None => 0,
    };
    let config_max = if input.settings.block_size_max == 0 {
        DEFAULT_MAX_BLOCK_SIZE
    } else {
        input.settings.block_size_max
    };
    let block_size_max = max_block_size(&params, config_max);
    let window_size = 1u64 << params.window_log.get();

    // C reference: single-segment frames always encode the content size; the
    // content size doubles as the window size.
    let single_segment = match input.single_check_size {
        Some(cs) => window_size >= cs,
        None => false,
    };
    let header = FrameHeader {
        window_size: match input.single_check_size {
            Some(cs) if single_segment => cs,
            _ => window_size,
        },
        single_segment,
        checksum: input.with_checksum,
        content_size: if single_segment {
            input.single_check_size
        } else {
            input.header_content_size
        },
        dict_id: dict_id_for(input.settings),
    };
    // fhSize: the frame header bytes emitted on the first chunk call of the
    // job (tracked for savings bookkeeping; assembly happens outside).
    let fh_size = if input.job_first {
        (if header_magicbytes(input.settings) {
            MAGIC.len()
        } else {
            0
        }) + header_buf_len(&header)?
    } else {
        0
    };
    let target = input.settings.target_cblock_size.map(|t| t.get() as usize);
    Ok(ResolvedFrame {
        header,
        fh_size,
        params,
        prefix_len,
        block_size_max,
        target,
        full: Vec::new(),
        attach_dict,
        dict_params,
        dict_copy,
        dict_row_matchfinder,
        fill_ldm_dict: matches!(input.settings.dictionary, Some(DictState::Raw(_)))
            && input.dict_size == 0,
    })
}

/// Determination stage for a whole-frame input: `resolve_header_init` from
/// `data.len()`, then build the prefix+data window.
pub(crate) fn resolve_header<C: CancelCheck>(
    input: &FrameCoreInput<'_, C>,
) -> Result<ResolvedFrame, Error> {
    let data = input.data;
    let settings = input.settings;
    let mut resolved = resolve_header_init(&ResolveHeaderInitInput {
        level: input.level,
        window_log: input.window_log,
        settings,
        dict_size: input.dict_size,
        effective_size: data.len() as u64,
        header_content_size: settings.content_size,
        single_check_size: settings.content_size.map(|_| data.len() as u64),
        job_first: input.job_first,
        with_checksum: input.with_checksum,
    })?;
    let prefix: &[u8] = match &settings.dictionary {
        Some(d) => dict_prefix(d),
        None => &[],
    };
    if !prefix.is_empty() {
        resolved.full.extend_from_slice(prefix);
        resolved.full.extend_from_slice(data);
    }
    Ok(resolved)
}
