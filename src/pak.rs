//! Direct XIP2 (`.pak`) archive reading, as O2Mania 1.4.2 does.
//!
//! The original client keeps its DJMAX Online data in `%s%s.pak` /
//! `%s%s_%04d.pak` containers and never unpacks them to disk: `0x412e40`
//! (`OpenPak`) reads the `XIP2` header, `0x4130e0` decrypts one 0x11c-byte
//! file descriptor, and the embedded code blob at `0x1536c0` performs the
//! LZO1X decompression. This module reproduces that pipeline in pure Rust so
//! `.pt` charts, `Song/<Tag>SND/*.ogg` keysounds and Eyecatch images can be
//! read straight out of the paks.
//!
//! Layout (cross-checked against the original's resource tables and the
//! community's reverse-engineering notes):
//!
//! ```text
//! header 0x18 bytes: "XIP2", scattered offset/skip fields
//!   secretA        24 encrypted bytes at a scattered offset -> 12 plain bytes:
//!                  <H I I B B> (_, first file offset, file count, checksum, _)
//! per file:        0x11c XOR-masked descriptor, then 8 shuffled size bytes,
//!                  RSA-like encrypted chunk, remaining compressed bytes
//! descriptor:      file block size, uncompressed size, name (0x104),
//!                  crc32, cryptKeyIndex
//! ```
//!
//! The key tables under `assets/xip2/` are byte-for-byte the ones the
//! original loads from its PE resources at `0x412cf0`: resource 359 segments
//! 1/2 are `key1a` / `key1b` (256 little-endian u64 each), resource 227 is the
//! 256-byte Shift-JIS "Japanese text" XOR mask, resource 362 the permuted
//! CRC32 table used for `.ini` / `.crc` text, and resource 366 the plain CRC32
//! table. They are format constants, not executable code.
//!
//! Archives from the post-2008 private-server revival ("XIP2 alt") use the
//! same modulus table and the same encryption exponent as the official one,
//! but with the key roles swapped and the 256 entries permuted: for alt index
//! `k`, `key1a_alt[k] = key1a[perm[k]]` and `key1b_alt[k] = key1b[perm[k]]^-1
//! mod lambda(key1a[perm[k]])`. `alt_perm.bin` records the recovered
//! permutation; `key1a_alt.bin` / `key1b_alt.bin` are the resulting tables.
//! `PakVariant` is detected from secretA, so callers need no extra flags.

use crate::error::{parse_err, Error, Result};
use std::path::Path;

const KEY1A: &[u8] = include_bytes!("../assets/xip2/key1a.bin");
const KEY1B: &[u8] = include_bytes!("../assets/xip2/key1b.bin");
const KEY1A_ALT: &[u8] = include_bytes!("../assets/xip2/key1a_alt.bin");
const KEY1B_ALT: &[u8] = include_bytes!("../assets/xip2/key1b_alt.bin");
const JAP_XOR: &[u8] = include_bytes!("../assets/xip2/jap_xor.bin");
const TXT_KEY: &[u8] = include_bytes!("../assets/xip2/txt_key.bin");
const CRC32_TABLE: &[u8] = include_bytes!("../assets/xip2/crc32.bin");

pub const HEADER_SIZE: usize = 0x18;
pub const FILE_HEADER_LENGTH: usize = 0x11c;
const FILE_NAME_LENGTH: usize = 0x104;
const MASKED_CONFIG: &[&str] = &[".ini", ".crc", ".cvs", ".vgi", ".gsi", ".txt", ".gds"];
const MASKED_VISUAL: &[&str] = &[".vci", ".vce", ".vc"];

fn u16le(d: &[u8], p: usize) -> u32 {
    u16::from_le_bytes([d[p], d[p + 1]]) as u32
}
fn u32le(d: &[u8], p: usize) -> u32 {
    u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]])
}
fn u64le(d: &[u8], p: usize) -> u64 {
    u64::from_le_bytes([
        d[p], d[p + 1], d[p + 2], d[p + 3], d[p + 4], d[p + 5], d[p + 6], d[p + 7],
    ])
}
fn slice(d: &[u8], p: usize, n: usize) -> Result<&[u8]> {
    d.get(p..p.saturating_add(n))
        .ok_or_else(|| parse_err("PAK 数据被截断"))
}

