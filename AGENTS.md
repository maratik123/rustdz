# rustdz

Pure-Rust port of the C reference implementation of zstd (in `zstd-rs/zstd-safe/zstd-sys/zstd`). API-compatible in spirit with `zstd-rs` (the `zstd` crate).

**Faithful port rule:** preserve the visible behavior of the C reference (parameter values, strategy decisions, resulting frames), not its literal code. Pure Rust may remove branches types make impossible (e.g. clamping values an enum guarantees valid) and dead code.

**Authoritative source:** the C reference implementation. RFC 8878 is reference/documentation only; if the C implementation and the RFC disagree, follow the C implementation and record the divergence in `docs/rfc-amendments.md` (or create it).


## Layout

- `src/` — the library itself (`rustdz`, crate name `rustdz`, edition 2024, rust-version 1.100).
- `zstd-rs/` — reference implementation (gitignored, NOT part of the library, read-only: do not modify or depend on it). Contains the `zstd` crate (`zstd-rs/src`) and `zstd-safe`/`zstd-sys` (including the C reference in `zstd-rs/zstd-safe/zstd-sys/zstd`).
- `docs/` — project documentation: `README.md` (index), `plan.md` (goals, structure, status), `conventions.md` (lints, product-code rules, verification) and `roadmap.md` (phased plan).
- `Cargo.toml` must be self-contained; do not depend on or reference `zstd-rs/`.

## Tracked files

`AGENTS.md` and `docs/` are tracked by git. `.gitignore` covers `zstd-rs/`, `target/` and `Cargo.lock`.

## Goal (DoD)

1. Every test that passes via the zstd-rs API must pass via rustdz — port the tests from `zstd-rs/tests` and `zstd-rs/src` (unit tests), not copy them.
2. Every Zstandard test must pass in rustdz — port the official Zstandard test vectors (see `docs/roadmap.md`, Phase 5).

Work TDD: write/port the failing test first, then implement.

Test fixtures must live in `tests/data/` (tracked by git), never in gitignored `target/` — a fixture under `target/` disappears on `cargo clean` and breaks tests in a fresh checkout. Scratch/probe artefacts in `target/` are fine for investigation, but any fixture a test reads must be a committed file under `tests/data/` (with its generator script there).

## Commands

- Build/check: `cargo check` / `cargo test` (from repo root)
- Run a single test: `cargo test <name>`
- Reference tests (read-only, do not edit): `cd zstd-rs && cargo test` (requires building the C lib via zstd-sys; heavy)
- Full verification: `./checks.sh`
- Coverage report (HTML + machine-readable JSON): `./coverage.sh` — produces `target/llvm-cov/html`, `target/llvm-cov/coverage.json` (region-level JSON for agents: find uncovered code/functions, plan tests for a function, audit defensive/unreachable conditions) and `target/llvm-cov/lcov.info` (lcov for external tools).
  Do NOT load `coverage.json` (~14 MB, 21k functions) into context; query it with a script (jq/python), e.g. filter by filename (`data[].files[].filename`) or function name (`data[].functions[].name`, region data at `functions[].regions` with `segments` per file).
- Shell files: run `shellcheck` (e.g. `shellcheck checks.sh`)
- CI workflow files: run `actionlint`

## Conventions

