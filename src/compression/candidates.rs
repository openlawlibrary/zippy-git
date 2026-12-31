//! The settings the search tries, and in what order. Of equally good ones the
//! first wins, so the order is part of what a pointer means.

use crate::compression::settings::{Engine, Settings};

/// The engines, in the order in which the search tries them.
const CANONICAL_ENGINES: [Engine; 2] = [Engine::Zlib, Engine::Ng];
/// Compression levels in search order: the default one first, then the usual others.
const CANONICAL_LEVELS: [i32; 10] = [6, 1, 9, 5, 4, 3, 2, 7, 8, 0];
/// zlib's memLevel in search order; it decides after how many symbols a block ends.
const CANONICAL_MEMLEVELS: [i32; 9] = [8, 9, 7, 6, 5, 4, 3, 2, 1];
/// Window sizes in search order, as powers of two.
const CANONICAL_WBITS: [i32; 7] = [15, 14, 13, 12, 11, 10, 9];
/// zlib's strategy numbers in search order: default, filtered, fixed codes, Huffman only, run lengths.
const CANONICAL_STRATEGIES: [i32; 5] = [0, 1, 4, 2, 3];

/// The smallest window that reaches over the whole part: larger ones write the same stream.
fn effective_wbits(unpacked: usize) -> i32 {
    for wbits in 9..16 {
        if unpacked + 262 <= (1_usize << wbits) {
            return wbits;
        }
    }
    15
}

/// Whether these settings can write what no others in the list do.
fn worth_trying(settings: &Settings) -> bool {
    let &Settings { engine, level, memlevel: _, wbits, strategy } = settings;
    match strategy {
        // fixed for every level and window: Huffman codes only, and run lengths
        2 | 3 => level == 6 && wbits == 15,
        // zlib's fast levels do not look at "filtered"
        1 => level != 0 && (engine == Engine::Ng || level >= 4),
        // level 0 stores only
        _ => level != 0 || strategy == 0,
    }
}

/// Every parameter set worth trying, in canonical order.
pub fn candidates(unpacked: usize) -> Vec<Settings> {
    let whole = effective_wbits(unpacked);
    let mut all = Vec::new();
    for engine in CANONICAL_ENGINES {
        for strategy in CANONICAL_STRATEGIES {
            for level in CANONICAL_LEVELS {
                for memlevel in CANONICAL_MEMLEVELS {
                    all.extend(CANONICAL_WBITS.map(|wbits| Settings { engine, level, memlevel, wbits, strategy }));
                }
            }
        }
    }
    all.retain(|settings| (settings.wbits == 15 || settings.wbits < whole) && worth_trying(settings));
    all
}

#[cfg(test)]
mod tests;
