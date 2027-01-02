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
/// Common Korean particles / endings as single Hangul syllables. A Chinese
/// GBK title decoded as cp949 yields a random syllable soup; hitting one of
/// these (or a word space) is strong evidence the bytes really are Korean.
fn korean_structure(s: &str) -> bool {
    const PARTICLES: &[char] = &[
        '의', '가', '은', '는', '이', '를', '와', '과', '때', '번', '들', '지', '고', '하',
        '에', '을', '도', '만', '로', '서', '며', '요', '야', '랑', '께', '부', '터',
    ];
    s.contains(' ') || s.chars().any(|c| PARTICLES.contains(&c))
}

/// Reward one coherent script, punish mixed scripts and replacement/control
/// characters.
///
/// Japanese (Han+Kana) and Korean (Han+Hangul) titles are *legitimate* mixed
/// scripts, so the mix penalty must not apply when the candidate's own script
/// is present. Otherwise GBK mis-decodes Shift-JIS/EUC-KR bytes into a clean
/// run of Han characters and wins by avoiding the penalty.
///
/// Kana is decisive evidence for Shift-JIS *when the bytes are Shift-JIS*,
/// but GBK has its own kana block (GB2312 0xA4/0xA5 rows), so a Chinese-
/// archived Japanese title encoded in GBK legitimately decodes to Han+Kana.
/// Treating that as mojibake (a mix penalty plus a per-kana penalty) lets the
/// EUC-KR candidate win: cp949 maps those same 0xA4/0xA5 bytes to KS X 1001
/// compatibility jamo, producing a meaningless Hangul run such as
/// "1/3ㅞ펱헙ㅚ먁헙" for GBK "1/3の純情な感情". That is the "Japanese titles
/// shown as Korean" bug.
///
/// Hangul is NOT decisive for EUC-KR: cp949's KS X 1001 Hangul block
/// (lead 0xB0..0xC8, trail 0xA1..0xFE) overlaps GBK's level-1 Han block, so
/// Chinese titles can decode to perfectly ordinary Hangul syllables -- and
/// sometimes the bytes are literally identical (GBK "卡农" and cp949 "엥크"
/// are both bf a8 c5 a9). Rewarding Hangul therefore makes EUC-KR win every
/// ambiguous field, which is the "Chinese titles shown as Korean" bug. Leave
/// it as a plain score tie so the candidate order (GBK first) decides.
///
/// Korean *text structure* IS decisive, though. Real Korean titles are word-
/// separated and carry particles/endings; the Hangul syllable soup produced
/// by decoding Chinese GBK bytes as cp949 is a single unbroken run of
/// meaningless syllables. So reward a pure-Hangul EUC-KR decoding only when
/// it shows spaces or a common particle. This recovers Korean originals in
/// mixed CN/KR libraries without ever touching a plain ambiguous tie like
/// "卡农" / "엥크".
pub fn score(s: &str, enc: TextEncoding) -> i32 {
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
    // Shift-JIS titles are legitimately Han+Kana, so Kana exempts the mix
    // penalty. GBK is the same for Japanese titles stored in its own kana
    // rows: Han+Kana there is real text, not a cross-script mojibake soup.
    // EUC-KR is the opposite: Chinese bytes decoded as EUC-KR give a
    // Han+Hangul soup, so Hangul only counts when it clearly dominates Han.
    let penalize_mix = match enc {
        TextEncoding::ShiftJis | TextEncoding::Gbk => kana == 0,
        TextEncoding::EucKr => hangul <= 2 * han,
        _ => true,
    };
    if scripts > 1 && penalize_mix {
        v -= 40 * (scripts - 1);
    }
    // Kana is decisive evidence for Shift-JIS when the bytes are Shift-JIS;
    // require two feature characters so one stray byte cannot flip a title.
    // Hangul gets no bonus: GBK and cp949 share the same byte block, so a
    // bonus there can only mislabel Chinese.
    // GBK keeps the hangul penalty but drops the kana one: its own kana rows
    // make Han+Kana a legitimate Japanese title, while Big5 has no such rows.
    match enc {
        TextEncoding::ShiftJis => {
            if kana >= 2 { v += 4 * kana; }
            v -= 10 * hangul;
        }
        TextEncoding::EucKr => {
            v -= 10 * kana;
            // Korean text structure: spaces or a particle/ending after a
            // Hangul run. Chinese bytes mis-decoded as cp949 never produce
            // this, so it can safely break the plain GBK/EUC-KR tie.
            if han == 0 && hangul >= 2 && korean_structure(s) {
                v += 2 * hangul;
            }
        }
        TextEncoding::Gbk => {
            v -= 8 * hangul;
        }
        TextEncoding::Big5 => {
            v -= 8 * kana + 8 * hangul;
        }
        _ => {}
    }
    v
}

