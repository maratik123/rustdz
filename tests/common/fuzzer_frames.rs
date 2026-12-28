//! Hand-crafted frame/dictionary fixtures ported from `tests/fuzzer.c`
//! (`FUZ_mdict_makeDict` / `FUZ_mdict_makeFrame` / `FUZ_ddictHeader_makeFrame`).
//! These fixtures copy dictionary bytes by offset, so a decoder selecting
//! the wrong dictionary cannot accidentally pass with literals-only data.

#![allow(
    dead_code,
    reason = "shared helper; not every test target uses every fixture"
)]

use rustdz::format::checksum::checksum;

pub(crate) const KNOWN_SIZE: u32 = 1;
pub(crate) const CHECKSUM: u32 = 2;

pub(crate) fn write_le24(out: &mut [u8], pos: usize, value: u32) {
    let bytes = value.to_le_bytes();
    out[pos] = bytes[0];
    out[pos + 1] = bytes[1];
    out[pos + 2] = bytes[2];
}

pub(crate) fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].try_into().unwrap_or([0, 0, 0])
}

/// C `FUZ_mdict_makeDict`: 28-byte header, then 16 bytes of content.
/// Header layout: magic + dictID, Huffman table `128,0x10`, three FSE
/// tables `0xf0,0x03`, three repcode values of 4.
pub(crate) fn mdict_make_dict(id: u32, fill: u8) -> Vec<u8> {
    let header: [u8; 28] = [
        0x37, 0xa4, 0x30, 0xec, 0, 0, 0, 0, 128, 0x10, 0xf0, 0x03, 0xf0, 0x03, 0xf0, 0x03, 4, 0, 0,
        0, 4, 0, 0, 0, 4, 0, 0, 0,
    ];
    let mut out = header.to_vec();
    out[4..8].copy_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&[fill; 16]);
    out
}

/// C `FUZ_mdict_makeFrame`: one compressed block, no literals, one match
/// of length 8 at offset 4 (the dictionary's last 8 bytes).
pub(crate) fn mdict_make_frame(id: u32, flags: u32) -> Vec<u8> {
    let block: [u8; 10] = [0x3d, 0, 0, 0, 1, 0x54, 0, 0, 5, 1];
    let known_size = flags & KNOWN_SIZE != 0;
    let mut out = Vec::new();
    out.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    out.push(
        (if id != 0 { 3 } else { 0 })
            | (if known_size { 32 } else { 0 })
            | (if flags & CHECKSUM != 0 { 4 } else { 0 }),
    );
    if !known_size {
        out.push(0);
    }
    if id != 0 {
        out.extend_from_slice(&id.to_le_bytes());
    }
    if known_size {
        out.push(8);
    }
    out.extend_from_slice(&block);
    if flags & CHECKSUM != 0 {
        out.extend_from_slice(&checksum(b"AAAAAAAA").to_le_bytes());
    }
    out
}

pub(crate) fn mdict_make_skip(variant: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(0x184D_2A50u32 + variant).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// C `FUZ_ddictHeader_makeFrame`: a frame whose only sequence is a
/// four-byte match at `offset` into the dictionary.
pub(crate) fn ddict_header_make_frame(dict_id: u32, offset: u32) -> Vec<u8> {
    // C `ZSTD_highbit32(v) = 31 - countLeadingZeros32(v)`: index of the highest bit.
    let of_code = (offset + 3).ilog2();
    let mut frame = Vec::new();
    frame.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
    frame.push(0x83);
    frame.push(0x38);
    frame.extend_from_slice(&dict_id.to_le_bytes());
    frame.extend_from_slice(&4u32.to_le_bytes());
    frame.extend_from_slice(&[0, 1, 0x54, 0, u8::try_from(of_code).unwrap_or(0), 1]);
    frame.push(((1u32 << of_code) | (offset + 3 - (1u32 << of_code))).to_le_bytes()[0]);
    let block_size = u32::try_from(frame.len() - 14).unwrap_or(0);
    let mut header = vec![0u8; 3];
    write_le24(&mut header, 0, (block_size << 3) | (2 << 1) | 1);
    frame.splice(14..14, header);
    frame
}

pub(crate) fn highbit32(v: u32) -> u32 {
    if v == 0 { 0 } else { v.ilog2() + 1 }
}
