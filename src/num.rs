//! Whole numbers from one size to another. A number that does not fit becomes
//! the largest one that does, never a smaller one with its first digits lost:
//! a limit it is compared with then still holds.

/// One conversion function per target type.
macro_rules! conversions {
    ($($name:ident: $to:ty),*) => {$(
        #[doc = concat!("`n` as ", stringify!($to), ", or the largest one.")]
        pub fn $name<T: TryInto<$to>>(n: T) -> $to {
            n.try_into().unwrap_or(<$to>::MAX)
        }
    )*};
}

conversions!(to_u16: u16, to_u32: u32, to_u64: u64, to_usize: usize, to_i32: i32, to_i64: i64);

#[cfg(test)]
mod tests;
