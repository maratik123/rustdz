use super::*;

fn data_for(kind: u8, rng: &mut SplitMix64) -> Vec<u8> {
    match kind {
        0 => Vec::new(),
        1 => fill_text(8192),
        2 => fill_deterministic_with(rng, 100 * 1024),
        3 => fill_deterministic_with(rng, 300 * 1024),
        4 => fill_deterministic_with(rng, 1024 * 1024),
        _ => {
            // FIXTURES is a static table with known kinds.
            Vec::new()
        }
    }
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixture_parity() {
    // Mirrors tests/data/scripts/generate-goldens.sh: a single shared splitmix64
    // state advances across fixtures in FIXTURES order (deterministic
    // fixtures consume one 4 KiB block of 512 u64s each; text/empty
    // fixtures consume nothing). That is what produced the golden frames.
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut failures = Vec::new();
    for f in FIXTURES {
        let ours = encode_frame_with_window(
            &data_for(f.kind, &mut rng),
            false,
            f.level,
            NonZeroU8::new(f.window_log),
            true,
            NeverCancelled,
        );
        let golden = std::fs::read(fixture_path().join(f.name)).unwrap();
        match ours {
            Ok(bytes) if bytes == golden => {}
            Ok(bytes) => failures.push(format!(
                "{}: length mismatch (got {} golden {})",
                f.name,
                bytes.len(),
                golden.len()
            )),
            Err(e) => failures.push(format!("{}: encode failed: {e}", f.name)),
        }
    }
    assert!(
        failures.is_empty(),
        "parity failures:\n{}",
        failures.join("\n")
    );
}

#[cfg_attr(miri, ignore = "slow under miri")]
#[test]
fn fixture_decompress_parity() {
    // Same shared RNG recipe as the encode test: regenerate the input
    // bytes per fixture and decompress the golden frame; the output
    // must match byte-for-byte.
    let mut rng = SplitMix64::seed_from_u64(0x5EED);
    let mut failures = Vec::new();
    for f in FIXTURES {
        let expected = data_for(f.kind, &mut rng);
        let golden = std::fs::read(fixture_path().join(f.name)).unwrap();
        match crate::bulk::decompress(&golden, expected.len()) {
            Ok(bytes) if bytes == expected => {}
            Ok(bytes) => failures.push(format!(
                "{}: length mismatch (got {} expected {})",
                f.name,
                bytes.len(),
                expected.len()
            )),
            Err(e) => failures.push(format!("{}: decompress failed: {e}", f.name)),
        }
    }
    assert!(
        failures.is_empty(),
        "parity decompress failures:\n{}",
        failures.join("\n")
    );
}
