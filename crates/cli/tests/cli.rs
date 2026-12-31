//! Smoke tests invoking the built `rustdz` binary.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_const_for_fn,
    clippy::panic,
    reason = "integration test crates use unwrap/expect and non-const test helpers"
)]
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rustdz"))
}

fn run(args: &[&str], stdin: Option<&[u8]>) -> Output {
    let mut command = Command::new(bin());
    command.args(args);
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    if stdin.is_some() {
        command.stdin(std::process::Stdio::piped());
    }
    let mut child = command.spawn().expect("spawn rustdz");
    if let Some(data) = stdin
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data);
    }
    child.wait_with_output().expect("wait for rustdz")
}

fn roundtrip(args: &[&str], data: &[u8]) -> Vec<u8> {
    let compressed = run(args, Some(data));
    assert!(
        compressed.status.success(),
        "compress failed: {:?}",
        compressed.status
    );
    let decompressed = run(&["-d", "-c"], Some(&compressed.stdout));
    assert!(
        decompressed.status.success(),
        "decompress failed: {:?}",
        decompressed.status
    );
    decompressed.stdout
}

fn unique_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rustdz-cli-test-{}-{}", name, std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn stdin_stdout_roundtrip() {
    let data = b"hello world hello world hello world\n";
    assert_eq!(roundtrip(&["-c"], data), data.to_vec());
}

#[test]
fn file_output_roundtrip_keeps_input() {
    let dir = unique_dir("file-output");
    let input = dir.join("input.txt");
    let output = dir.join("output.zst");
    std::fs::write(&input, b"file content repeated\n").expect("write input");
    let result = run(
        &[
            "-k",
            "-o",
            output.to_str().expect("path"),
            input.to_str().expect("path"),
        ],
        None,
    );
    assert!(result.status.success(), "compress file failed");
    assert!(input.exists(), "input must be kept");
    let recovered = dir.join("recovered.txt");
    let result = run(
        &[
            "-d",
            "-o",
            recovered.to_str().expect("path"),
            output.to_str().expect("path"),
        ],
        None,
    );
    assert!(result.status.success(), "decompress file failed");
    assert_eq!(
        std::fs::read(&recovered).expect("read recovered"),
        b"file content repeated\n".to_vec()
    );
}

#[test]
fn test_integrity_ok() {
    let compressed = run(&["-c"], Some(b"test integrity\n"));
    assert!(compressed.status.success());
    let result = run(&["-t"], Some(&compressed.stdout));
    assert!(result.status.success(), "test should succeed");
}

#[test]
fn test_integrity_detects_corruption() {
    let compressed = run(&["-c"], Some(b"test integrity\n"));
    assert!(compressed.status.success());
    let mut corrupted = compressed.stdout;
    let last = corrupted.len() - 1;
    corrupted[last] ^= 1;
    let result = run(&["-t"], Some(&corrupted));
    assert!(!result.status.success(), "corrupted frame must fail test");
}

#[test]
fn level_sweep_roundtrip() {
    let data = b"level sweep data level sweep data level sweep data\n";
    for level in ["-1", "-3", "-19"] {
        assert_eq!(
            roundtrip(&[level, "-c"], data),
            data.to_vec(),
            "level {level}"
        );
    }
}

#[test]
fn check_mismatch_fails_decompression() {
    let compressed = run(&["--check", "-c"], Some(b"check mismatch\n"));
    assert!(compressed.status.success());
    let mut corrupted = compressed.stdout;
    let last = corrupted.len() - 1;
    corrupted[last] ^= 1;
    let result = run(&["-d", "-c"], Some(&corrupted));
    assert!(
        !result.status.success(),
        "--check frame corruption must fail"
    );
}

#[test]
fn help_and_version_exit_zero() {
    for args in [&["--help"], &["--version"], &["-h"], &["-H"], &["-V"]] {
        let result = run(args, None);
        assert!(result.status.success(), "{args:?} should exit 0");
        assert!(!result.stdout.is_empty(), "{args:?} should print output");
    }
}

#[test]
fn version_output_is_crate_version() {
    for args in [&["--version"], &["-V"]] {
        let result = run(args, None);
        assert!(result.status.success(), "{args:?} should exit 0");
        assert_eq!(
            String::from_utf8_lossy(&result.stdout),
            "rustdz 0.1.0\n",
            "{args:?} should print the crate version"
        );
    }
}

