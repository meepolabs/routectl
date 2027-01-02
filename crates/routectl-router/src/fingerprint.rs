//! Stable 64-bit fingerprint over canonical bytes.
//!
//! Unsalted, so equal bytes hash equally in every process. A caller-controlled
//! value headed for a log line goes through [`crate::log_hash`] instead.

/// FNV-1a 64-bit offset basis and prime. Inline implementation avoids a
/// new crate dep; FNV is stable across Rust toolchain versions (unlike
/// `std::collections::hash_map::DefaultHasher`, whose output is explicitly
/// not guaranteed stable across versions or compilations).
const FNV_OFFSET_BASIS: u64 = 14695981039346656037;
const FNV_PRIME: u64 = 1099511628211;

/// Compute an FNV-1a 64-bit hash of an arbitrary byte slice.
#[must_use]
pub fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Published FNV-1a 64-bit test vectors.
    #[test]
    fn fnv1a_hash_matches_the_published_vectors() {
        let vectors: [(&[u8], u64); 2] =
            [(b"", 0xcbf2_9ce4_8422_2325), (b"a", 0xaf63_dc4c_8601_ec8c)];
        for (input, expected) in vectors {
            assert_eq!(fnv1a_hash(input), expected, "input: {input:?}");
        }
    }
}
