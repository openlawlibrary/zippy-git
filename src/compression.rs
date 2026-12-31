//! Finding out which compressor wrote a stream, and writing the same bytes again.

pub mod blocks;
pub mod breaks;
mod candidates;
pub mod deduce;
pub mod difflib;
pub mod fit;
pub mod patch;
pub mod preflate;
pub mod profiles;
pub mod settings;
pub mod stream;
pub mod zlib;