- Keep the public API close to zstd-rs; do not invent new names.
- The library is not published on crates.io/docs.rs yet — it has no consumers, so the internal API is not stabilized. Breaking changes are allowed; do not add compat shims.
- No C/FFI in rustdz itself — pure Rust only.
- zstd-rs is a read-only reference for API shape and behavior; port its tests rather than copying code.
- `unsafe` is forbidden (`forbid(unsafe_code)`); no exceptions.
- No `unwrap`/`expect`/`panic!`/`assert!`/`debug_assert!` in product code — use `Result`/`?`, `Option`, explicit errors. Public errors are the crate's own `Error` enum (`rustdz::Error`) — returned from every public function except `std::io::Read`/`std::io::Write` trait methods (those keep `io::Error`). Public functions returning a closure callback signature take `Result<T, Error>`. `From<Error> for io::Error` exists at the trait boundary (see `src/error.rs`); `From<io::Error> for Error` exists for io-taking functions.
- `unreachable!(...)` is allowed only with a reason string explaining why the case cannot occur.
- `todo!(...)` is allowed only with a reason string referencing the `docs/` file of the pending fix (e.g. `todo!("docs/x.y-problem.md — pending fix")`).
- Exception: the zstd-rs compatibility layer (1.3) may contain panic-versions when the original library panics (e.g. `EncoderDictionary::new`/`copy`). Document with a `# Panics` section; use `#[allow(clippy::panic, clippy::expect_used)]` with a reason comment.
- Dev-deps (e.g. `proptest`, `criterion`, `rand`) are allowed.
- Dependency versions follow semver-minimized rules: `0.x.y` is written as `0.x` (e.g. `env_logger = "0.11"`), and `x.y.z` is written as `x` (e.g. `serde = { version = "1", ... }`). The package's own `version` and `rust-version` are exempt.
- `LazyLock` deref is not free (atomic load + branch); hoist it into a local `&T` before a hot loop rather than dereferencing inside it.
- Public API: only the entry points consumers actually call plus the types (recursively, including fields) they return. Everything else is private. No `pub` on helpers, fields, or modules that consumers don't need.
- Comments: keep only why-comments that the code can't express; never re-state the code; minimize them.
- Paths to embedded data: build with `include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/..."))`, not relative literals.
- Detailed lints and product-code rules: `docs/conventions.md`.
- Known pitfall: an `E0282`/`E0283` inference failure on `assert_eq!(x, [])` (or `assert_ne!(x, [])`) in test code — e.g. "multiple `impl`s satisfying `u8: PartialEq<_>`" — is a symptom of broken internal visibility due to other compilation problems, NOT a `serde_json` inference problem. Do NOT rewrite the assertion into `is_empty()` or downgrade `serde_json` to "fix" `assert_eq!(x, [])` stays as-is. Just fix other compilation problems and `E0282`/`E0283` goes away.
## CI

`checks.sh` is the local CI-like verification. When CI workflow files change, run `actionlint`; when shell files change, run `shellcheck`.

## Subagents

Subagents (any kind) are always launched sequentially, never in parallel. Each subagent commits its own work at the end of its task.

When acting as the orchestrator (launching stages to subagents):
- Do NOT silently drop gaps from a subagent's report. Every disclosed or discovered gap (missing port, suppressed lint, stale test, unverified claim) must be either (a) explicitly escalated to the relevant subagent as a follow-up acceptance item, or (b) tracked in the docs/plan and surfaced to the owner — never ignored by the orchestrator.
- Do NOT edit files a running subagent is actively editing; escalate via the subagent's session instead.
- Report the escalation set honestly: what you found, what was sent, what remains open.

If a subagent needs to check how the C implementation behaves (e.g. println-debug), it may copy `zstd-rs/zstd-safe/zstd-sys/zstd` into `target/` and build it there. `target/` is gitignored; do not modify the `zstd-rs/` copy itself.

## Git workflow

Commit yourself as you work — do not wait for owner permission to commit. Commit after each logically completed change (file/plan step). Never push without explicit owner permission; pushing is the action that requires owner approval.

## Planning docs

- `docs/README.md` — index of the development plan; read it before starting work and pick a subtask, without touching other phases.
- After completing a subtask: mark its `[x]` checkbox in the parent doc (e.g. `docs/1.5-...md`) and set `Статус: done` in the subtask doc (e.g. `docs/1.5.2-...md`).
- When a top-level task is created, add it to `docs/README.md` (e.g. 6.3); subtasks (e.g. 6.3.1) are not added. Do not check the parent task's checkbox (e.g. 1.5) until all its subtasks are done; mark the top-level task done in `docs/README.md` only when the whole task/phase is closed.

## Final plan format (for handoff to Build)

- Plan should specify exact files, structures and signatures for each step.

## Verification

After making changes, run `./checks.sh`. Exception: commits touching only non-code parts (`docs/**`, `AGENTS.md`, `.gitignore`, and similar) do not require `./checks.sh` — verify the diff only. Do not commit unrelated files.
