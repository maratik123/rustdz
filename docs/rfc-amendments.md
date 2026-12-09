# RFC amendments (divergences from RFC 8878)

The C reference implementation (`zstd-rs/zstd-safe/zstd-sys/zstd`) is the
authoritative source for rustdz. Where the RFC disagrees with the C implementation,
follow the C implementation and record the divergence here.

## Content size encoding: multi-segment frames with a known small size

- **RFC 8878** (Table 7): any size may be written with any compatible variant
  ("It's allowed to represent a small size (for example 18) using any compatible
  variant"), so a small size in a multi-segment frame may be written as the 4-byte
  field with a direct value.
- **C reference** (`ZSTD_writeFrameHeader`): the FCS flag code is computed purely
  from the size — `pledged >= 256`, `pledged >= 65536+256`, `pledged >= 0xFFFFFFFF`
  — and flag 0 (< 256) writes a 1-byte field only when `singleSegment` is set;
  otherwise the size is reported as "unknown" (no content-size field is written).
- **rustdz**: follows the C reference. A multi-segment frame with a known size
  below 256 is encoded as FCS 0 with no field (size treated as unknown), not as a
  4-byte field.

Notes:
- Parsing must remain permissive: a 4-byte field is read directly (0..=2^32−1),
  and small values are accepted, so a multi-segment frame that stores a small size
  via the 4-byte variant (permitted by RFC 8878) can still be parsed and sized
  correctly.
- The 4-byte write boundary ends at 0xFFFFFFFE; 0xFFFFFFFF and above use the 8-byte
  field (flag 3), matching the C reference.