/// (b * e) mod m by double-and-add. Mirrors the original's 64-bit helpers
/// at `0xeaf60` (`xipRsa2`): all arithmetic wraps at 2^64 before the modulus.
#[doc(hidden)]
pub fn mul_mod(mut b: u64, mut e: u64, m: u64) -> u64 {
    if m == 0 {
        return 0;
    }
    let mut out: u64 = 0;
    while e != 0 {
        if e & 1 == 1 {
            out = b.wrapping_add(out) % m;
        }
        b = b.wrapping_mul(2) % m;
        e >>= 1;
    }
    out
}

/// x^k2 mod k1 by square-and-multiply (`0xeb090` / `xipRsa1`).
#[doc(hidden)]
pub fn pow_mod(mut x: u64, mut k2: u64, k1: u64) -> u64 {
    if k1 == 0 {
        return 0;
    }
    let mut out: u64 = 1;
    while k2 != 0 {
        if k2 & 1 == 1 {
            out = mul_mod(out, x, k1);
        }
        x = mul_mod(x, x, k1);
        k2 >>= 1;
    }
    out
}

/// Which of the two recovered key tables an archive uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PakVariant {
    /// Official-era XIP2 (O2Mania 1.4.2's own resources).
    Official,
    /// Post-2008 revival / private-server XIP2 alt.
    Alt,
}

/// Decrypt 8-byte input blocks into 4-byte output blocks. `key_index` walks
/// the 256-entry key tables, wrapping exactly like the original (`0x412fe0`'s
/// `add $1,%cl` on a byte).
#[doc(hidden)]
pub fn xip_rsa_decrypt(input: &[u8], key_index: u8) -> Result<Vec<u8>> {
    xip_rsa_decrypt_variant(input, key_index, PakVariant::Official)
}

/// Same walk, with the table selected by variant (detected from secretA).
#[doc(hidden)]
pub fn xip_rsa_decrypt_variant(input: &[u8], key_index: u8, variant: PakVariant) -> Result<Vec<u8>> {
    if input.len() % 8 != 0 {
        return Err(parse_err("PAK RSA 块长度无效"));
    }
    let (ka, kb) = match variant {
        PakVariant::Official => (KEY1A, KEY1B),
        PakVariant::Alt => (KEY1A_ALT, KEY1B_ALT),
    };
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut idx = key_index as usize;
    for i in 0..input.len() / 8 {
        let x = u64le(input, i * 8);
        let k1 = u64le(ka, idx * 8);
        let k2 = u64le(kb, idx * 8);
        let v = pow_mod(x, k2, k1) as u32;
        out.extend_from_slice(&v.to_le_bytes());
        idx = (idx + 1) % 256;
    }
    Ok(out)
}

/// `etcXorers.checksumA`: a cheap integrity byte over the two header fields.
fn checksum_a_ok(a: u32, b: u32, c: u8) -> bool {
    let b = if c == 0 { b ^ 1 } else { b };
    ((a.wrapping_mul(b)) & 0xff) as u8 == c
}

fn jap_unxor(input: &[u8], key_offset: usize) -> Vec<u8> {
    let mut k = key_offset & 255;
    input
        .iter()
        .map(|&b| {
            let v = b ^ JAP_XOR[k];
            k = (k + 1) & 255;
            v
        })
        .collect()
}

fn crc32(data: &[u8]) -> u32 {
    let mut c: u32 = 0xffff_ffff;
    for &b in data {
        let i = ((c ^ b as u32) & 0xff) as usize;
        c = (c >> 8) ^ u32le(CRC32_TABLE, i * 4);
    }
    !c
}

