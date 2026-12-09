//! Source 2 `RERL` resource_id hash (`MurmurHash64B`, seed `0xEDABCDEF`).
//! Verified against Deadlock `resourcesystem.dll!0x37a75` and stock `nano.vmdl_c`.

pub const RERL_HASH_SEED: u32 = 0xEDABCDEF;

/// Computes Valve's Source 2 `RERL` 64-bit resource ID for a logical resource path
/// (normalized lowercase forward slashes, without the `_c` compiled suffix).
pub fn resource_id_hash(path: &str) -> u64 {
    murmurhash64b(path.as_bytes(), RERL_HASH_SEED)
}

/// Standard 64-bit MurmurHash64B (Austin Appleby, little-endian).
pub fn murmurhash64b(data: &[u8], seed: u32) -> u64 {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;

    let mut len = data.len();
    let mut h1: u32 = seed ^ (len as u32);
    let mut h2: u32 = 0;
    let mut i = 0usize;

    while len >= 8 {
        let mut k1 = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        k1 = k1.wrapping_mul(M);
        k1 ^= k1 >> R;
        k1 = k1.wrapping_mul(M);
        h1 = h1.wrapping_mul(M);
        h1 ^= k1;
        len -= 4;
        i += 4;

        let mut k2 = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        k2 = k2.wrapping_mul(M);
        k2 ^= k2 >> R;
        k2 = k2.wrapping_mul(M);
        h2 = h2.wrapping_mul(M);
        h2 ^= k2;
        len -= 4;
        i += 4;
    }

    if len >= 4 {
        let mut k1 = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        k1 = k1.wrapping_mul(M);
        k1 ^= k1 >> R;
        k1 = k1.wrapping_mul(M);
        h1 = h1.wrapping_mul(M);
        h1 ^= k1;
        len -= 4;
        i += 4;
    }

    match len {
        3 => {
            h2 ^= (data[i + 2] as u32) << 16;
            h2 ^= (data[i + 1] as u32) << 8;
            h2 ^= data[i] as u32;
            h2 = h2.wrapping_mul(M);
        }
        2 => {
            h2 ^= (data[i + 1] as u32) << 8;
            h2 ^= data[i] as u32;
            h2 = h2.wrapping_mul(M);
        }
        1 => {
            h2 ^= data[i] as u32;
            h2 = h2.wrapping_mul(M);
        }
        _ => {}
    }

    h1 ^= h2 >> 18;
    h1 = h1.wrapping_mul(M);
    h2 ^= h1 >> 22;
    h2 = h2.wrapping_mul(M);
    h1 ^= h2 >> 17;
    h1 = h1.wrapping_mul(M);
    h2 ^= h1 >> 19;
    h2 = h2.wrapping_mul(M);

    ((h1 as u64) << 32) | (h2 as u64)
}
