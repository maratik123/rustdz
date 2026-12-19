//! Frame header toggles shared across encoder wrappers.

/// Header/flag choices for the frames emitted by an encoder.
#[expect(
    clippy::struct_excessive_bools,
    reason = "is the canonical holder of the frame's four independent header flags; grouping them here is the point of the type"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameToggles {
    pub(crate) checksum: bool,
    pub(crate) magicbytes: bool,
    pub(crate) include_contentsize: bool,
    pub(crate) include_dictid: bool,
}

impl FrameToggles {
    /// Defaults matching the zstd-rs encoder: checksum off, magic bytes / content size / dict id on.
    pub(crate) const fn default_on() -> Self {
        Self {
            checksum: false,
            magicbytes: true,
            include_contentsize: true,
            include_dictid: true,
        }
    }
}
