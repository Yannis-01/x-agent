use sha1::{Digest, Sha1};
use sha2::Sha256;

/// Hash version used when a rule does not select one (detailed design §5).
pub const DEFAULT_HASH_VERSION: u32 = 2;

/// Hash `seed.attribute` into `[0, 1)` for rollout and experiment allocation.
///
/// Version 1 is SHA-1 over the first four bytes; version 2 is SHA-256 folded with FNV-1a
/// (detailed design §5.1–5.2). The result is strictly below 1.
pub fn hash_bucket(seed: &str, attribute: &str, version: Option<u32>) -> f64 {
    let input = format!("{seed}.{attribute}");
    if version.unwrap_or(DEFAULT_HASH_VERSION) == 1 {
        let digest = Sha1::digest(input.as_bytes());
        // PANIC-SAFETY: a SHA-1 digest is 20 bytes, so its first four bytes always convert.
        let prefix = u32::from_be_bytes(digest[..4].try_into().expect("four hash bytes"));
        return f64::from(prefix) / 4_294_967_296.0;
    }

    let digest = Sha256::digest(input.as_bytes());
    // FNV-1a is a checksum: wrapping multiplication is the specified semantics (§5.3).
    let hash = digest[..8]
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    let high = f64::from((hash >> 32_u64) as u32);
    let low = f64::from(hash as u32);
    (high / 4_294_967_296.0 + low / 18_446_744_073_709_551_616.0).min(1.0_f64.next_down())
}
