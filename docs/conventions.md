# Conventions: rustdz

Detailed rules for the project. See `docs/plan.md` for goals and structure.

## Faithful port

"Faithful port" of the C reference implementation means **preserving the visible behavior** of the C code (parameter values, table, strategy decisions, resulting frames) — not reproducing the C code literally. Pure Rust is allowed to eliminate branches that types make impossible, and to drop clamping of values a type guarantees valid (e.g. clamping a strategy enum that holds only 1..=9 variants). Port the C behavior, not C's weak typing.

## Product code

- Public API: only the entry points consumers actually call plus the types (recursively, including fields) they return. Everything else is private; no `pub` on helpers, fields, or modules consumers don't need.
- Comments: keep only why-comments that the code can't express; never re-state the code; minimize them.
- Paths to embedded data: build with `include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/..."))`, not relative literals.
- Dependency versions follow semver-minimized rules: `0.x.y` → `0.x`, `x.y.z` → `x`; package's own `version` and `rust-version` are exempt.
- `LazyLock` deref is not free; hoist it into a local `&T` before a hot loop.
- Prefer ecosystem crates over hand-rolled code (e.g. `xxhash-rust` for XXH32, not a handwritten implementation).
- Prefer pattern-matching over `.get(...)`/`.len()` + indexing on slices (e.g. `match bytes { &[b0, b1, ..] => ..., _ => Err(err()) }`).
- Prefer slice offset via `bytes = &bytes[n..]` over incrementing a `pos` index.
- Use range bounds for range checks: `!(a..=b).contains(&x)` instead of `x < a || x > b`.

- `unsafe` is forbidden (`forbid(unsafe_code)`), no exceptions.
- No `unwrap`/`expect`/`panic!`/`assert!`/`debug_assert!` in product code — use `Result`/`?`, `Option`, explicit errors. Format-module functions return the public `Error` enum; `std::io::Error` is used only at the `std::io::Read`/`std::io::Write` trait boundary (which must return `io::Error`).
- `unreachable!(...)` is allowed only with a reason string explaining why the case cannot occur.
- `todo!(...)` is allowed only with a reason string referencing the `docs/` file of the pending fix (e.g. `todo!("docs/3.1.8.7-bt-opt.md — pending fix")`).
- Exception: the zstd-rs compatibility layer (1.3) may contain panic-versions when the original library panics. They must be documented with a `# Panics` section, use `#[allow(clippy::panic, clippy::expect_used)]` with a reason comment, and must not be used in non-compat code. Exception to the exception: the dictionary constructors `EncoderDictionary::copy`/`new` and `DecoderDictionary::copy`/`new` were deliberately removed — only the `Result`-returning `try_copy`/`try_new` remain (`src/dict/mod.rs:216, 297, 240, 320`); the zstd-rs panic versions are not ported.
- No C/FFI — pure Rust only.

## Lints (workspace.lints in Cargo.toml)

- `rust`: `unsafe_code = "forbid"`, `unreachable_pub = "deny"`, `trivial_casts = "warn"`,
  `trivial_numeric_casts = "warn"`, `raw_borrows_via_references = "warn"`,
  `unused_qualifications = "warn"`, `missing_docs = "warn"`.
- `rustdoc`: `broken_intra_doc_links = "deny"`, `private_intra_doc_links = "deny"`.
- `clippy`: `pedantic = warn`, `nursery = warn`, `allow_attributes = warn`,
  `allow_attributes_without_reason = warn`, `todo = allow` (documented todo!() with docs/ reference), `inline_modules = warn`,
  `unnecessary_rest_pattern = warn`, `unimplemented = warn`, `missing_errors_doc = warn`,
  `missing_panics_doc = warn`, `must_use_candidate = warn`, `module_name_repetitions = allow`,
  `cast_precision_loss = warn`, `option_option = warn`, `items_after_statements = warn`,
  `single_match_else = allow`, `unwrap_used = deny`, `expect_used = deny`, `len_zero = deny`,
  `panic = deny`, `dbg_macro = deny`, `large_stack_frames = deny`,
  `large_stack_arrays = deny`, `return_self_not_must_use = allow`,
  `missing_const_for_fn = deny`, `option_if_let_else = allow`,
  `significant_drop_tightening = allow`, `redundant_pub_crate = allow`.
- `cargo`: `pedantic = warn`, `non_kebab_case_bins = warn`, `non_kebab_case_features = warn`.

## clippy.toml

- `stack-size-threshold = 512000`, `array-size-threshold = 16384`, `future-size-threshold = 16384`
  (legitimate zstd buffers).
- `allow-unwrap-in-tests = true`, `allow-expect-in-tests = true`, `allow-print-in-tests = true`,
  `allow-dbg-in-tests = true`.

## Verification

- `./checks.sh`: `cargo check`, `cargo fmt --check`, `cargo clippy -D warnings`,
  `cargo test` (+ doc tests).
- After making changes, run `./checks.sh` and commit.

## Module organization

Modules are organized as directories with `mod.rs` when they have submodules:

```
src/module1/mod.rs
src/module1/submodule1.rs
src/module2.rs
```

not as `src/module1.rs` next to `src/module1/submodule1.rs`. Module names are not tied to a single file name; docs and roadmap reference modules, not files.

## Testing

- When checking that a collection (Vec/slice/String) is empty, use `assert_eq!(collection, [])` — not `assert_eq!(collection.len(), 0)` and not `assert!(collection.is_empty())` (clippy's `assert_is_empty` lint rejects it).
- When asserting an error, use `assert_matches!(result, Err(e) if matches!(e, Error::<Variant>) && e.to_string() == "<message>")` — not `assert!(result.is_err())`. Check both the variant and the message. (At the `std::io::Read`/`std::io::Write` trait boundary, assert `e.kind() == io::ErrorKind::<Kind>` and the message — that is the only place `kind()` assertions are allowed.)
