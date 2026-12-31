//! The places where a compressor with a profile was interrupted.

/// Where a compressor was interrupted, as offsets in the plain bytes. The
/// lists are never empty: without an offset it is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Breaks {
    /// Nowhere: the part was compressed in one go.
    #[default]
    None,
    /// A full flush at each offset, as Word makes them.
    FullFlushes(Vec<u64>),
    /// A block was cut early at each offset.
    BlockEnds(Vec<u64>),
}

impl Breaks {
    /// Full flushes at `offsets`, if there are any.
    pub fn full_flushes(offsets: Vec<u64>) -> Self {
        if offsets.is_empty() { Breaks::None } else { Breaks::FullFlushes(offsets) }
    }

    /// Blocks cut early at `offsets`, if there are any.
    pub fn block_ends(offsets: Vec<u64>) -> Self {
        if offsets.is_empty() { Breaks::None } else { Breaks::BlockEnds(offsets) }
    }
}
