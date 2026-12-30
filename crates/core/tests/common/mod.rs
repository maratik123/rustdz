//! Shared helpers for integration tests.

use rustdz::format::checksum::{checksum, write_checksum};
use rustdz::format::header::FrameHeader;
use rustdz::format::header::write::write_header;
use rustdz::format::magic::write_magic;

pub(crate) fn single_segment_header(content: &[u8], with_checksum: bool) -> Vec<u8> {
    let header = FrameHeader {
        window_size: content.len() as u64,
        single_segment: true,
        checksum: with_checksum,
        content_size: Some(content.len() as u64),
        dict_id: None,
    };
    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out).unwrap();
    out
}

pub(crate) fn block_header(last: bool, kind: u8, size: u32) -> [u8; 3] {
    let v = u32::from(last) | (u32::from(kind) << 1) | (size << 3);
    v.to_le_bytes()[..3].try_into().unwrap()
}

pub(crate) fn raw_frame(content: &[u8], with_checksum: bool) -> Vec<u8> {
    let mut out = single_segment_header(content, with_checksum);
    out.extend_from_slice(&block_header(
        true,
        0,
        u32::try_from(content.len()).unwrap(),
    ));
    out.extend_from_slice(content);
    if with_checksum {
        write_checksum(checksum(content), &mut out);
    }
    out
}

pub(crate) fn rle_frame(byte: u8, count: u32) -> Vec<u8> {
    let content = vec![byte; count as usize];
    let mut out = single_segment_header(&content, false);
    out.extend_from_slice(&block_header(true, 1, count));
    out.push(byte);
    out
}

#[expect(
    dead_code,
    reason = "unused by sole consumer corrupted_inputs; kept as shared frame helper"
)]
pub(crate) fn skippable_frame(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(content.len()).unwrap().to_le_bytes());
    out.extend_from_slice(content);
    out
}

#[expect(
    dead_code,
    reason = "unused by sole consumer corrupted_inputs; kept as shared frame helper"
)]
pub(crate) fn compressed_frame(content: &[u8]) -> Vec<u8> {
    let header = FrameHeader {
        window_size: 1024,
        single_segment: false,
        checksum: false,
        content_size: None,
        dict_id: None,
    };
    let mut out = Vec::new();
    write_magic(&mut out);
    write_header(&header, &mut out).unwrap();
    out.extend_from_slice(&block_header(
        true,
        2,
        u32::try_from(content.len() + 2).unwrap(),
    ));
    let v = u32::try_from(content.len()).unwrap() << 3;
    out.push(u8::try_from(v).unwrap());
    out.extend_from_slice(content);
    out.push(0);
    out
}

#[expect(
    dead_code,
    reason = "unused by sole consumer corrupted_inputs; kept as shared frame helper"
)]
pub(crate) fn raw_frame_with_header(block_header: u32, content: &[u8]) -> Vec<u8> {
    let mut out = single_segment_header(content, false);
    out.extend_from_slice(&block_header.to_le_bytes()[..3]);
    out.extend_from_slice(content);
    out
}
