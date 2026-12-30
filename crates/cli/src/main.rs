//! `rustdz` command-line interface, built only on the core `rustdz` crate.
//!
//! Compresses and decompresses Zstandard frames, trains dictionaries, lists
//! frames, and tests integrity. No compression algorithm lives here.

use rustdz::cancel::NeverCancelled;
use rustdz::compress::incremental::{
    EndDirective, IncrementalCompressor, IncrementalCompressorConfig,
};
use rustdz::compress::{FrameSettings, WorkerCountMode};
use rustdz::decompress::buffered::BufferedDecompressor;
use rustdz::format::header::parse::parse_header;
use rustdz::format::magic::MAGIC;
use std::io::{self, Read, Write};
use std::process::ExitCode;

const VERSION: &str = "1.6.0";
const DEFAULT_LEVEL: i32 = 3;
const MAX_LEVEL_NO_ULTRA: i32 = 19;
const MAX_LEVEL: i32 = 22;
const MAX_FAST: i32 = 131_072;
const DEFAULT_MAX_DICT_SIZE: usize = 110 * 1024;
const CHUNK_SIZE: usize = 128 * 1024;
const SMALL_FILE_LIMIT: u64 = 128 * 1024;
#[cfg(target_pointer_width = "64")]
const MEMORY_MAX: u64 = 1 << 31;
#[cfg(not(target_pointer_width = "64"))]
const MEMORY_MAX: u64 = 1 << 30;
const MEMORY_MIN: u64 = 1 << 10;
const MEMORY_DEFAULT: u64 = 1 << 27;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Operation {
    Compress,
    Decompress,
    Test,
    List,
    Train,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AutoThreads {
    Physical,
    Logical,
}

/// Compression toggles: level cap, frame checksum, and content-size storage.
struct CompressionFlags {
    ultra: bool,
    checksum: bool,
    content_size: bool,
}

/// Output toggles: destination, overwrite permission, and input preservation.
struct OutputFlags {
    stdout: bool,
    force: bool,
    keep: bool,
}

struct Options {
    operation: Operation,
    level: i32,
    compression: CompressionFlags,
    threads: Option<u32>,
    memory: Option<u64>,
    auto_threads: AutoThreads,
    output_flags: OutputFlags,
    output: Option<String>,
    inputs: Vec<String>,
    display_level: i32,
}

enum Dest {
    Stdout,
    File(String),
}

enum CliError {
    Io(io::Error),
    Core(rustdz::Error),
    Usage(String),
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rustdz::Error> for CliError {
    fn from(error: rustdz::Error) -> Self {
        match error {
            rustdz::Error::Io(inner) => Self::Io(inner),
            other => Self::Core(other),
        }
    }
}

impl CliError {
    const fn exit_code(&self) -> i32 {
        match self {
            Self::Io(_) => 2,
            Self::Core(_) | Self::Usage(_) => 1,
        }
    }
    fn message(&self) -> String {
        match self {
            Self::Io(error) => error.to_string(),
            Self::Core(error) => error.to_string(),
            Self::Usage(message) => message.clone(),
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let program = args
        .first()
        .cloned()
        .unwrap_or_else(|| "rustdz".to_string());
    let rest: &[String] = args.get(1..).unwrap_or(&[]);
    let code = run(&program, rest);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn run(program: &str, args: &[String]) -> i32 {
    let options = match parse_args(program, args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    match do_run(&options) {
        Ok(()) => 0,
        Err(error) => {
            if options.display_level >= 1 {
                eprintln!("rustdz: {}", error.message());
            }
            error.exit_code()
        }
    }
}

fn print_version(display_level: i32) {
    if display_level < 2 {
        println!("{VERSION}");
        return;
    }
    println!("*** Zstandard CLI (64-bit) v{VERSION}, by Yann Collet ***");
    println!("*** supports: zstd");
}

fn print_usage(program: &str, advanced: bool) {
    println!(
        "Compress or decompress the INPUT file(s); reads from STDIN if INPUT is `-` or not provided."
    );
    println!();
    println!("Usage: {program} [OPTIONS...] [INPUT... | -] [-o OUTPUT]");
    println!();
    println!("Options:");
    println!("  -o OUTPUT                     Write output to a single file, OUTPUT.");
    println!(
        "  -c, --stdout                  Write to STDOUT (even if it is a console) and keep the INPUT file(s)."
    );
    println!("  -k, --keep                    Preserve INPUT file(s). [Default]");
    println!();
    println!(
        "  -#                            Desired compression level, where `#` is a number between 1 and 22;"
    );
    println!(
        "                                lower numbers provide faster compression, higher numbers yield"
    );
    println!(
        "                                better compression ratios. [Default: {DEFAULT_LEVEL}]"
    );
    println!();
    println!("  -d, --decompress             Perform decompression.");
    println!(
        "  -f, --force                   Disable input and output checks. Allows overwriting existing files."
    );
    println!();
    println!("  -h                            Display short usage and exit.");
    println!("  -H, --help                    Display full help and exit.");
    println!("  -V, --version                 Display the program version and exit.");
    println!();
    if advanced {
        println!("Advanced options:");
        println!(
            "  -v, --verbose                 Enable verbose output; pass multiple times to increase verbosity."
        );
        println!(
            "  -q, --quiet                   Suppress warnings; pass twice to suppress errors."
        );
        println!("  --                            Treat remaining arguments after `--` as files.");
        println!();
        println!(
            "  --[no-]check                  Add XXH64 integrity checksums during compression. [Default: Add, Validate]"
        );
        println!(
            "  --[no-]content-size          Store the content size in the frame header. [Default: enabled]"
        );
        println!("  --ultra                       Enable levels beyond 19, up to 22.");
        println!("  --fast[=#]                   Use a very fast compression level. [Default: -1]");
        println!("  --best                       Compatibility alias for `-9`.");
        println!(
            "  --threads=#, -T#             Spawn # compression threads. [Default: 1; pass 0 for core count.]"
        );
        println!("  --auto-threads=physical|logical   Count cores for -T0. [Default: physical]");
        println!("  --memory=#                   Maximum window size in bytes for decompression.");
        println!("  --level=#                    Set the compression level.");
        println!();
        println!("Advanced decompression options:");
        println!(
            "  -l, --list                    Print information about Zstandard-compressed files."
        );
        println!("  -t, --test                    Test compressed file integrity.");
        println!();
        println!("Dictionary builder:");
        println!(
            "  --train                       Create a dictionary from a training set of files."
        );
        println!(
            "  -o NAME                       Use NAME as dictionary name. [Default: dictionary]"
        );
    }
}

fn bad_usage(program: &str, parameter: &str, display_level: i32) -> i32 {
    if display_level >= 1 {
        eprintln!("Incorrect parameter: {parameter}");
    }
    if display_level >= 2 {
        print_usage(program, false);
    }
    1
}

#[must_use]
fn parse_u32_value(value: &str) -> Option<u32> {
    if value.is_empty() {
        return None;
    }
    let mut result: u32 = 0;
    for byte in value.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        result = result
            .checked_mul(10)?
            .checked_add(u32::from(byte - b'0'))?;
    }
    Some(result)
}

#[must_use]
fn parse_u64_value(value: &str) -> Option<u64> {
    if value.is_empty() {
        return None;
    }
    let mut result: u64 = 0;
    for byte in value.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        result = result
            .checked_mul(10)?
            .checked_add(u64::from(byte - b'0'))?;
    }
    Some(result)
}

#[must_use]
fn parse_i32_value(value: &str) -> Option<i32> {
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    let magnitude = parse_u32_value(digits)?;
    if magnitude == (i32::MAX as u32) + 1 {
        return if negative { Some(i32::MIN) } else { None };
    }
    let value = i32::try_from(magnitude).ok()?;
    Some(if negative { -value } else { value })
}

/// `--memory` byte bound: `0` is the C sentinel (defaults to `1 << 27`,
/// `zstdcli.c` `memLimit == 0`); otherwise the C `ZSTD_DCtx_setMaxWindowSize`
/// bounds `1 << 10 ..= 1 << 31` (64-bit).
#[must_use]
fn parse_memory_value(value: &str) -> Option<u64> {
    let parsed = parse_u64_value(value)?;
    if parsed == 0 {
        return Some(MEMORY_DEFAULT);
    }
    if !(MEMORY_MIN..=MEMORY_MAX).contains(&parsed) {
        return None;
    }
    Some(parsed)
}

fn parse_auto_threads(value: &str) -> AutoThreads {
    // C `zstdcli.c` `--auto-threads`: only `logical` switches the default;
    // any other value (including `physical`) is ignored, not an error.
    if value == "logical" {
        AutoThreads::Logical
    } else {
        AutoThreads::Physical
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single sequential flag parser mirroring zstdcli.c argument handling"
)]
fn parse_args(program: &str, args: &[String]) -> Result<Options, i32> {
    let mut options = Options {
        operation: Operation::Compress,
        level: DEFAULT_LEVEL,
        compression: CompressionFlags {
            ultra: false,
            checksum: true,
            content_size: true,
        },
        threads: None,
        memory: None,
        auto_threads: AutoThreads::Physical,
        output_flags: OutputFlags {
            stdout: false,
            force: false,
            keep: true,
        },
        output: None,
        inputs: Vec::new(),
        display_level: 2,
    };
    let mut files_only = false;
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        index += 1;
        if files_only {
            options.inputs.push(argument.clone());
            continue;
        }
        if argument == "-" {
            options.inputs.push(argument.clone());
            continue;
        }
        if !argument.starts_with('-') || argument == "-" {
            options.inputs.push(argument.clone());
            continue;
        }
        if argument.starts_with("--") {
            match argument.as_str() {
                "--" => files_only = true,
                "--help" => {
                    print_usage(program, true);
                    return Err(0);
                }
                "--version" => {
                    print_version(options.display_level);
                    return Err(0);
                }
                "--list" => options.operation = Operation::List,
                "--compress" => options.operation = Operation::Compress,
                "--decompress" | "--uncompress" => options.operation = Operation::Decompress,
                "--force" => {
                    options.output_flags.force = true;
                }
                "--stdout" => options.output_flags.stdout = true,
                "--ultra" => options.compression.ultra = true,
                "--check" => options.compression.checksum = true,
                "--no-check" => options.compression.checksum = false,
                "--test" => options.operation = Operation::Test,
                "--train" => {
                    options.operation = Operation::Train;
                    if options.output.is_none() {
                        options.output = Some("dictionary".to_string());
                    }
                }
                "--keep" => options.output_flags.keep = true,
                "--content-size" => options.compression.content_size = true,
                "--no-content-size" => options.compression.content_size = false,
                "--best" => options.level = 9,
                "--verbose" => options.display_level += 1,
                "--quiet" => options.display_level -= 1,
                "--fast" => options.level = -1,
                _ => {
                    if let Some(value) = argument.strip_prefix("--fast=") {
                        let parsed = parse_u32_value(value);
                        match parsed {
                            Some(0) | None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                            Some(n) => {
                                options.level = -i32::try_from(n.min(MAX_FAST as u32)).unwrap_or(0);
                            }
                        }
                    } else if let Some(value) = argument.strip_prefix("--threads=") {
                        match parse_u32_value(value) {
                            Some(n) => options.threads = Some(n),
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if argument == "--threads" {
                        match args.get(index) {
                            Some(value) => {
                                index += 1;
                                match parse_u32_value(value) {
                                    Some(n) => options.threads = Some(n),
                                    None => {
                                        return Err(bad_usage(
                                            program,
                                            argument,
                                            options.display_level,
                                        ));
                                    }
                                }
                            }
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if let Some(value) = argument.strip_prefix("--level=") {
                        match parse_i32_value(value) {
                            Some(n) => options.level = n,
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if argument == "--level" {
                        match args.get(index) {
                            Some(value) => {
                                index += 1;
                                match parse_i32_value(value) {
                                    Some(n) => options.level = n,
                                    None => {
                                        return Err(bad_usage(
                                            program,
                                            argument,
                                            options.display_level,
                                        ));
                                    }
                                }
                            }
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if let Some(value) = argument.strip_prefix("--memory=") {
                        match parse_memory_value(value) {
                            Some(n) => options.memory = Some(n),
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if argument == "--memory" {
                        match args.get(index) {
                            Some(value) => {
                                index += 1;
                                match parse_memory_value(value) {
                                    Some(n) => options.memory = Some(n),
                                    None => {
                                        return Err(bad_usage(
                                            program,
                                            argument,
                                            options.display_level,
                                        ));
                                    }
                                }
                            }
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else if let Some(value) = argument.strip_prefix("--auto-threads=") {
                        options.auto_threads = parse_auto_threads(value);
                    } else if argument == "--auto-threads" {
                        match args.get(index) {
                            Some(value) => {
                                index += 1;
                                options.auto_threads = parse_auto_threads(value);
                            }
                            None => {
                                return Err(bad_usage(program, argument, options.display_level));
                            }
                        }
                    } else {
                        return Err(bad_usage(program, argument, options.display_level));
                    }
                }
            }
            continue;
        }
        // Short flags, aggregated.
        let chars: Vec<char> = argument.chars().collect();
        let mut pos = 1;
        while pos < chars.len() {
            let ch = chars[pos];
            pos += 1;
            match ch {
                '0'..='9' => {
                    let mut digits = String::new();
                    digits.push(ch);
                    while pos < chars.len() && chars[pos].is_ascii_digit() {
                        digits.push(chars[pos]);
                        pos += 1;
                    }
                    match parse_u32_value(&digits) {
                        Some(n) => options.level = i32::try_from(n).unwrap_or(i32::MAX),
                        None => return Err(bad_usage(program, argument, options.display_level)),
                    }
                }
                'c' => options.output_flags.stdout = true,
                'd' => options.operation = Operation::Decompress,
                'f' => options.output_flags.force = true,
                'k' => options.output_flags.keep = true,
                'q' => options.display_level -= 1,
                'v' => options.display_level += 1,
                't' => options.operation = Operation::Test,
                'h' => {
                    print_usage(program, false);
                    return Err(0);
                }
                'H' => {
                    print_usage(program, true);
                    return Err(0);
                }
                'V' => {
                    print_version(options.display_level);
                    return Err(0);
                }
                'l' => options.operation = Operation::List,
                'z' => options.operation = Operation::Compress,
                'C' => options.compression.checksum = true,
                'o' => {
                    let Some(value) = take_inline_value(args, &mut index, pos, &chars) else {
                        return Err(bad_usage(program, argument, options.display_level));
                    };
                    options.output = Some(value);
                    break;
                }
                'T' => {
                    let Some(value) = take_inline_value(args, &mut index, pos, &chars) else {
                        return Err(bad_usage(program, argument, options.display_level));
                    };
                    match parse_u32_value(&value) {
                        Some(n) => options.threads = Some(n),
                        None => return Err(bad_usage(program, argument, options.display_level)),
                    }
                    break;
                }
                _ => return Err(bad_usage(program, &format!("-{ch}"), options.display_level)),
            }
        }
    }
    if options.operation == Operation::Compress && options.level < -MAX_FAST {
        return Err(bad_usage(program, "--level", options.display_level));
    }
    if options.operation == Operation::Compress {
        let max = if options.compression.ultra {
            MAX_LEVEL
        } else {
            MAX_LEVEL_NO_ULTRA
        };
        if options.level > max {
            if options.display_level >= 2 {
                eprintln!(
                    "Warning: compression level higher than max, reduced to {max}. Specify --ultra to raise the limit to 22."
                );
            }
            options.level = max;
        }
    }
    Ok(options)
}

fn do_run(options: &Options) -> Result<(), CliError> {
    match options.operation {
        Operation::List => run_list(options),
        Operation::Train => run_train(options),
        Operation::Test => run_test(options),
        Operation::Compress => run_compress(options),
        Operation::Decompress => run_decompress(options),
    }
}

fn inputs_or_stdin(options: &Options) -> Vec<String> {
    if options.inputs.is_empty() {
        vec!["-".to_string()]
    } else {
        options.inputs.clone()
    }
}

fn create_output_file(path: &str, force: bool) -> Result<std::fs::File, CliError> {
    if std::path::Path::new(path).exists() && !force {
        return Err(CliError::Usage(format!(
            "output file {path} already exists; use -f to overwrite"
        )));
    }
    std::fs::File::create(path).map_err(CliError::Io)
}

fn open_dest(dest: &Dest, force: bool) -> Result<Box<dyn Write>, CliError> {
    match dest {
        Dest::Stdout => Ok(Box::new(io::stdout())),
        Dest::File(path) => Ok(Box::new(create_output_file(path, force)?)),
    }
}

fn dest_for_single(options: &Options) -> Dest {
    if options.output_flags.stdout {
        Dest::Stdout
    } else if let Some(output) = &options.output {
        Dest::File(output.clone())
    } else {
        Dest::Stdout
    }
}

fn derived_dest(input: &str, operation: Operation) -> Result<Dest, CliError> {
    if input == "-" {
        return Ok(Dest::Stdout);
    }
    match operation {
        Operation::Compress => Ok(Dest::File(format!("{input}.zst"))),
        Operation::Decompress => {
            if let Some(stripped) = input.strip_suffix(".zst") {
                Ok(Dest::File(stripped.to_string()))
            } else if let Some(stripped) = input.strip_suffix(".zstd") {
                Ok(Dest::File(stripped.to_string()))
            } else if let Some(stripped) = input.strip_suffix(".tzst") {
                Ok(Dest::File(format!("{stripped}.tar")))
            } else {
                Err(CliError::Usage(format!(
                    "{input}: unknown suffix, cannot derive output name; specify -o"
                )))
            }
        }
        _ => Ok(Dest::Stdout),
    }
}

fn check_same_file(input: &str, dest: &Dest) -> Result<(), CliError> {
    if let Dest::File(path) = dest
        && input != "-"
        && input == path
    {
        return Err(CliError::Usage(format!(
            "input and output are the same file: {input}"
        )));
    }
    Ok(())
}

fn take_inline_value(
    args: &[String],
    index: &mut usize,
    pos: usize,
    chars: &[char],
) -> Option<String> {
    if pos < chars.len() {
        Some(chars[pos..].iter().collect())
    } else {
        args.get(*index).map(|value| {
            *index += 1;
            value.clone()
        })
    }
}

fn drain_remaining(
    mut result: rustdz::compress::incremental::IncrementalResult,
    compressor: &mut IncrementalCompressor<'_, NeverCancelled>,
    dst: &mut [u8],
    directive: EndDirective,
    writer: &mut impl Write,
) -> Result<(), CliError> {
    while result.remaining > 0 {
        result = compressor.compress(&[], dst, directive)?;
        writer
            .write_all(&dst[..result.produced])
            .map_err(CliError::Io)?;
    }
    Ok(())
}

fn run_compress(options: &Options) -> Result<(), CliError> {
    let inputs = inputs_or_stdin(options);
    if options.output_flags.stdout || options.output.is_some() {
        let dest = dest_for_single(options);
        for input in &inputs {
            check_same_file(input, &dest)?;
        }
        let mut writer = open_dest(&dest, options.output_flags.force)?;
        for input in &inputs {
            compress_into_writer(input, &mut writer, options)?;
        }
        writer.flush()?;
        return Ok(());
    }
    for input in &inputs {
        let dest = derived_dest(input, Operation::Compress)?;
        check_same_file(input, &dest)?;
        let mut writer = open_dest(&dest, options.output_flags.force)?;
        compress_into_writer(input, &mut writer, options)?;
        writer.flush()?;
        if options.display_level >= 2
            && let Dest::File(path) = &dest
        {
            eprintln!("{input} -> {path}");
        }
    }
    Ok(())
}

fn compress_into_writer(
    input: &str,
    writer: &mut Box<dyn Write>,
    options: &Options,
) -> Result<(), CliError> {
    if input == "-" {
        return stream_compress(io::stdin(), writer.as_mut(), options);
    }
    let metadata = std::fs::metadata(input).map_err(CliError::Io)?;
    if !metadata.is_file() {
        return Err(CliError::Usage(format!("{input} is not a regular file")));
    }
    let size = metadata.len();
    if size <= SMALL_FILE_LIMIT {
        let data = std::fs::read(input).map_err(CliError::Io)?;
        return bulk_compress(&data, writer.as_mut(), options);
    }
    if options.threads.is_none() {
        let mut reader = std::fs::File::open(input).map_err(CliError::Io)?;
        return incremental_compress(&mut reader, writer.as_mut(), size, options);
    }
    let mut reader = std::fs::File::open(input).map_err(CliError::Io)?;
    stream_compress(&mut reader, writer.as_mut(), options)
}

const fn worker_count_mode(options: &Options) -> WorkerCountMode {
    match options.auto_threads {
        AutoThreads::Physical => WorkerCountMode::Physical,
        AutoThreads::Logical => WorkerCountMode::Logical,
    }
}

fn stream_compress<R: Read, W: Write>(
    mut reader: R,
    writer: W,
    options: &Options,
) -> Result<(), CliError> {
    let mut encoder = rustdz::stream::write::Encoder::new(writer, options.level)?;
    encoder.include_checksum(options.compression.checksum);
    encoder.include_contentsize(options.compression.content_size);
    if let Some(threads) = options.threads {
        encoder.multithread_with_mode(Some(threads), worker_count_mode(options));
    }
    let mut buffer = vec![0u8; CHUNK_SIZE];
    loop {
        let read = reader.read(&mut buffer).map_err(CliError::Io)?;
        if read == 0 {
            break;
        }
        encoder.write_all(&buffer[..read]).map_err(CliError::Io)?;
    }
    encoder.finish()?;
    Ok(())
}

fn bulk_compress<W: Write>(data: &[u8], mut writer: W, options: &Options) -> Result<(), CliError> {
    let mut compressor = rustdz::bulk::Compressor::new(options.level)?;
    compressor.set_compression_level(options.level)?;
    compressor.include_checksum(options.compression.checksum);
    compressor.include_contentsize(options.compression.content_size);
    if let Some(threads) = options.threads {
        compressor.multithread_with_mode(Some(threads), worker_count_mode(options));
    }
    let mut dst = Vec::new();
    compressor.compress_into_vec(data, &mut dst)?;
    writer.write_all(&dst).map_err(CliError::Io)?;
    writer.flush().map_err(CliError::Io)?;
    Ok(())
}

fn incremental_compress<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    size: u64,
    options: &Options,
) -> Result<(), CliError> {
    let settings = FrameSettings::default();
    let mut compressor = IncrementalCompressor::new(
        IncrementalCompressorConfig {
            level: options.level,
            window_log: None,
            settings: &settings,
            pledged: Some(size),
            src_size_hint: 0,
            include_contentsize: options.compression.content_size,
            with_checksum: options.compression.checksum,
            nb_workers: 0,
        },
        NeverCancelled,
    );
    let mut dst = vec![0u8; 256 * 1024];
    let mut buffer = vec![0u8; CHUNK_SIZE];
    loop {
        let read = reader.read(&mut buffer).map_err(CliError::Io)?;
        if read == 0 {
            let result = compressor.compress(&[], &mut dst, EndDirective::End)?;
            writer
                .write_all(&dst[..result.produced])
                .map_err(CliError::Io)?;
            drain_remaining(
                result,
                &mut compressor,
                &mut dst,
                EndDirective::End,
                &mut writer,
            )?;
            break;
        }
        let result = compressor.compress(&buffer[..read], &mut dst, EndDirective::Continue)?;
        writer
            .write_all(&dst[..result.produced])
            .map_err(CliError::Io)?;
        drain_remaining(
            result,
            &mut compressor,
            &mut dst,
            EndDirective::Continue,
            &mut writer,
        )?;
    }
    writer.flush().map_err(CliError::Io)?;
    Ok(())
}

fn run_decompress(options: &Options) -> Result<(), CliError> {
    let inputs = inputs_or_stdin(options);
    if options.output_flags.stdout || options.output.is_some() {
        let dest = dest_for_single(options);
        for input in &inputs {
            check_same_file(input, &dest)?;
        }
        let mut writer = open_dest(&dest, options.output_flags.force)?;
        for input in &inputs {
            decompress_into_writer(input, &mut writer, options)?;
        }
        writer.flush()?;
        return Ok(());
    }
    for input in &inputs {
        let dest = derived_dest(input, Operation::Decompress)?;
        check_same_file(input, &dest)?;
        let mut writer = open_dest(&dest, options.output_flags.force)?;
        decompress_into_writer(input, &mut writer, options)?;
        writer.flush()?;
        if options.display_level >= 2
            && let Dest::File(path) = &dest
        {
            eprintln!("{input} -> {path}");
        }
    }
    Ok(())
}

fn decompress_into_writer(
    input: &str,
    writer: &mut Box<dyn Write>,
    options: &Options,
) -> Result<(), CliError> {
    if input == "-" {
        return decompress_buffered(io::stdin(), writer.as_mut(), options);
    }
    let mut reader = std::fs::File::open(input).map_err(CliError::Io)?;
    decompress_buffered(&mut reader, writer.as_mut(), options)
}

fn decompress_buffered<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    options: &Options,
) -> Result<(), CliError> {
    let mut decoder: BufferedDecompressor<'_, NeverCancelled> =
        BufferedDecompressor::new(false, options.memory, false, NeverCancelled);
    decoder.begin(None)?;
    let mut input_buf = vec![0u8; CHUNK_SIZE];
    let mut output_buf = vec![0u8; CHUNK_SIZE];
    let mut total_in = 0usize;
    loop {
        let read = reader.read(&mut input_buf).map_err(CliError::Io)?;
        if read == 0 {
            break;
        }
        total_in += read;
        let feed = decoder.feed(&input_buf[..read], &mut output_buf)?;
        writer
            .write_all(&output_buf[..feed.produced])
            .map_err(CliError::Io)?;
    }
    if total_in == 0 {
        return Err(CliError::Usage("no input to decompress".to_string()));
    }
    loop {
        let feed = decoder.feed(&[], &mut output_buf)?;
        writer
            .write_all(&output_buf[..feed.produced])
            .map_err(CliError::Io)?;
        if feed.frame_complete {
            break;
        }
        if feed.produced == 0 {
            return Err(CliError::Usage("truncated input".to_string()));
        }
    }
    writer.flush().map_err(CliError::Io)?;
    Ok(())
}

fn run_test(options: &Options) -> Result<(), CliError> {
    let inputs = inputs_or_stdin(options);
    for input in &inputs {
        test_one(input, options.display_level)?;
    }
    Ok(())
}

fn test_one(input: &str, _display_level: i32) -> Result<(), CliError> {
    let reader: Box<dyn Read> = if input == "-" {
        Box::new(io::stdin())
    } else {
        Box::new(std::fs::File::open(input).map_err(CliError::Io)?)
    };
    let mut decoder = rustdz::stream::read::Decoder::new(reader);
    let mut sink = io::sink();
    match io::copy(&mut decoder, &mut sink) {
        Ok(_) => Ok(()),
        Err(error) => {
            if error.kind() == io::ErrorKind::InvalidData {
                Err(CliError::Usage(error.to_string()))
            } else {
                Err(CliError::Io(error))
            }
        }
    }
}

fn run_train(options: &Options) -> Result<(), CliError> {
    if options.inputs.is_empty() {
        return Err(CliError::Usage("no training files given".to_string()));
    }
    let mut samples: Vec<Vec<u8>> = Vec::new();
    for input in &options.inputs {
        if input == "-" {
            return Err(CliError::Usage(
                "--train does not read from stdin".to_string(),
            ));
        }
        samples.push(std::fs::read(input).map_err(CliError::Io)?);
    }
    let dict = rustdz::dict::from_samples(&samples, DEFAULT_MAX_DICT_SIZE)?;
    let output = options
        .output
        .clone()
        .unwrap_or_else(|| "dictionary".to_string());
    if options.output_flags.stdout {
        io::stdout().write_all(&dict).map_err(CliError::Io)?;
        io::stdout().flush().map_err(CliError::Io)?;
    } else {
        let mut file = create_output_file(&output, options.output_flags.force)?;
        file.write_all(&dict).map_err(CliError::Io)?;
        file.flush().map_err(CliError::Io)?;
    }
    Ok(())
}

struct FrameInfo {
    frames: u32,
    skips: u32,
    compressed: u64,
    decompressed: Option<u64>,
    uses_check: bool,
    window_size: u64,
    dict_id: Option<u32>,
}

fn human_readable(size: u64) -> (String, String) {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut divisor: u64 = 1;
    let mut unit = 0usize;
    while unit + 1 < UNITS.len() && size >= divisor * 1024 {
        divisor *= 1024;
        unit += 1;
    }
    let text = if unit == 0 {
        format!("{size}")
    } else {
        // One decimal place, round-half-even on the exact size/divisor
        // rational (divisor is a power of two, so `size * 10` fits in u128).
        // Matches the former `f64` `:.1` formatting: thresholds are
        // powers of two below 2^53 (exact in f64), and for TiB the f64
        // rounding of `size` never crosses a tenth boundary.
        let scaled_num = u128::from(size) * 10;
        let divisor128 = u128::from(divisor);
        let mut scaled = scaled_num / divisor128;
        let rem = scaled_num % divisor128;
        if 2 * rem > divisor128 || (2 * rem == divisor128 && scaled % 2 == 1) {
            scaled += 1;
        }
        format!("{}.{}", scaled / 10, scaled % 10)
    };
    (text, UNITS.get(unit).map_or("B", |unit| *unit).to_string())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display-only ratio; precision loss is immaterial"
)]
fn ratio(compressed: u64, decompressed: u64) -> f64 {
    if compressed == 0 {
        0.0
    } else {
        decompressed as f64 / compressed as f64
    }
}

fn list_one(path: &str) -> Result<FrameInfo, CliError> {
    let data = std::fs::read(path).map_err(CliError::Io)?;
    if data.is_empty() {
        return Err(CliError::Usage(format!("{path}: empty file")));
    }
    let mut info = FrameInfo {
        frames: 0,
        skips: 0,
        compressed: data.len() as u64,
        decompressed: Some(0),
        uses_check: false,
        window_size: 0,
        dict_id: None,
    };
    let mut pos = 0usize;
    while pos < data.len() {
        let rest = &data[pos..];
        let magic: &[u8; 4] = match rest.split_first_chunk::<4>() {
            Some((chunk, _)) => chunk,
            None => return Err(CliError::Usage(format!("{path}: truncated input"))),
        };
        if magic == &MAGIC {
            let (header, after_header) = parse_header(&rest[4..]).map_err(CliError::Core)?;
            let header_len = rest[4..].len() - after_header.len();
            pos += 4 + header_len;
            loop {
                let block_header: &[u8; 3] = match data[pos..].split_first_chunk::<3>() {
                    Some((chunk, _)) => chunk,
                    None => return Err(CliError::Usage(format!("{path}: truncated block header"))),
                };
                let header_value =
                    u32::from_le_bytes([block_header[0], block_header[1], block_header[2], 0]);
                let block_type = (header_value >> 1) & 3;
                if block_type == 3 {
                    return Err(CliError::Usage(format!("{path}: unsupported block type")));
                }
                let block_size = if block_type == 1 {
                    1
                } else {
                    header_value >> 3
                };
                pos += 3 + usize::try_from(block_size).unwrap_or(usize::MAX);
                if pos > data.len() {
                    return Err(CliError::Usage(format!("{path}: truncated block")));
                }
                if header_value & 1 == 1 {
                    break;
                }
            }
            if header.checksum {
                if pos + 4 > data.len() {
                    return Err(CliError::Usage(format!("{path}: truncated checksum")));
                }
                pos += 4;
                info.uses_check = true;
            }
            info.frames += 1;
            info.window_size = header.window_size;
            info.decompressed = match (info.decompressed, header.content_size) {
                (Some(total), Some(size)) => Some(total.saturating_add(size)),
                _ => None,
            };
            match (info.dict_id, header.dict_id) {
                (Some(first), Some(second)) if first != second.get() => info.dict_id = None,
                (_, Some(id)) => info.dict_id = Some(id.get()),
                _ => {}
            }
        } else if skippable_size(*magic).is_some() {
            let size_bytes: &[u8; 4] = match data[pos + 4..].split_first_chunk::<4>() {
                Some((chunk, _)) => chunk,
                None => {
                    return Err(CliError::Usage(format!(
                        "{path}: truncated skippable frame"
                    )));
                }
            };
            let payload =
                u32::from_le_bytes([size_bytes[0], size_bytes[1], size_bytes[2], size_bytes[3]]);
            let next = pos + 8 + usize::try_from(payload).unwrap_or(usize::MAX);
            if next > data.len() {
                return Err(CliError::Usage(format!(
                    "{path}: truncated skippable frame"
                )));
            }
            pos = next;
            info.skips += 1;
        } else {
            return Err(CliError::Usage(format!("{path} not compressed by zstd")));
        }
    }
    Ok(info)
}

#[must_use]
fn skippable_size(magic: [u8; 4]) -> Option<u32> {
    let value = u32::from_le_bytes([magic[0], magic[1], magic[2], magic[3]]);
    if (0x184D_2A50..=0x184D_2A5F).contains(&value) {
        Some(value)
    } else {
        None
    }
}

fn print_list_summary(info: &FrameInfo, path: &str) {
    let (compressed_text, compressed_suffix) = human_readable(info.compressed);
    let (decompressed_text, decompressed_suffix) = human_readable(info.decompressed.unwrap_or(0));
    let check = if info.uses_check { "XXH64" } else { "None" };
    if info.decompressed.is_some() {
        println!(
            "{:6}  {:5}  {:>8}{:>4}  {:>8}{:>4}  {:5.3}  {:5}  {}",
            info.frames + info.skips,
            info.skips,
            compressed_text,
            compressed_suffix,
            decompressed_text,
            decompressed_suffix,
            ratio(info.compressed, info.decompressed.unwrap_or(0)),
            check,
            path
        );
    } else {
        println!(
            "{:6}  {:5}  {:>8}{:>4}                       {:5}  {}",
            info.frames + info.skips,
            info.skips,
            compressed_text,
            compressed_suffix,
            check,
            path
        );
    }
}

fn print_list_detail(info: &FrameInfo, path: &str) {
    println!("{path}");
    println!("# Zstandard Frames: {}", info.frames);
    if info.skips > 0 {
        println!("# Skippable Frames: {}", info.skips);
    }
    println!("DictID: {}", info.dict_id.unwrap_or(0));
    let (window_text, window_suffix) = human_readable(info.window_size);
    println!(
        "Window Size: {window_text}{window_suffix} ({} B)",
        info.window_size
    );
    let (compressed_text, compressed_suffix) = human_readable(info.compressed);
    println!(
        "Compressed Size: {compressed_text}{compressed_suffix} ({} B)",
        info.compressed
    );
    if let Some(decompressed) = info.decompressed {
        let (decompressed_text, decompressed_suffix) = human_readable(decompressed);
        println!("Decompressed Size: {decompressed_text}{decompressed_suffix} ({decompressed} B)");
        println!("Ratio: {:.4}", ratio(info.compressed, decompressed));
    }
    println!("Check: {}", if info.uses_check { "XXH64" } else { "None" });
    println!();
}

fn run_list(options: &Options) -> Result<(), CliError> {
    if options.inputs.is_empty() {
        return Err(CliError::Usage("No files given".to_string()));
    }
    if options.inputs.iter().any(|input| input == "-") {
        return Err(CliError::Usage(
            "--list does not support reading from standard input".to_string(),
        ));
    }
    if options.display_level <= 2 {
        println!("Frames  Skips  Compressed  Uncompressed  Ratio  Check  Filename");
    }
    let mut total_frames = 0u32;
    let mut total_skips = 0u32;
    let mut total_compressed = 0u64;
    let mut total_decompressed: Option<u64> = Some(0);
    let mut all_check = true;
    let mut had_error = false;
    for path in &options.inputs {
        match list_one(path) {
            Ok(info) => {
                if options.display_level <= 2 {
                    print_list_summary(&info, path);
                } else {
                    print_list_detail(&info, path);
                }
                total_frames += info.frames;
                total_skips += info.skips;
                total_compressed += info.compressed;
                total_decompressed = match (total_decompressed, info.decompressed) {
                    (Some(total), Some(value)) => Some(total.saturating_add(value)),
                    _ => None,
                };
                all_check &= info.uses_check;
            }
            Err(error) => {
                had_error = true;
                if options.display_level >= 1 {
                    eprintln!("rustdz: {}", error.message());
                }
            }
        }
    }
    if options.inputs.len() > 1 && options.display_level <= 2 {
        let (compressed_text, compressed_suffix) = human_readable(total_compressed);
        let check = if all_check { "XXH64" } else { "" };
        if let Some(decompressed) = total_decompressed {
            let (decompressed_text, decompressed_suffix) = human_readable(decompressed);
            let ratio = ratio(total_compressed, decompressed);
            println!("-----------------------------------------------------------------");
            println!(
                "{:6}  {:5}  {:>8}{:>4}  {:>8}{:>4}  {:5.3}  {:5}  {} files",
                total_frames + total_skips,
                total_skips,
                compressed_text,
                compressed_suffix,
                decompressed_text,
                decompressed_suffix,
                ratio,
                check,
                options.inputs.len()
            );
        } else {
            println!("-----------------------------------------------------------------");
            println!(
                "{:6}  {:5}  {:>8}{:>4}                       {:5}  {} files",
                total_frames + total_skips,
                total_skips,
                compressed_text,
                compressed_suffix,
                check,
                options.inputs.len()
            );
        }
    }
    if had_error {
        Err(CliError::Usage("listing failed".to_string()))
    } else {
        Ok(())
    }
}
