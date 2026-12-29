//! Finding out which compressor wrote a stream, and writing the same bytes again.

pub mod breaks;
pub mod deduce;
pub mod difflib;
pub mod othermethods;
pub mod patch;
pub mod preflate;
pub mod profiles;
pub mod zlib;
