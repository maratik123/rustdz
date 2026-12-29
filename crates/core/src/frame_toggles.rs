//! Frame header toggles shared across encoder wrappers.

/// Header/flag choices for the frames emitted by an encoder.
#[expect(
    clippy::struct_excessive_bools,
    reason = "is the canonical holder of the frame's four independent header flags; grouping them here is the point of the type"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameToggles {
    /// Whether frames emit a content checksum.
    pub checksum: bool,
    /// Whether frames emit the 4-byte magic prefix.
    pub magicbytes: bool,
    /// Whether frames store the content size in the header.
    pub include_contentsize: bool,
    /// Whether frames store the dictionary ID in the header.
    pub include_dictid: bool,
}

impl Default for FrameToggles {
    /// Defaults matching the zstd-rs encoder: checksum off, magic bytes / content size / dict id on.
    fn default() -> Self {
        Self {
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
        }
    }
}