#[test]
fn list_reports_frame() {
    let dir = unique_dir("list");
    let input = dir.join("input.txt");
    let output = dir.join("input.zst");
    std::fs::write(&input, b"list me\n").expect("write input");
    let result = run(
        &[
            "-o",
            output.to_str().expect("path"),
            input.to_str().expect("path"),
        ],
        None,
    );
    assert!(result.status.success());
    let result = run(&["--list", output.to_str().expect("path")], None);
    assert!(result.status.success(), "--list should succeed");
    let text = String::from_utf8_lossy(&result.stdout);
    assert!(
        text.contains("input.zst"),
        "list output should name the file"
    );
}

#[test]
fn train_creates_dictionary() {
    let dir = unique_dir("train");
    for index in 0..4 {
        let sample = format!(
            "hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world hello world {index}"
        );
        std::fs::write(dir.join(format!("sample{index}.txt")), sample).expect("write sample");
    }
    let dict = dir.join("dict");
    let samples: Vec<String> = (0..4)
        .map(|index| {
            dir.join(format!("sample{index}.txt"))
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let mut args: Vec<&str> = vec!["--train", "-o", dict.to_str().expect("path")];
    for sample in &samples {
        args.push(sample);
    }
    let result = run(&args, None);
    assert!(result.status.success(), "--train should succeed");
    assert!(dict.exists(), "dictionary should be written");
    assert!(
        std::fs::metadata(&dict).expect("dict metadata").len() > 0,
        "dictionary should be non-empty"
    );
}

#[test]
fn threads_roundtrip() {
    let data = b"threaded data threaded data threaded data\n";
    assert_eq!(roundtrip(&["-T2", "-c"], data), data.to_vec());
    assert_eq!(roundtrip(&["--threads=2", "-c"], data), data.to_vec());
}

#[test]
fn unknown_and_deferred_flags_fail() {
    for args in [&["--bogus"], &["--rsyncable"], &["--train-cover"]] {
        let result = run(args, Some(b"data"));
        assert_eq!(
            result.status.code(),
            Some(2),
            "{args:?} must fail with clap parse-error exit 2"
        );
    }
}

#[test]
fn memory_out_of_bounds_fails() {
    for args in [
        &["--memory=10", "-c"],
        &["--memory=1023", "-c"],
        &["--memory=4294967296", "-c"],
        &["--memory=abc", "-c"],
    ] {
        let result = run(args, Some(b"data"));
        assert_eq!(
            result.status.code(),
            Some(2),
            "{args:?} must fail with clap parse-error exit 2"
        );
    }
}

#[test]
fn memory_1_27_decompress_roundtrip() {
    let data = b"memory roundtrip data memory roundtrip data\n";
    let compressed = run(&["-c"], Some(data));
    assert!(compressed.status.success(), "compress failed");
    let decompressed = run(
        &["-d", "-c", "--memory=134217728"],
        Some(&compressed.stdout),
    );
    assert!(
        decompressed.status.success(),
        "decompress with --memory=1<<27 failed"
    );
    assert_eq!(decompressed.stdout, data.to_vec());
}

#[test]
fn memory_cap_rejects_large_window_frame() {
    let data = vec![b'x'; 5000];
    let compressed = run(&["-c"], Some(&data));
    assert!(compressed.status.success(), "compress failed");
    let rejected = run(&["-d", "-c", "--memory=1024"], Some(&compressed.stdout));
    assert!(
        !rejected.status.success(),
        "--memory=1024 must reject window > 1024"
    );
    let accepted = run(
        &["-d", "-c", "--memory=134217728"],
        Some(&compressed.stdout),
    );
    assert!(accepted.status.success(), "--memory=1<<27 must accept");
    assert_eq!(accepted.stdout, data);
}

#[test]
fn auto_threads_logical_t0_roundtrip() {
    let data = b"logical auto threads data logical auto threads data\n";
    assert_eq!(
        roundtrip(&["--auto-threads=logical", "-T0", "-c"], data),
        data.to_vec()
    );
}

#[test]
fn auto_threads_physical_t0_roundtrip() {
    let data = b"physical auto threads data physical auto threads data\n";
    assert_eq!(
        roundtrip(&["--auto-threads=physical", "-T0", "-c"], data),
        data.to_vec()
    );
}

#[test]
fn auto_threads_unknown_value_is_ignored() {
    let data = b"unknown auto threads data unknown auto threads data\n";
    assert_eq!(
        roundtrip(&["--auto-threads=bogus", "-T0", "-c"], data),
        data.to_vec()
    );
}

#[test]
fn overwrite_requires_force() {
    let dir = unique_dir("overwrite");
    let output = dir.join("out.zst");
    std::fs::write(&output, b"existing").expect("write existing");
    let result = run(&["-o", output.to_str().expect("path"), "-"], Some(b"data"));
    assert!(!result.status.success(), "overwrite without -f must fail");
    let result = run(
        &["-f", "-o", output.to_str().expect("path"), "-"],
        Some(b"data"),
    );
    assert!(result.status.success(), "overwrite with -f must succeed");
}

#[test]
fn fast_and_level_forms_roundtrip() {
    let data = b"fast and level forms data fast and level forms data\n";
    let cases: &[&[&str]] = &[
        &["--fast", "-c"],
        &["--fast=5", "-c"],
        &["--level=-5", "-c"],
        &["--level", "-5", "-c"],
        &["--level", "3", "-c"],
        &["--fast", "--level", "19", "-c"],
        &["-19c"],
        &["-1c"],
        &["-22", "-c"],
    ];
    for args in cases {
        assert_eq!(roundtrip(args, data), data.to_vec(), "level form {args:?}");
    }
}

#[test]
fn threads_and_memory_space_forms_roundtrip() {
    let data = b"space form data space form data\n";
    assert_eq!(roundtrip(&["--threads", "2", "-c"], data), data.to_vec());
    let compressed = run(&["-c"], Some(data));
    assert!(compressed.status.success(), "compress failed");
    let decompressed = run(
        &["-d", "-c", "--memory", "134217728"],
        Some(&compressed.stdout),
    );
    assert!(decompressed.status.success(), "--memory space form failed");
    assert_eq!(decompressed.stdout, data.to_vec());
}

#[test]
fn flags_after_positional_and_double_dash() {
    let data = b"positional flags data positional flags data\n";
    let compressed = run(&["-c"], Some(data));
    assert!(compressed.status.success(), "compress failed");
    let decompressed = run(&["-", "-d", "-c"], Some(&compressed.stdout));
    assert!(
        decompressed.status.success(),
        "flags after positional failed"
    );
    assert_eq!(decompressed.stdout, data.to_vec());
    let via_dashdash = run(&["-c", "--", "-"], Some(data));
    assert!(via_dashdash.status.success(), "-- terminator failed");
    let decompressed = run(&["-d", "-c"], Some(&via_dashdash.stdout));
    assert!(decompressed.status.success(), "decompress after -- failed");
    assert_eq!(decompressed.stdout, data.to_vec());
}

#[test]
fn fast_value_requires_equals() {
    let result = run(&["--fast", "5", "-c"], Some(b"data"));
    assert!(
        !result.status.success(),
        "--fast 5 must treat 5 as an input file, not a value"
    );
}

#[test]
fn no_check_wins_regardless_of_order() {
    let dir = unique_dir("no-check-priority");
    for (index, extra) in [
        (0, &["--check", "--no-check"][..]),
        (1, &["--no-check", "--check"][..]),
    ] {
        let output = dir.join(format!("out{index}.zst"));
        let mut args: Vec<&str> = vec!["-o", output.to_str().expect("path")];
        args.extend(extra);
        args.push("-");
        let result = run(&args, Some(b"no-check priority\n"));
        assert!(result.status.success(), "compress {args:?} failed");
        let listed = run(&["--list", output.to_str().expect("path")], None);
        assert!(listed.status.success(), "--list failed");
        let text = String::from_utf8_lossy(&listed.stdout);
        assert!(
            text.contains("None"),
            "--no-check must win regardless of order, got: {text}"
        );
    }
    let output = dir.join("checked.zst");
    let result = run(
        &["-o", output.to_str().expect("path"), "--check", "-"],
        Some(b"checked\n"),
    );
    assert!(result.status.success(), "compress with --check failed");
    let listed = run(&["--list", output.to_str().expect("path")], None);
    assert!(listed.status.success(), "--list failed");
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("XXH64"),
        "--check alone must produce a checksum"
    );
}

#[test]
fn train_wins_over_decompress() {
    let dir = unique_dir("train-priority");
    let samples: Vec<String> = (0..4)
        .map(|index| {
            let path = dir.join(format!("sample{index}.txt"));
            std::fs::write(
                &path,
                format!("{} {index}", "train priority sample ".repeat(10)),
            )
            .expect("write sample");
            path.to_string_lossy().into_owned()
        })
        .collect();
    let dict = dir.join("dict");
    let mut args: Vec<&str> = vec!["--train", "-d", "-o", dict.to_str().expect("path")];
    for sample in &samples {
        args.push(sample);
    }
    let result = run(&args, None);
    assert!(result.status.success(), "--train must win over -d");
    assert!(dict.exists(), "dictionary should be written");
}
