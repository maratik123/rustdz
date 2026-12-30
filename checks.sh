#!/usr/bin/env bash
set -euo pipefail

export RUSTDOCFLAGS="-D warnings"

command -v cargo-nextest >/dev/null || { echo "cargo-nextest required"; exit 1; }

shellcheck checks.sh coverage.sh tests/data/scripts/*.sh

cargo fmt --all -- --check

for spec in --all-features --no-default-features; do
  cargo check --quiet --workspace --all-targets "$spec"
  cargo clippy --quiet --workspace --all-targets "$spec" -- -D warnings -W clippy::all
done

# Feature matrix: the gated nextest runs below compile each combination, so
# clippy must cover every combination (not just the two workspace specs
# above) or warnings in a single-feature build slip through.
FEATURE_COMBOS=(
  std
  async
  parallel
  "parallel rayon"
  "async parallel"
  "async parallel rayon"
)
for pkg in rustdz zstd-rs-compat; do
  for combo in "${FEATURE_COMBOS[@]}"; do
    cargo clippy --quiet -p "$pkg" --all-targets --features "$combo" -- -D warnings -W clippy::all
  done
done

cargo test --quiet --workspace --doc
# nextest runs lib+bins+tests (benches run via nextest --bench on i686
# below; doc tests stay on cargo test above -- nextest does not support
# doctests). --fail-fast preserves cargo test's
# abort-on-first-failing-binary behavior.
# Heavy tests (>5s in debug on native or i686, measured from nextest
# per-test durations) run in release instead of debug. Owner decision:
# debug overflow-check coverage for these paths is knowingly dropped.
# The release runs cover exactly the same 10 tests; `--exact` matches
# full test names, so no over-run. `partition_rle_bounded_sweep`
# (53 tests) is likewise release-only on both native and i686.

HEAVY=(
  ldm_enabled_frame_byte_exact
  compress::strategy::btopt_sequences::tests::ldm_block256_final_stretch_matches_golden_split
  ultra_dict_prepared_byte_exact
  ultra_dict_raw_byte_exact
  long_single_thread_levels
  target_cblock_size_dst_capacity_never_writes_past_capacity
  mt_split_job_size_roundtrip
  mt_roundtrips
  large_dictionary_repcodes_non_fast_levels
  compress::strategy::btopt_sequences::tests::ldm_override_controls_store
)
skip_args=(--skip partition_rle_bounded_sweep)
for name in "${HEAVY[@]}"; do skip_args+=(--skip "$name"); done

run_debug() { cargo nextest run "$@" --workspace --all-features --fail-fast -- "${skip_args[@]}"; }
run_heavy_release() { cargo nextest run --release "$@" --workspace --all-features --fail-fast -- --exact "${HEAVY[@]}"; }
run_sweep_release() { cargo nextest run --release "$@" -p rustdz --features std --fail-fast -- partition_rle_bounded_sweep; }

run_debug
run_heavy_release
run_sweep_release

export AR_i686_unknown_linux_gnu=ar CC_i686_unknown_linux_gnu="gcc -m32"
cargo clippy --quiet --target i686-unknown-linux-gnu --workspace --all-targets --all-features -- -D warnings -W clippy::all
cargo test --target i686-unknown-linux-gnu --quiet --workspace --doc
run_debug --target i686-unknown-linux-gnu
run_heavy_release --target i686-unknown-linux-gnu
cargo nextest run --target i686-unknown-linux-gnu -p rustdz --all-features --fail-fast --bench histogram --bench workspace_reuse
run_sweep_release --target i686-unknown-linux-gnu
unset AR_i686_unknown_linux_gnu CC_i686_unknown_linux_gnu

# Feature matrix: gated-only. Each combination runs only the tests
# present in that combination but absent in `--features std` (measured
# with `cargo nextest list -p rustdz --features <combo>` minus the
# `std` list: async 16, parallel 48, parallel+rayon 50,
# async+parallel 79, async+parallel+rayon 81). The delta sets below
# are the disjoint additions over the previous combination, so each
# combination is assembled by concatenation. Feature-independent tests
# are already covered by the `--workspace --all-features` nextest run
# above; `--exact` matches full test names, so no substring over-run,
# and `--skip partition_rle_bounded_sweep` is kept as a guard (the
# sweep is feature-independent and never in a gated set).
# `std` has no gated tests: compile-only check, plus the one test that
# is `cfg(not(feature = "parallel"))` and so absent from the
# all-features baseline (`encoder_retains_buffers_across_flushes`) --
# otherwise it would run nowhere.

ASYNC_ONLY=(
  stream::async_io::tests::decoder_finish_pending_then_ready
  stream::async_io::tests::decoder_poll_read_error_reader
  stream::async_io::tests::decoder_poll_read_invalid_input_error
  stream::async_io::tests::decoder_poll_read_ok_then_eof
  stream::async_io::tests::drain_pending_err_returned
  stream::async_io::tests::drain_pending_partial_write_then_pending_advances
  stream::async_io::tests::drain_pending_pending_returns_pending
  stream::async_io::tests::drain_pending_zero_bytes_is_write_zero
  stream::async_io::tests::poll_close_already_finished_returns_ready
  stream::async_io::tests::poll_close_inner_close_error_propagates
  stream::async_io::tests::poll_close_pending_then_ready_retries_inner_close
  stream::async_io::tests::poll_close_pending_via_drain_pending
  stream::async_io::tests::poll_flush_error_returned
  stream::async_io::tests::poll_write_drain_pending_error_breaks
  stream::async_io::tests::poll_write_drain_pending_pending_breaks
  stream::async_io::tests::poll_write_small_buf_accepted_without_drain
)
PARALLEL_ONLY=(
  bulk::compressor::tests::second_mt_compress_parallel_advances_pool_hash_salt
  compress::incremental::tests::nb_workers_gt_1_cancel_abandon_then_reset_reusable
  compress::incremental::tests::nb_workers_gt_1_roundtrip_not_byte_exact_vs_serial
  compress::mt::dispatch::tests::abandon_all_ok_discards_outputs_and_returns_cancelled
  compress::mt::dispatch::tests::abandon_cancel_only_joins_all_and_releases_slots
  compress::mt::dispatch::tests::abandon_empty_handles_returns_cancelled
  compress::mt::dispatch::tests::abandon_propagates_first_non_cancel_error_after_joining_rest
  compress::mt::dispatch::tests::abandon_then_ring_is_reusable
  compress::mt::dispatch::tests::compress_mt_parallel_max_block_size_4096_caps_blocks
  compress::mt::dispatch::tests::compress_mt_parallel_pre_cancelled_dispatches_nothing_then_fresh_call_succeeds
  compress::mt::stream::tests::streaming_mt_abandon_with_pending_job_discards_and_next_call_succeeds
  compress::mt::stream::tests::streaming_mt_cancelled_then_reset_reusable
  compress::mt::stream::tests::streaming_mt_job_ready_when_ring_full_not_cancelled
  compress::mt::stream::tests::streaming_mt_roundtrip_chunked
  parallel::queue::tests::capacity_is_two_times_num_threads
  parallel::queue::tests::dispatch_cancels_job_and_reports_error
  parallel::queue::tests::drop_sets_cancel_flag
  parallel::queue::tests::pooled_job_error_reported_and_released
  parallel::queue::tests::pooled_job_output_readable_via_guard_without_copy
  parallel::queue::tests::producer_acquires_free_slot_fast_path
  parallel::queue::tests::producer_waits_when_all_slots_in_use
  parallel::queue::tests::submit_runs_job_and_consumer_gets_result
  parallel::queue::tests::try_claim_free_slot_returns_none_when_full_but_not_cancelled
  parallel::queue::tests::wait_free_slot_sync_returns_none_when_cancelled
  parallel::queue::tests::wait_ready_sync_returns_error_when_cancelled
  parallel::tests::sequential_runs_in_calling_thread
  parallel::tests::sequential_runs_job_synchronously
  stream::sync_parallel::tests::dict_bytes_and_id_shares_borrowed_and_owned
  stream::sync_parallel::tests::dispatch_and_drain_cancelled_returns_none_and_leaves_slots
  stream::sync_parallel::tests::drain_ready_mid_frame_write_error_keeps_frame_and_offset
  stream::sync_parallel::tests::drain_ready_worker_failure_clears_pending_and_dispatched
  stream::sync_parallel::tests::parallel_state_drop_cancels_flag
  stream::write::tests::do_finish_parallel_already_finished_returns_ok
  stream::write::tests::do_finish_parallel_parallel_none_returns_ok_and_marks_finished
  stream::write::tests::do_finish_parallel_retry_pending_frame_failure_keeps_frame
  stream::write::tests::do_finish_parallel_retry_pending_frame_success
  stream::write::tests::encoder_multithread_second_frame_advances_mt_salt_pool
  stream::write::tests::encoder_multithread_second_small_frame_advances_mt_workspace_row_hash_salt
  stream::write::tests::flush_parallel_cancelled_dispatch_restores_buffered_chunk
  stream::write::tests::flush_parallel_mid_frame_write_error_keeps_chunk_unrestored
  stream::write::tests::flush_parallel_parallel_none_returns_ok
  stream::write::tests::flush_parallel_retry_pending_frame_failure_keeps_frame
  stream::write::tests::flush_parallel_retry_pending_frame_success
  stream::write::tests::with_writer_do_finish_without_write_produces_empty_frame
  stream::write::tests::with_writer_finish_without_write_produces_empty_frame
  stream::write::tests::with_writer_flush_without_write_produces_empty_frame
  stream::write::tests::with_writer_flush_without_write_then_write_round_trips
  stream::write::tests::with_writer_try_finish_without_write_produces_empty_frame
)
ASYNC_PARALLEL_ONLY=(
  stream::async_io::tests::drain_pending_releases_out_slot
  stream::async_io::tests::drain_ready_slots_happy_path_releases_slot
  stream::async_io::tests::drain_ready_slots_inner_error_releases_slot
  stream::async_io::tests::drain_ready_slots_pending_defers_write
  stream::async_io::tests::drain_ready_slots_pending_job_defers
  stream::async_io::tests::drain_ready_slots_poll_ready_error_releases_slot
  stream::async_io::tests::drain_ready_slots_queue_error_breaks
  stream::async_io::tests::drain_ready_slots_zero_bytes_is_write_zero
  stream::async_io::tests::finish_future_error_returned
  stream::async_io::tests::poll_close_drain_ready_error_returned
  stream::async_io::tests::poll_close_drains_ready_slots_and_dispatches_final_chunk
  stream::async_io::tests::poll_close_inner_write_error_returned
  stream::async_io::tests::poll_close_pending_when_jobs_parked
  stream::async_io::tests::poll_write_drain_ready_slots_error_breaks
  stream::async_io::tests::poll_write_pending_when_queue_full
)
RAYON_ONLY=(
  parallel::tests::rayon_executor_runs_job
  stream::sync_parallel::tests::parallel_state_drop_cancels_flag_with_rayon_executor
)
STD_ONLY=(
  stream::write::tests::encoder_retains_buffers_across_flushes
)

run_gated() {
  local features="$1"; shift
  cargo nextest run -p rustdz --features "$features" --fail-fast -- --exact "$@" --skip partition_rle_bounded_sweep
}

cargo check --quiet -p rustdz --features std --all-targets
run_gated std "${STD_ONLY[@]}"
run_gated async "${ASYNC_ONLY[@]}"
run_gated parallel "${PARALLEL_ONLY[@]}"
run_gated "parallel rayon" "${PARALLEL_ONLY[@]}" "${RAYON_ONLY[@]}"
run_gated "async parallel" "${ASYNC_ONLY[@]}" "${PARALLEL_ONLY[@]}" "${ASYNC_PARALLEL_ONLY[@]}"
run_gated "async parallel rayon" "${ASYNC_ONLY[@]}" "${PARALLEL_ONLY[@]}" "${ASYNC_PARALLEL_ONLY[@]}" "${RAYON_ONLY[@]}"

# zstd-rs-compat: `std` has no gated-only tests. `cargo nextest list`
# --features std vs --all-features (heavy tests excluded from both)
# differs only by 35 tests, all in the five feature-gated binaries
# below (async_wrappers, parallel_sync, async_parallel_stress, golden_mt,
# golden_13_2_2) -- the only tests whose content changes with features
# (no `cfg(not(feature = ...))` in this crate). So `std` is compile-only
# here; the runtime baseline is covered by the `--workspace --all-features`
# run above, and heavy tests by the native release run above. Each other
# combination runs only those five feature-gated binaries.
cargo check --quiet -p zstd-rs-compat --features std --all-targets
COMPAT_TESTS=(--test async_wrappers --test parallel_sync --test async_parallel_stress --test golden_mt --test golden_13_2_2)
for features in async parallel "parallel rayon" "async parallel" "async parallel rayon"; do
  cargo nextest run -p zstd-rs-compat --features "$features" --fail-fast "${COMPAT_TESTS[@]}"
done

cargo audit
cargo outdated
cargo machete
