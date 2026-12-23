// Checksums of fn:hash (F&O 4.0 §5.7).
use super::native::Call;
use super::*;

pub(super) fn call(c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let data = match c.atomic(0) {
        None => return Ok(Sequence::empty()),
        Some(Atomic::HexBinary(b) | Atomic::Base64Binary(b)) => b.to_vec(),
        Some(a) => a.to_xpath_string().into_bytes(),
    };
    let name = c.string(1).unwrap_or_else(|| "MD5".into());
    let out = match &*name.trim().to_uppercase() {
        "MD5" => md5(data).to_vec(),
        "SHA-1" => sha1(data).to_vec(),
        "SHA-256" => sha256(data).to_vec(),
        "CRC-32" => crc32(&data).to_be_bytes().to_vec(),
        "BLAKE3" => blake3(&data).to_vec(),
        _ => {
            return Err(Error::new(
                ErrorCode::Foha0001,
                format!("unknown hash algorithm '{name}'"),
            ));
        }
    };
    Ok(Sequence::from(Atomic::HexBinary(out.into())))
}

/// Adds the padding and length of the MD4 family.
fn pad(mut data: Vec<u8>, big: bool) -> Vec<u8> {
    let bits = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(if big { bits.to_be_bytes() } else { bits.to_le_bytes() });
    data
}

fn word(b: &[u8], i: usize) -> [u8; 4] {
    [b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]
}

/// The first 32 bits of the fraction of the square (or cube) root of
/// `n`, by integer search.
fn root(n: u32, cube: bool) -> u32 {
    // floor(root(n) * 2^32), then its low half.
    let (mut lo, mut hi) = (0u128, 1u128 << 37);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        let below = if cube {
            // mid^3 <= n * 2^96, which fits in 128 bits.
            mid.checked_mul(mid)
                .and_then(|s| s.checked_mul(mid))
                .is_some_and(|c| c <= u128::from(n) << 96)
        } else {
            mid * mid <= u128::from(n) << 64
        };
        if below { lo = mid } else { hi = mid }
    }
    lo as u32
}

fn primes() -> impl Iterator<Item = u32> {
    (2..).filter(|n| (2..*n).take_while(|d| d * d <= *n).all(|d| n % d != 0))
}

fn md5(data: Vec<u8>) -> [u8; 16] {
    const S: [[u32; 4]; 4] =
        [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf,
        0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af,
        0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e,
        0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6,
        0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8,
        0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039,
        0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97,
        0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d,
        0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in pad(data, false).chunks_exact(64) {
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a
                .wrapping_add(f)
                .wrapping_add(K[i])
                .wrapping_add(u32::from_le_bytes(word(block, g)));
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum.rotate_left(S[i / 16][i % 4]));
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_le_bytes());
    }
    out
}

fn sha1(data: Vec<u8>) -> [u8; 20] {
    let mut h =
        [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in pad(data, true).chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..80 {
            w[i] = if i < 16 {
                u32::from_be_bytes(word(block, i))
            } else {
                (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1)
            };
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5a827999u32),
                1 => (b ^ c ^ d, 0x6ed9eba1),
                2 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*w);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_be_bytes());
    }
    out
}

fn sha256(data: Vec<u8>) -> [u8; 32] {
    let k: Vec<u32> = primes().take(64).map(|p| root(p, true)).collect();
    let mut h = [0u32; 8];
    for (h, p) in h.iter_mut().zip(primes()) {
        *h = root(p, false);
    }
    for block in pad(data, true).chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..64 {
            w[i] = if i < 16 {
                u32::from_be_bytes(word(block, i))
            } else {
                let (x, y) = (w[i - 15], w[i - 2]);
                let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
                let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
                w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1)
            };
        }
        let mut v = h;
        for i in 0..64 {
            let [a, b, c, d, e, f, g, last] = v;
            let s1 =
                e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = last
                .wrapping_add(s1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(k[i])
                .wrapping_add(w[i]);
            let s0 =
                a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (h, v) in h.iter_mut().zip(v) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 32];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_be_bytes());
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for b in data {
        crc ^= u32::from(*b);
        for _ in 0..8 {
            let low = crc & 1;
            crc >>= 1;
            if low == 1 {
                crc ^= 0xedb88320;
            }
        }
    }
    !crc
}

const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
    0x1f83d9ab, 0x5be0cd19,
];
const CHUNK_START: u32 = 1;
const CHUNK_END: u32 = 2;
const PARENT: u32 = 4;
const ROOT: u32 = 8;

fn compress(
    cv: &[u32; 8],
    block: &[u32; 16],
    counter: u64,
    len: u32,
    flags: u32,
) -> [u32; 8] {
    const ORDER: [usize; 16] =
        [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];
    const QUARTERS: [[usize; 4]; 8] = [
        [0, 4, 8, 12],
        [1, 5, 9, 13],
        [2, 6, 10, 14],
        [3, 7, 11, 15],
        [0, 5, 10, 15],
        [1, 6, 11, 12],
        [2, 7, 8, 13],
        [3, 4, 9, 14],
    ];
    let mut s = [0u32; 16];
    s[..8].copy_from_slice(cv);
    s[8..12].copy_from_slice(&IV[..4]);
    s[12] = counter as u32;
    s[13] = (counter >> 32) as u32;
    s[14] = len;
    s[15] = flags;
    let mut m = *block;
    for _ in 0..7 {
        for (i, [a, b, c, d]) in QUARTERS.into_iter().enumerate() {
            for (x, r1, r2) in [(m[2 * i], 16, 12), (m[2 * i + 1], 8, 7)] {
                s[a] = s[a].wrapping_add(s[b]).wrapping_add(x);
                s[d] = (s[d] ^ s[a]).rotate_right(r1);
                s[c] = s[c].wrapping_add(s[d]);
                s[b] = (s[b] ^ s[c]).rotate_right(r2);
            }
        }
        m = ORDER.map(|i| m[i]);
    }
    core::array::from_fn(|i| s[i] ^ s[i + 8])
}

fn words(bytes: &[u8]) -> [u32; 16] {
    let mut full = [0u8; 64];
    full[..bytes.len()].copy_from_slice(bytes);
    core::array::from_fn(|i| u32::from_le_bytes(word(&full, i)))
}

/// The chaining value of a subtree that starts at chunk `at`.
fn tree(data: &[u8], at: u64, root: u32) -> [u32; 8] {
    if data.len() <= 1024 {
        let mut cv = IV;
        let last = data.len().saturating_sub(1) / 64;
        for i in 0..=last {
            let block = &data[i * 64..data.len().min(i * 64 + 64)];
            let mut flags = if i == 0 { CHUNK_START } else { 0 };
            if i == last {
                flags |= CHUNK_END | root;
            }
            let len = block.len() as u32;
            cv = compress(&cv, &words(block), at, len, flags);
        }
        return cv;
    }
    // The left side has the largest power of two of whole chunks that
    // leaves something for the right.
    let chunks = data.len().div_ceil(1024);
    let left = chunks.next_power_of_two() / 2;
    let (l, r) = data.split_at(left * 1024);
    let mut block = [0u32; 16];
    block[..8].copy_from_slice(&tree(l, at, 0));
    block[8..].copy_from_slice(&tree(r, at + left as u64, 0));
    compress(&IV, &block, 0, 64, PARENT | root)
}

fn blake3(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    for (o, h) in out.chunks_exact_mut(4).zip(tree(data, 0, ROOT)) {
        o.copy_from_slice(&h.to_le_bytes());
    }
    out
}
