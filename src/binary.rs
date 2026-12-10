//! Little-endian cursor. Every O2Jam integer is LE; nothing is aligned.

use crate::error::{parse_err, Result};
use std::sync::atomic::{AtomicU8, Ordering};

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn at(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return Err(parse_err(format!(
                "seek past end of buffer: {pos} > {}",
                self.data.len()
            )));
        }
        self.pos = pos;
        Ok(())
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.seek(self.pos.saturating_add(n))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| {
                parse_err(format!(
                    "truncated read: need {n} bytes at {}, have {}",
                    self.pos,
                    self.remaining()
                ))
            })?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        self.take(n)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

/// Text encoding for OJN/OJM string fields. Process-wide because the parser is
/// called from many places (header, sample names, cover names) and all of them
/// belong to the same song library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Auto,
    Utf8,
    Gbk,
    EucKr,
    Big5,
    ShiftJis,
    Latin1,
}

impl TextEncoding {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().replace(['_', '-'], "").as_str() {
            "auto" => Some(Self::Auto),
            "utf8" => Some(Self::Utf8),
            "gbk" | "gb2312" | "cp936" => Some(Self::Gbk),
            "euckr" | "cp949" => Some(Self::EucKr),
            "big5" | "cp950" => Some(Self::Big5),
            "shiftjis" | "sjis" => Some(Self::ShiftJis),
            "latin1" => Some(Self::Latin1),
            _ => None,
        }
    }
}

static TEXT_ENCODING: AtomicU8 = AtomicU8::new(0); // TextEncoding::Auto

pub fn set_text_encoding(enc: TextEncoding) {
    TEXT_ENCODING.store(enc as u8, Ordering::Relaxed);
}

fn current_encoding() -> TextEncoding {
    match TEXT_ENCODING.load(Ordering::Relaxed) {
        1 => TextEncoding::Utf8,
        2 => TextEncoding::Gbk,
        3 => TextEncoding::EucKr,
        4 => TextEncoding::Big5,
        5 => TextEncoding::ShiftJis,
        6 => TextEncoding::Latin1,
        _ => TextEncoding::Auto,
    }
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}
fn is_hangul(c: char) -> bool {
    ('\u{ac00}'..='\u{d7a3}').contains(&c)
        || ('\u{1100}'..='\u{11ff}').contains(&c)
        || ('\u{3130}'..='\u{318f}').contains(&c)
}
fn is_kana(c: char) -> bool {
    ('\u{3040}'..='\u{30ff}').contains(&c)
}

/// A real DBCS string is one script. Hangul mixed with Han (or kana mixed with
/// Han) is the signature of decoding Chinese bytes as EUC-KR: EUC-KR happily
/// accepts the bytes, so `had_errors` alone cannot catch it.
fn mixed_scripts(s: &str) -> bool {
    let (mut han, mut hangul, mut kana) = (false, false, false);
    for c in s.chars() {
        han |= is_han(c);
        hangul |= is_hangul(c);
        kana |= is_kana(c);
    }
    (han && hangul) || (han && kana)
}

fn score(s: &str) -> i32 {
    let (mut han, mut hangul, mut kana, mut ascii, mut other) = (0, 0, 0, 0, 0);
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            ascii += 1;
        } else if is_han(c) {
            han += 1;
        } else if is_hangul(c) {
            hangul += 1;
        } else if is_kana(c) {
            kana += 1;
        } else if ('\u{3000}'..='\u{303f}').contains(&c)
            || ('\u{ff01}'..='\u{ff60}').contains(&c)
        {
            ascii += 1; // CJK punctuation is neutral, like ASCII
        } else {
            other += 1;
        }
    }
    let scripts = [han > 0, hangul > 0, kana > 0]
        .into_iter()
        .filter(|&x| x)
        .count() as i32;
    let mut v = 3 * (han + hangul + kana) + ascii - 8 * other;
    if scripts > 1 {
        v -= 40 * (scripts - 1);
    }
    v
}

fn latin1(raw: &[u8]) -> String {
    raw.iter().map(|&b| char::from(b)).collect::<String>().trim().to_string()
}

fn decode_with(enc: &'static encoding_rs::Encoding, raw: &[u8]) -> Option<String> {
    let (text, _, had_errors) = enc.decode(raw);
    if had_errors {
        return None;
    }
    Some(text.trim().to_string())
}

/// OJN/OJM string fields are NUL-padded. Charts in the wild are mostly EUC-KR
/// (Korean) or GBK (Chinese), with occasional UTF-8 / Big5 / Shift-JIS.
///
/// Both DBCS encodings accept each other's bytes without reporting an error, so
/// we keep EUC-KR as the baseline (legacy behaviour, correct for Korean songs)
/// and only re-evaluate when its output mixes Hangul with Han -- the tell-tale
/// of Chinese bytes. `--encoding` overrides the guess for mixed libraries.
pub fn decode_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = &bytes[..end];
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).trim().to_string();
    }

    let forced = current_encoding();
    if forced != TextEncoding::Auto {
        return match forced {
            TextEncoding::Utf8 => std::str::from_utf8(raw)
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| latin1(raw)),
            TextEncoding::Gbk => decode_with(encoding_rs::GBK, raw).unwrap_or_else(|| latin1(raw)),
            TextEncoding::EucKr => {
                decode_with(encoding_rs::EUC_KR, raw).unwrap_or_else(|| latin1(raw))
            }
            TextEncoding::Big5 => decode_with(encoding_rs::BIG5, raw).unwrap_or_else(|| latin1(raw)),
            TextEncoding::ShiftJis => {
                decode_with(encoding_rs::SHIFT_JIS, raw).unwrap_or_else(|| latin1(raw))
            }
            TextEncoding::Latin1 => latin1(raw),
            TextEncoding::Auto => unreachable!(),
        };
    }

    if let Ok(s) = std::str::from_utf8(raw) {
        return s.trim().to_string();
    }

    let kr = decode_with(encoding_rs::EUC_KR, raw).unwrap_or_else(|| latin1(raw));
    if !mixed_scripts(&kr) {
        return kr;
    }

    // Suspicious baseline: score the alternatives. Strict `>` keeps the first
    // candidate on a tie, which resolves GBK-vs-Big5 in favour of GBK.
    let mut best = (score(&kr), kr);
    for enc in [
        encoding_rs::GBK,
        encoding_rs::BIG5,
        encoding_rs::SHIFT_JIS,
        encoding_rs::EUC_KR,
    ] {
        if let Some(s) = decode_with(enc, raw) {
            let sc = score(&s);
            if sc > best.0 {
                best = (sc, s);
            }
        }
    }
    if best.0 <= 0 {
        latin1(raw)
    } else {
        best.1
    }
}
