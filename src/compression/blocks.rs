//! Where the blocks of a deflate stream end, and which of them are empty:
//! the marks that flushes leave.

use std::collections::BTreeMap;

use crate::compression::zlib::scan_boundaries;
use crate::util::Result;

/// The block ends of a stream, as offsets in the plain bytes.
pub struct BlockEnds {
    /// How many blocks end at each offset.
    count: BTreeMap<u64, usize>,
    /// The length of the plain bytes.
    unpacked: u64,
}

/// The places with empty blocks, which only flushes leave.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EmptyBlocks {
    /// There is one, anywhere.
    pub any: bool,
    /// The offsets of those before the end of the data, each once.
    pub inside: Vec<u64>,
}

impl BlockEnds {
    /// Reads them from a stream that unpacks to `unpacked` bytes.
    pub fn scan(comp: &[u8], unpacked: u64) -> Result<BlockEnds> {
        let mut count = BTreeMap::new();
        for offset in scan_boundaries(comp, unpacked)? {
            *count.entry(offset).or_default() += 1;
        }
        Ok(BlockEnds { count, unpacked })
    }

    /// Every offset before the end of the data, each once. 0 is one of them
    /// when the stream starts with an empty block.
    pub fn inside(&self) -> Vec<u64> {
        self.count.range(..self.unpacked).map(|(&offset, _)| offset).collect()
    }

    /// How many empty blocks there are at an offset before the end of the data.
    pub fn empty_inside(&self) -> BTreeMap<u64, usize> {
        self.count
            .range(..self.unpacked)
            // where data ends a block, one of the ends there is that block's; at 0 all are empty blocks
            .map(|(&offset, &ends)| (offset, if offset == 0 { ends } else { ends - 1 }))
            .filter(|&(_, empty)| empty > 0)
            .collect()
    }

    /// How many empty blocks there are after all the data, the one that ends the stream included.
    pub fn empty_at_end(&self) -> usize {
        self.count.get(&self.unpacked).map_or(0, |ends| ends - 1)
    }

    /// The places where more than one block ends.
    pub fn repeated(&self) -> EmptyBlocks {
        let mut inside: Vec<u64> =
            self.count.iter().filter(|(_, ends)| **ends > 1).map(|(&offset, _)| offset).collect();
        let any = !inside.is_empty();
        inside.retain(|&offset| offset != self.unpacked);
        EmptyBlocks { any, inside }
    }
}

#[cfg(test)]
mod tests;
