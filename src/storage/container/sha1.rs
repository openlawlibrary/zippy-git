//! Plain SHA-1, to name a ref after an address.

use crate::num::to_u64;
use crate::util;

/// The SHA-1 of `data` in hex digits.
pub fn sha1_hex(data: &[u8]) -> String {
    // git2 hashes blobs with a header; this is plain SHA-1 for a ref name.
    let mut hasher = Sha1::new();
    hasher.update(data);
    util::hex(&hasher.finalize())
}

/// Minimal SHA-1 (for `tracking_ref`'s stable names of bare URLs only).
struct Sha1 {
    /// the digest of the blocks done so far
    state: [u32; 5],
    /// the message; it is short, so all of it is kept until the end
    buf: Vec<u8>,
    /// bytes in the message
    len: u64,
}

impl Sha1 {
    /// The state every SHA-1 starts from.
    fn new() -> Self {
        Sha1 { state: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0], buf: Vec::new(), len: 0 }
    }
    /// Add bytes to the message.
    fn update(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        self.len += to_u64(bytes.len());
    }
    /// The digest: the message is padded to whole blocks, and each is mixed in.
    #[expect(clippy::indexing_slicing, reason = "`i` runs from 16 to 79 in an array of 80")]
    #[expect(clippy::min_ident_chars, clippy::many_single_char_names, reason = "The names that FIPS 180-4 uses")]
    fn finalize(mut self) -> [u8; 20] {
        let bits = self.len * 8;
        self.buf.push(0x80);
        while self.buf.len() % 64 != 56 {
            self.buf.push(0);
        }
        self.buf.extend_from_slice(&bits.to_be_bytes());
        for block in self.buf.chunks(64) {
            let mut w = [0_u32; 80];
            for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
                *word = u32::from_be_bytes(*bytes);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = self.state;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                    _ => (b ^ c ^ d, 0xCA62_C1D6),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = t;
            }
            for (word, added) in self.state.iter_mut().zip([a, b, c, d, e]) {
                *word = word.wrapping_add(added);
            }
        }
        let mut out = [0_u8; 20];
        for (place, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *place = word.to_be_bytes();
        }
        out
    }
}