/// Scripts that can legitimately appear in an OJN string field. Anything else
/// (Greek, Cyrillic, ...) means "valid UTF-8 bytes" is a false positive for
/// some legacy multi-byte encoding, not a real UTF-8 title.
pub fn utf8_sane(raw: &[u8]) -> bool {
    let s = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(_) => return false,
    };
    s.chars().all(|c| {
        let u = c as u32;
        c.is_ascii()
            || (0x4e00..=0x9fff).contains(&u)      // CJK unified
            || (0x3400..=0x4dbf).contains(&u)      // CJK ext A
            || (0xf900..=0xfaff).contains(&u)      // CJK compatibility
            || (0x3040..=0x30ff).contains(&u)      // kana
            || (0xac00..=0xd7a3).contains(&u)      // hangul syllables
            || (0x1100..=0x11ff).contains(&u) || (0x3130..=0x318f).contains(&u)
            || (0x3000..=0x303f).contains(&u)      // CJK punctuation
            || (0xff01..=0xff9f).contains(&u)      // fullwidth / halfwidth kana
            || (0x2000..=0x2bff).contains(&u)      // general symbols (☆, Ⅱ, ...)
            // Later O2Jam/BMS charts use PUA glyphs for custom symbols;
            // those titles really are UTF-8, so they must not lose the
            // short-circuit either.
            || (0xe000..=0xf8ff).contains(&u)      // private use area
    })
}

fn latin1(raw: &[u8]) -> String {
    raw.iter().map(|&b| char::from(b)).collect::<String>().trim().to_string()
}

pub fn decode_with(enc: &'static encoding_rs::Encoding, raw: &[u8]) -> Option<String> {
    let (text, _, had_errors) = enc.decode(raw);
    if had_errors {
        return None;
    }
    Some(text.trim().to_string())
}

fn trim_nul(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn decode_raw(raw: &[u8], enc: TextEncoding) -> String {
    match enc {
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
        TextEncoding::Latin1 | TextEncoding::Auto => latin1(raw),
    }
}

/// Decode one field with a *known* encoding. `Auto` falls back to detecting
/// from that single field (used for OJM sample names, where there is no song
/// context to borrow).
pub fn decode_text_with(bytes: &[u8], enc: TextEncoding) -> String {
    let raw = trim_nul(bytes);
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).trim().to_string();
    }
    let e = if enc == TextEncoding::Auto {
        detect_encoding(&[raw])
    } else {
        enc
    };
    decode_raw(raw, e)
}