/// The `.ini` / `.crc` text unmask (`0x412b10`): subtract a permuted CRC32
/// table entry from each little-endian u32, starting at `len % 256`.
fn unmask_txt(data: &mut [u8]) {
    let key_offset = data.len() % 256;
    let full = data.len() / 4;
    for i in 0..full {
        let k = (key_offset + i) % 256;
        let v = u32le(data, i * 4).wrapping_sub(u32le(TXT_KEY, k * 4));
        data[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// `.vci` / `.vce` / `.vc` visual clips get one more XOR stream, applied from
/// byte 8 (`0x412ac0`, starting at table index 0xed).
fn unxor_visual_clip(data: &mut [u8], vc: bool) {
    let start = 0xed + if vc { 9 } else { 0 };
    for i in 8..data.len() {
        let k = (start + i - 8) & 255;
        data[i] ^= CRC32_TABLE[k * 4];
    }
}

fn decode_name(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let bytes = &raw[..end];
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    // The original tries Shift-JIS then EUC-KR for non-ASCII names.
    for enc in [encoding_rs::SHIFT_JIS, encoding_rs::EUC_KR] {
        let (s, _, bad) = enc.decode(bytes);
        if !bad {
            return s.into_owned();
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// LZO1X block decompressor, matching the original's embedded decoder at
/// `0x1536c0` (the 0x11 / 0x10 / 0x40 / 0x20 branches, the 0x4000 distance
/// bias and the `m_pos == op` end marker). Output size comes from the file
/// descriptor, so the destination is allocated once.
fn lzo1x_decompress(src: &[u8], out_len: usize) -> Result<Vec<u8>> {
    let mut ip = 0usize;
    let mut op = 0usize;
    let mut out = vec![0u8; out_len];
    let take = |ip: &mut usize| -> Result<u8> {
        let b = *src.get(*ip).ok_or_else(|| parse_err("LZO1X 输入被截断"))?;
        *ip += 1;
        Ok(b)
    };
    let copy_lit = |ip: &mut usize, op: &mut usize, out: &mut Vec<u8>, mut n: usize| -> Result<()> {
        if *op + n > out.len() || *ip + n > src.len() {
            return Err(parse_err("LZO1X 字面段越界"));
        }
        while n > 0 {
            out[*op] = src[*ip];
            *ip += 1;
            *op += 1;
            n -= 1;
        }
        Ok(())
    };
    // Copy from `m_pos` with overlap (destination may be ahead of the source).
    let copy_match = |op: &mut usize, out: &mut Vec<u8>, m_pos: usize, n: usize| -> Result<()> {
        if m_pos >= out.len() || *op + n > out.len() {
            return Err(parse_err("LZO1X 匹配段越界"));
        }
        for k in 0..n {
            out[*op + k] = out[m_pos + k];
        }
        *op += n;
        Ok(())
    };
    // Extended length: a run of 0xff-ish 0x00 bytes, then 15/31/7 + next.
    let extend = |ip: &mut usize, add: usize| -> Result<usize> {
        let mut n = 0usize;
        loop {
            let b = take(ip)? as usize;
            if b != 0 {
                return Ok(n + add + b);
            }
            n += 255;
        }
    };

    #[derive(Clone, Copy)]
    enum Stage { Literal(u32), Short(u32), Dispatch(u32), MatchDone(usize) }

    let b = take(&mut ip)? as u32;
    let mut stage = if b > 0x11 {
        copy_lit(&mut ip, &mut op, &mut out, (b - 0x11) as usize)?;
        let t = take(&mut ip)? as u32;
        if t >= 0x10 { Stage::Dispatch(t) } else { Stage::Short(t) }
    } else {
        Stage::Literal(b)
    };
    loop {
        let extra: usize;
        match stage {
            Stage::Literal(t) => {
                if t >= 0x10 {
                    stage = Stage::Dispatch(t);
                    continue;
                }
                // Literal run: length is t + 3 (t == 0 extends), matching the
                // original's "copy 4 bytes, then t-1" loop at 0x15372b.
                let n = if t == 0 { extend(&mut ip, 15)? } else { t as usize };
                copy_lit(&mut ip, &mut op, &mut out, n + 3)?;
                let t = take(&mut ip)? as u32;
                stage = if t >= 0x10 { Stage::Dispatch(t) } else { Stage::Short(t) };
                continue;
            }
            Stage::Short(t) => {
                // Short match after a literal run (0x153773). The original's
                // 0x801 bias is its 0x800-byte preset dictionary; real pak
                // streams never reach into it, so the standard -1 applies.
                let next = take(&mut ip)? as usize;
                let dist = 1 + (t as usize >> 2) + (next << 2);
                let m_pos = op.checked_sub(dist).ok_or_else(|| parse_err("LZO1X 短匹配越界"))?;
                copy_match(&mut op, &mut out, m_pos, 3)?;
                stage = Stage::MatchDone((t & 3) as usize);
                continue;
            }
            Stage::Dispatch(t) => {
                let m_pos: usize;
                let len: usize;
                let ex: usize;
                if t >= 0x40 {
                    let next = take(&mut ip)? as usize;
                    let dist = 1 + ((t >> 2) & 7) as usize + (next << 3);
                    let pos = op.checked_sub(dist).ok_or_else(|| parse_err("LZO1X 长匹配越界"))?;
                    copy_match(&mut op, &mut out, pos, (t >> 5) as usize + 1)?;
                    stage = Stage::MatchDone((t & 3) as usize);
                    continue;
                } else if t >= 0x20 {
                    let n = if t & 0x1f == 0 { extend(&mut ip, 31)? } else { (t & 0x1f) as usize };
                    if ip + 2 > src.len() { return Err(parse_err("LZO1X 距离被截断")); }
                    let raw = u16le(src, ip);
                    ip += 2;
                    let dist = 1 + (raw >> 2) as usize;
                    m_pos = op.checked_sub(dist).ok_or_else(|| parse_err("LZO1X 中匹配越界"))?;
                    len = n + 2;
                    ex = (raw & 3) as usize;
                } else if t >= 0x10 {
                    let n = if t & 7 == 0 { extend(&mut ip, 7)? } else { (t & 7) as usize };
                    if ip + 2 > src.len() { return Err(parse_err("LZO1X 距离被截断")); }
                    let raw = u16le(src, ip);
                    ip += 2;
                    let bias = ((t & 8) << 11) as usize; // 0 or 0x4000
                    let rel = bias + (raw >> 2) as usize;
                    if rel == 0 { break; } // m_pos == op: end marker (0x1538e4)
                    // Every 0x10..0x1f match carries the 0x4000 distance
                    // base, exactly like the original's `sub $0x4000,%edi`.
                    let pos = op.checked_sub(rel).ok_or_else(|| parse_err("LZO1X 距离匹配越界"))?;
                    m_pos = pos.checked_sub(0x4000).ok_or_else(|| parse_err("LZO1X 字典匹配越界"))?;
                    len = n + 2;
                    ex = (raw & 3) as usize;
                } else {
                    // Short match reached from dispatch (0x1538ce).
                    let next = take(&mut ip)? as usize;
                    let dist = 1 + (t as usize >> 2) + (next << 2);
                    let pos = op.checked_sub(dist).ok_or_else(|| parse_err("LZO1X 短匹配越界"))?;
                    copy_match(&mut op, &mut out, pos, 3)?;
                    stage = Stage::MatchDone((t & 3) as usize);
                    continue;
                }
                copy_match(&mut op, &mut out, m_pos, len)?;
                extra = ex;
            }
            Stage::MatchDone(ex) => extra = ex,
        }
        // Match done (0x15379e): 0..3 trailing literals, then either the
        // dispatch stage or a fresh literal run.
        if extra > 0 {
            copy_lit(&mut ip, &mut op, &mut out, extra)?;
            let t = take(&mut ip)? as u32;
            stage = Stage::Dispatch(t);
        } else {
            let t = take(&mut ip)? as u32;
            stage = Stage::Literal(t);
        }
    }
    if op != out_len {
        return Err(parse_err(format!("LZO1X 输出长度不符：{op} / {out_len}")));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct PakEntry {
    /// Name as stored in the archive (`\` separated, Shift-JIS / EUC-KR / ASCII).
    pub name: String,
    pub base: usize,
    pub block_size: usize,
    pub uncompressed_size: usize,
    pub crc32: u32,
    pub key_index: u8,
}

#[derive(Debug)]
pub struct PakArchive {
    bytes: Vec<u8>,
    pub entries: Vec<PakEntry>,
    pub variant: PakVariant,
}

impl PakArchive {
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() < HEADER_SIZE || &bytes[..4] != b"XIP2" {
            return Err(parse_err("不是 XIP2 PAK 文件"));
        }
        // Scattered header fields, exactly like `extractor.py` / `0x412e9d`.
        let offset_secret_a = (bytes[4] as u32)
            | ((bytes[6] as u32) << 8)
            | ((bytes[8] as u32) << 16)
            | ((bytes[11] as u32) << 24);
        let secret_a_skip = (bytes[9] as u32) | ((bytes[7] as u32) << 8);
        let off = offset_secret_a as usize;
        let secret = slice(&bytes, off, 24)?.to_vec();
        let plausible = |p: &[u8]| {
            u32le(p, 2) <= 0x3000 && u32le(p, 6) <= 10000 && u32le(p, 6) > 0
        };
        let official = xip_rsa_decrypt(&secret, 0x0c)?;
        let (plain, variant) = if plausible(&official) {
            (official, PakVariant::Official)
        } else {
            let alt = xip_rsa_decrypt_variant(&secret, 0x0c, PakVariant::Alt)?;
            if plausible(&alt) {
                (alt, PakVariant::Alt)
            } else {
                return Err(parse_err("PAK 密钥不匹配或目录损坏"));
            }
        };
        let file_offset = u32le(&plain, 2);
        let number_of_files = u32le(&plain, 6);
        let checksum = plain[10];
        // The original computes this byte but never rejects the archive on
        // it (real paks such as `ai.pak` legitimately carry a different
        // value). Keep it purely informational.
        let _ = checksum_a_ok(file_offset & 0xff, number_of_files & 0xff, checksum);

        let mut entries = Vec::with_capacity(number_of_files as usize);
        let mut cur = file_offset as usize;
        for i in 0..number_of_files {
            if cur as u32 == offset_secret_a {
                cur = cur.saturating_add(secret_a_skip as usize);
            }
            let masked = slice(&bytes, cur, FILE_HEADER_LENGTH)?;
            let d = jap_unxor(masked, (number_of_files - i) as usize & 255);
            let name = decode_name(slice(&d, 0x0c, FILE_NAME_LENGTH)?);
            let e = PakEntry {
                name,
                base: cur,
                block_size: u32le(&d, 0) as usize,
                uncompressed_size: u32le(&d, 4) as usize,
                crc32: u32le(&d, 0x110),
                key_index: d[0x118],
            };
            cur = cur.saturating_add(FILE_HEADER_LENGTH).saturating_add(e.block_size);
            entries.push(e);
        }
        Ok(Self { bytes, entries, variant })
    }

    /// Case- and separator-insensitive lookup. Accepts a full pak name, a
    /// path suffix (`Song/<Tag>SND/x.ogg`) or a bare file name.
    pub fn find(&self, name: &str) -> Option<&PakEntry> {
        let norm = |s: &str| s.replace('\\', "/").to_ascii_lowercase();
        let n = norm(name);
        let tail = n.rsplit('/').next().unwrap_or("");
        // Exact match wins; then a path suffix on a component boundary (so
        // `a.ogg` cannot match `.../2-clap-a.ogg`); then a bare file name.
        self.entries
            .iter()
            .find(|e| norm(&e.name) == n)
            .or_else(|| {
                self.entries.iter().find(|e| {
                    norm(&e.name)
                        .strip_suffix(n.as_str())
                        .is_some_and(|pre| pre.is_empty() || pre.ends_with('/'))
                })
            })
            .or_else(|| {
                if tail.is_empty() {
                    None
                } else {
                    self.entries.iter().find(|e| norm(&e.name).rsplit('/').next() == Some(tail))
                }
            })
    }

    /// Read one entry through the full pipeline: RSA-like crypt chunk,
    /// LZO1X decompression, then the extension-specific unmasking.
    pub fn read(&self, entry: &PakEntry) -> Result<Vec<u8>> {
        let a1 = u32le(slice(&self.bytes, entry.base + FILE_HEADER_LENGTH, 8)?, 0);
        let a2 = u32le(slice(&self.bytes, entry.base + FILE_HEADER_LENGTH, 8)?, 4);
        // Bit-shuffled sizes, per `fileBlock.py` / `0x41318a`.
        let crypt_chunk_size = (((((a2 >> 8) & 0xff) << 8 | (a1 & 0xff)) << 8
            | (a1 >> 0x18)) << 8
            | ((a1 >> 8) & 0xff)) as usize;
        let rsa_decrypted_size = (((((a1 >> 0x10) & 0xff) << 8 | (a2 >> 0x18)) << 8
            | (a2 & 0xff)) << 8
            | ((a2 >> 0x10) & 0xff)) as usize;
        if (a2 >> 16) & 3 != 0 {
            return Err(Error::Unsupported("PAK 大文件循环加密变体".into()));
        }
        let off1 = entry.base + FILE_HEADER_LENGTH + 8;
        let crypt = slice(&self.bytes, off1, rsa_decrypted_size.saturating_mul(2))?;
        let mut compressed = xip_rsa_decrypt_variant(crypt, entry.key_index, self.variant)?;
        let rest_off = off1.saturating_add(crypt_chunk_size);
        let rest_len = entry.block_size.saturating_sub(8).saturating_sub(crypt_chunk_size);
        compressed.extend_from_slice(slice(&self.bytes, rest_off, rest_len)?);
        let mut data = lzo1x_decompress(&compressed, entry.uncompressed_size)?;
        let lower = entry.name.to_ascii_lowercase();
        let masked_config = MASKED_CONFIG.iter().any(|e| lower.ends_with(e));
        // Visual clips store the CRC before their XOR stream, but the real
        // `.ini` / `.crc` entries in the revival system paks store it *after*
        // the text unmask. Try that form first, then fall back to the older
        // order (CRC of the raw decompressed bytes).
        let mut unmasked = false;
        if masked_config {
            let mut plain = data.clone();
            unmask_txt(&mut plain);
            if crc32(&plain) == entry.crc32 {
                data = plain;
                unmasked = true;
            }
        }
        if crc32(&data) != entry.crc32 {
            return Err(parse_err(format!("PAK 条目 CRC 校验失败：{}", entry.name)));
        }
        if masked_config && !unmasked {
            unmask_txt(&mut data);
        }
        if MASKED_VISUAL.iter().any(|e| lower.ends_with(e)) {
            // `.vc` starts the XOR stream 9 bytes later than `.vci` / `.vce`.
            unxor_visual_clip(&mut data, lower.ends_with(".vc"));
        }
        Ok(data)
    }

    pub fn read_named(&self, name: &str) -> Result<Vec<u8>> {
        let e = self.find(name).ok_or_else(|| parse_err(format!("PAK 内没有 {name}")))?;
        self.read(e)
    }

    /// CRC of the decompressed data before the extension-specific unmasking.
    pub fn crc_ok(&self, entry: &PakEntry, data: &[u8]) -> bool {
        crc32(data) == entry.crc32
    }

    pub fn entry_names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }
}