/// Choose ONE encoding for a whole song, scoring every string field together.
///
/// A short field is genuinely ambiguous on its own: GBK `国服` and EUC-KR
/// `벌릩` are the same four bytes and both score identically. The old code
/// guessed per field, so a long title was corrected to GBK while a short
/// artist/noter stayed as Korean garbage -- exactly the "some text is still
/// mojibake" symptom. Deciding once per file lets the long fields carry the
/// short ones, and applying it uniformly keeps a song's metadata consistent.
///
/// `set_text_encoding` short-circuits the guess. On a score tie GBK wins
/// (candidate order), which is right for Chinese libraries; Korean libraries
/// rely on the hangul / kana scoring to select EUC-KR instead.
pub fn detect_encoding(fields: &[&[u8]]) -> TextEncoding {
    let forced = current_encoding();
    if forced != TextEncoding::Auto {
        return forced;
    }
    let raws: Vec<&[u8]> = fields.iter().map(|f| trim_nul(f)).collect();
    if raws.iter().all(|r| r.is_ascii()) {
        return TextEncoding::Utf8;
    }
    // Passing as UTF-8 is not enough: bytes like `ce a8 d2 bb` are valid
    // UTF-8 ("Ψһ", Greek + Cyrillic) but are really GBK "唯一". Only short-
    // circuit when the decoded characters belong to a script this library
    // actually stores; otherwise fall through to the four candidates.
    if raws.iter().all(|r| std::str::from_utf8(r).is_ok())
        && raws.iter().all(|r| utf8_sane(r))
    {
        return TextEncoding::Utf8;
    }

    let candidates = [
        (TextEncoding::Gbk, encoding_rs::GBK),
        (TextEncoding::EucKr, encoding_rs::EUC_KR),
        (TextEncoding::Big5, encoding_rs::BIG5),
        (TextEncoding::ShiftJis, encoding_rs::SHIFT_JIS),
    ];
    let mut best: Option<(i32, TextEncoding)> = None;
    for (e, enc) in candidates {
        let mut total = 0i32;
        let mut all_ok = true;
        for raw in &raws {
            match decode_with(enc, raw) {
                Some(s) => total += score(&s, e),
                None => {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok && best.as_ref().map_or(true, |&(b, _)| total > b) {
            best = Some((total, e));
        }
    }
    best.map(|(_, e)| e).unwrap_or(TextEncoding::Latin1)
}

/// Convenience wrapper for a single field (no song-level context).
pub fn decode_text(bytes: &[u8]) -> String {
    decode_text_with(bytes, current_encoding())
}

// ---- Reported, byte-verified overrides -------------------------------------
//
// Some byte strings are mathematically identical under two code pages: GBK
// "荐龋玫荤" and cp949 "수호천사" are the same bytes, with no space or Korean
// particle for `korean_structure` to catch. No byte-only score can separate
// those, so the library's confirmed originals are listed here. The table was
// built by byte-level checks against this project's own OJN files; no data or
// code was copied from an external tool.

/// Whole-file EUC-KR overrides (all four fields are real Korean text).
const EUCKR_FILES: &[&str] = &[
    "o2ma205.ojn", "o2ma207.ojn", "o2ma215.ojn", "o2ma236.ojn",
];

/// Per-field overrides: (file name, field index, encoding).
/// `field` follows `read_strings`: 0 = title, 1 = artist, 2 = noter, 3 = ojm.
/// Only the named field is re-decoded; the rest of the song keeps the voted
/// encoding (many songs mix a Chinese title with a Korean artist).
const FIELD_OVERRIDES: &[(&str, usize, TextEncoding)] = &[
    ("o2ma221.ojn", 0, TextEncoding::EucKr),
    ("o2ma251.ojn", 0, TextEncoding::EucKr),
    ("o2ma255.ojn", 0, TextEncoding::EucKr),
    ("o2ma288.ojn", 0, TextEncoding::EucKr),
    ("o2ma291.ojn", 0, TextEncoding::EucKr),
    ("o2ma313.ojn", 0, TextEncoding::EucKr),
    ("o2ma331.ojn", 1, TextEncoding::EucKr),
    ("o2ma340.ojn", 0, TextEncoding::Big5),
    ("o2ma384.ojn", 0, TextEncoding::Big5),
    ("o2ma392.ojn", 0, TextEncoding::EucKr),
    ("o2ma427.ojn", 0, TextEncoding::EucKr),
    ("o2ma570.ojn", 0, TextEncoding::Big5),
    ("o2ma570.ojn", 1, TextEncoding::Big5),
    ("o2ma625.ojn", 0, TextEncoding::EucKr),
    ("o2ma625.ojn", 1, TextEncoding::EucKr),
    ("o2ma696.ojn", 0, TextEncoding::EucKr),
    ("o2ma696.ojn", 1, TextEncoding::EucKr),
    ("o2ma699.ojn", 0, TextEncoding::EucKr),
    ("o2ma699.ojn", 1, TextEncoding::EucKr),
    ("o2ma700.ojn", 0, TextEncoding::EucKr),
    ("o2ma700.ojn", 1, TextEncoding::EucKr),
    ("o2ma706.ojn", 1, TextEncoding::EucKr),
    ("o2ma1082.ojn", 1, TextEncoding::EucKr),
    ("o2ma1532.ojn", 1, TextEncoding::EucKr),
    ("o2ma1552.ojn", 1, TextEncoding::EucKr),
    ("o2ma1572.ojn", 1, TextEncoding::EucKr),
    ("o2ma1648.ojn", 1, TextEncoding::EucKr),
    ("o2ma1649.ojn", 1, TextEncoding::EucKr),
    ("o2ma3800.ojn", 1, TextEncoding::EucKr),
    ("o2ma3844.ojn", 1, TextEncoding::EucKr),
    ("o2ma3996.ojn", 0, TextEncoding::EucKr),
];

/// A whole-file override only applies when EUC-KR can strictly decode every
/// field; otherwise fall through to the normal vote.
pub fn forced_euckr(name: &str, fields: &[&[u8]]) -> bool {
    EUCKR_FILES.contains(&name)
        && fields
            .iter()
            .all(|f| decode_with(encoding_rs::EUC_KR, trim_nul(*f)).is_some())
}

pub fn field_override(name: &str, field: usize) -> Option<TextEncoding> {
    FIELD_OVERRIDES
        .iter()
        .find(|entry| entry.0 == name && entry.1 == field)
        .map(|entry| entry.2)
}
