//! VCQ / VCMF script parsing and timeline scheduling (headless core).

use o2mania_rs::djmax_bga::{parse_vcm, parse_vcq, unmask_vce, Timeline, Transform, Vcm, FPS, TRACKS};
use std::collections::HashMap;

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn name_field(s: &str) -> Vec<u8> {
    let mut f = vec![0u8; 0x80];
    f[..s.len()].copy_from_slice(s.as_bytes());
    f
}

/// VCQF: one leading u32, ten (param, count) segments, then records.
fn vcq_of(magic: &[u8; 4], head2: bool) -> Vec<u8> {
    let mut d = magic.to_vec();
    d.extend(u32s(&[512]));
    if head2 {
        d.extend(u32s(&[0]));
    }
    for seg in 0..TRACKS {
        let count = if seg == 0 { 3 } else { 0 };
        d.extend(u32s(&[3272, count]));
        if seg == 0 {
            // Real timelines keep events in frame order (`active` stops on
            // the first future event), so the fixture does too.
            d.extend(u32s(&[104, 3]));
            d.extend(name_field("BG_8_1.vce"));
            d.extend(u32s(&[2399, 2]));
            d.extend(name_field("G_002.vce"));
            d.extend(u32s(&[8699, 1]));
        }
    }
    d
}

#[test]
fn vcqf_timeline_consumes_the_whole_file() {
    let d = vcq_of(b"VCQF", false);
    let v = parse_vcq(&d).unwrap();
    assert_eq!(v.magic, *b"VCQF");
    assert_eq!(v.header, 512);
    assert_eq!(v.header2, 0);
    assert_eq!(v.tracks.len(), TRACKS);
    let t = &v.tracks[0];
    assert_eq!(t.param, 3272);
    assert_eq!(t.events.len(), 3);
    assert_eq!(t.events[0].frame, 104);
    assert_eq!(t.events[0].kind, 3);
    assert_eq!(t.events[0].clip.as_deref(), Some("bg_8_1.vce"));
    assert_eq!(t.events[1].kind, 2);
    assert_eq!(t.events[1].clip.as_deref(), Some("g_002.vce"));
    assert_eq!(t.events[2].kind, 1);
    assert_eq!(t.events[2].clip, None);
    assert!(v.tracks[1..].iter().all(|t| t.events.is_empty()));
}

#[test]
fn scr0_reads_two_header_words() {
    let d = vcq_of(b"SCR0", true);
    let v = parse_vcq(&d).unwrap();
    assert_eq!(v.header, 512);
    assert_eq!(v.header2, 0);
    assert_eq!(v.tracks[0].events.len(), 3);
}

#[test]
fn bad_vcq_is_rejected() {
    assert!(parse_vcq(&vcq_of(b"NOPE", false)).is_err());
    let mut d = vcq_of(b"VCQF", false);
    d.push(0);
    assert!(parse_vcq(&d).is_err(), "trailing bytes");
    let mut d = vcq_of(b"VCQF", false);
    d.truncate(d.len() - 0x80);
    assert!(parse_vcq(&d).is_err(), "truncated record");
    let mut d = vcq_of(b"VCQF", false);
    // First record's kind (offset 8 + 8 segment header + 4 frame).
    d[8 + 8 + 4..8 + 8 + 8].copy_from_slice(&9u32.to_le_bytes());
    assert!(parse_vcq(&d).is_err(), "unknown record kind");
}

/// Build a VCMF clip with 0x7c key blocks. `0x463f80` copies each block
/// straight into the front of a 0xfc in-memory record (a 4-byte flag at
/// +0x7c, then an optional slope block at +0x80); `0x463f99` pairs the next
/// block only when its +4 u16 == 1. The block's +0 u32 is the frame stamp.
fn vcm_of(images: &[&str], keys: usize) -> Vec<u8> {
    let mut d = b"VCMF".to_vec();
    d.extend(u32s(&[0x201, 0, 60, 800, 2]));
    d.extend(vec![0u8; 0x2c - d.len()]);
    d.extend(u32s(&[images.len() as u32]));
    for s in images {
        d.extend(name_field(s));
        d.extend(u32s(&[u32::MAX, u32::MAX, 1]));
    }
    d.extend(u32s(&[2 * keys as u32])); // 0x7c-block count
    for k in 0..keys {
        let frame = (k as u32 + 1) * 400;
        let mut key = vec![0u8; 0x7c];
        key[0..4].copy_from_slice(&frame.to_le_bytes());
        key[4..8].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        // Base channels: origin slides 200px right per key.
        key[0x8..0x20].copy_from_slice(&f32s(&[
            400.0 + 200.0 * k as f32, 300.0, 0.0, 0.0, 1.0, 1.0,
        ]));
        // Quad x array (+0x30) then quad y array (+0x40).
        key[0x30..0x50].copy_from_slice(&f32s(&[
            -128.0, 128.0, 128.0, -128.0,
            -128.0, -128.0, 128.0, 128.0,
        ]));
        key[0x50..0x54].copy_from_slice(&0.0001f32.to_le_bytes()); // image base
        key[0x54..0x58].copy_from_slice(&0u32.to_le_bytes()); // mode 0: clamp
        key[0x58..0x5c].copy_from_slice(&0.0025f32.to_le_bytes()); // 2/800
        key[0x60..0x70].copy_from_slice(&f32s(&[255.0, 255.0, 255.0, 255.0]));
        key[0x70..0x74].copy_from_slice(&5u32.to_le_bytes()); // SRCALPHA
        key[0x74..0x78].copy_from_slice(&6u32.to_le_bytes()); // INVSRCALPHA
        d.extend(key);
        let mut slope = vec![0u8; 0x7c];
        slope[0..4].copy_from_slice(&frame.to_le_bytes());
        slope[4..8].copy_from_slice(&65537u32.to_le_bytes()); // +4 u16 = 1
        let v: f32 = if k == 0 { 0.5 } else { 0.0 };
        slope[0x8..0xc].copy_from_slice(&v.to_le_bytes()); // origin-x slope
        slope[0x5c..0x60].copy_from_slice(&v.to_le_bytes()); // rotation slope
        d.extend(slope);
    }
    d
}

#[test]
fn vcm_parse_images_keys_and_frame_lookup() {
    let d = vcm_of(&["img-1-0001.png", "img-1-0002.png"], 2);
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.fps, 60.0);
    assert_eq!(v.frames, 800);
    assert_eq!(v.images, ["img-1-0001.png", "img-1-0002.png"]);
    assert_eq!(v.keys.len(), 2);
    assert_eq!(v.keys[0].frame, 400);
    assert_eq!(v.keys[0].origin, [400.0, 300.0]);
    assert_eq!(v.keys[0].quad[0], -128.0);
    assert_eq!(v.keys[0].alpha, 1.0);
    // First key is at 400: `0x45ecd9` skips the draw before that frame.
    assert_eq!(v.image_at(0), None);
    assert_eq!(v.image_at(399), None);
    assert_eq!(v.image_at(400), Some("img-1-0002.png"));
    assert_eq!(v.transform_at(399).frame, 399);
    assert_eq!(v.transform_at(500).frame, 500);
    // Keyframes at 400 (x=400, slope 0.5/frame) and 800 (x=600): the
    // original evaluates base + slope*delta on the active key.
    assert_eq!(v.transform_at(399).origin, [400.0, 300.0]);
    assert_eq!(v.transform_at(400).origin, [400.0, 300.0]);
    assert_eq!(v.transform_at(600).origin, [500.0, 300.0]);
    assert_eq!(v.transform_at(800).origin, [600.0, 300.0]);
    assert_eq!(v.transform_at(900).origin, [600.0, 300.0]);
    assert_eq!(v.transform_at(600).scale, [1.0, 1.0]);
    assert_eq!(v.transform_at(600).quad[0], -128.0);
    assert_eq!(v.transform_at(600).alpha, 1.0);
}

#[test]
fn vcm_xor_stream_is_reversed_before_parsing() {
    let plain = vcm_of(&["Light.png"], 1);
    let mut masked = plain.clone();
    let tab = include_bytes!("../assets/xip2/crc32.bin");
    for i in 8..masked.len() {
        masked[i] ^= tab[((0xed + i - 8) & 255) * 4];
    }
    assert_ne!(masked[8..12], plain[8..12]);
    assert_eq!(unmask_vce(&masked), plain);
    let v = parse_vcm(&unmask_vce(&masked)).unwrap();
    assert_eq!(v.images, ["light.png"]);
    assert_eq!(v.keys.len(), 1);
}

fn clip(images: &[&str], frames: u32) -> Vcm {
    Vcm {
        fps: FPS,
        frames,
        images: images.iter().map(|s| s.to_string()).collect(),
        keys: vec![Transform::default_at(0), Transform::default_at(frames)],
        groups: vec![o2mania_rs::djmax_bga::VcmGroup {
            images: images.iter().map(|s| s.to_string()).collect(),
            keys: vec![Transform::default_at(0), Transform::default_at(frames)],
        }],
    }
}

/// Advance the original's stateful clip array to `to` and return that
/// frame's draw-record names (and their local frames).
fn records_at(t: &Timeline, arr: &mut o2mania_rs::djmax_bga::ClipArray, from: u32, to: u32)
    -> Vec<(String, u32)> {
    for f in from..to {
        t.records_at(arr, f);
    }
    t.records_at(arr, to).into_iter().map(|r| (r.clip, r.transform.frame)).collect()
}

#[test]
fn timeline_uses_a_stateful_clip_array() {
    let vcq = parse_vcq(&vcq_of(b"VCQF", false)).unwrap();
    let mut clips = HashMap::new();
    clips.insert("bg_8_1.vce".to_string(), clip(&["a.png", "b.png"], 799));
    clips.insert("g_002.vce".to_string(), clip(&["c.png"], 400));
    let t = Timeline::new(vcq, clips);
    assert!(t.has_events());
    let mut arr = t.clip_array();
    // 0x45f5e0 appends one entry per VCQ record *including* segment
    // headers 1..9 (no .vce, no groups); the first 0x10 bytes are the
    // object header, so segment 0's head is not a record. 3 events + 9
    // empty heads. These heads separate tracks for 0x45ec8c's i-1 clear.
    assert_eq!(arr.entries.len(), 3 + TRACKS - 1);
    assert_eq!(arr.entries[0].name, "bg_8_1.vce");
    assert_eq!(arr.entries[0].kind, 3);
    assert!(records_at(&t, &mut arr, 0, 103).is_empty());
    assert_eq!(records_at(&t, &mut arr, 104, 104), [("bg_8_1.vce".to_string(), 0)]);
    // At 2399 the later clip starts drawing and `0x45ec8c` clears the
    // preceding array entry; the running loop clip is not drawn again.
    assert_eq!(records_at(&t, &mut arr, 105, 2398), [("bg_8_1.vce".to_string(), (2398-104)%799)]);
    assert_eq!(records_at(&t, &mut arr, 2399, 2399),
               [("bg_8_1.vce".to_string(), (2399-104)%799), ("g_002.vce".to_string(), 0)]);
    assert_eq!(records_at(&t, &mut arr, 2400, 2400), [("g_002.vce".to_string(), 1)]);
    // kind 2 runs once over [start, start+len); kind 1 stopper clears it.
    assert_eq!(records_at(&t, &mut arr, 2401, 2401), [("g_002.vce".to_string(), 2)]);
    assert!(records_at(&t, &mut arr, 2402, 2799).is_empty());
    assert!(records_at(&t, &mut arr, 2800, 8699).is_empty());
    assert!(arr.entries.iter().all(|e| !e.active));
}

const REAL: &str = "tests/fixtures/real/";

#[test]
fn real_vcq_layout_matches_the_original() {
    let d = std::fs::read(format!("{REAL}AI_ORG.vcq")).unwrap();
    let v = parse_vcq(&d).unwrap();
    assert_eq!(v.magic, *b"VCQF");
    assert_eq!(v.header, 512);
    assert_eq!(v.tracks.len(), TRACKS);
    assert_eq!(v.tracks[0].param, 3272);
    assert_eq!(v.tracks[0].events.len(), 25);
    assert_eq!(v.tracks[1].events.len(), 19);
    assert_eq!(v.tracks[7].events.len(), 1);
    assert_eq!(v.tracks[9].events.len(), 3);
    assert_eq!(v.tracks[0].events[0].frame, 104);
    assert_eq!(v.tracks[0].events[0].clip.as_deref(), Some("bg_8_1.vce"));
    assert_eq!(v.tracks[0].events[24].frame, 8699);
    assert_eq!(v.tracks[0].events[24].kind, 1);
    assert_eq!(v.tracks[1].events[0].clip.as_deref(), Some("light.vce"));
    // Last event frame ~= song length (8699 / 60 = 145 s for A.I).
    assert!((8699.0f64 / 60.0 - 145.0).abs() < 0.1);
}

#[test]
fn real_vce_clips_decode_to_sprite_cycles() {
    for (file, first, count) in [
        ("Light.vce", "img-8-0001.png", 1),
        ("BG_8_1.vce", "img-10-0001.png", 4),
    ] {
        let d = std::fs::read(format!("{REAL}{file}")).unwrap();
        let v = parse_vcm(&unmask_vce(&d)).unwrap();
        assert_eq!(v.fps, 60.0);
        assert!(!v.images.is_empty());
        assert_eq!(v.images[0], first);
        assert!(v.images.len() >= count);
        assert!(!v.keys.is_empty(), "{file} has no key blocks");
        assert!(v.image_at(v.keys[0].frame).is_some());
    }
}

#[test]
fn real_clip_keyframes_keep_sprites_visible() {
    // 0x45f098..0x45f13e pack each colour word with fistp (truncate).
    // Light.vce's end sentinel at stamp == frames carries a zero alpha word;
    // on the ONE/ONE path vertex alpha does not modulate RGB, so it must not
    // turn the additive draw invisible.
    for file in ["Light.vce", "BG_8_1.vce"] {
        let d = std::fs::read(format!("{REAL}{file}")).unwrap();
        let v = parse_vcm(&unmask_vce(&d)).unwrap();
        assert!(!v.keys.is_empty());
        for k in &v.keys {
            assert!(k.alpha == 0.0 || k.alpha == 1.0,
                "{file} key {} has an unpacked alpha", k.frame);
            assert!(k.color[0..3].iter().all(|&c| c >= 0.0));
        }
        // `0x45ed5f` evaluates all 18 channels (the alpha word included) as
        // base + slope * delta on every frame, so mid-clip alpha is a
        // continuous value: Light.vce's alpha slope of -8.5 gives 127/255.
        let mid = v.frames / 2;
        let k = v.key_for(mid).expect("a key is active mid-clip");
        let raw = k.base[17] + k.slopes[17] * (mid - k.frame) as f32;
        let want = if raw.is_finite() { raw.trunc().clamp(0.0, 255.0) / 255.0 } else { 0.0 };
        assert_eq!(v.transform_at(mid).alpha, want);
    }
}

#[test]
fn image_cycle_is_gated_by_the_slope_block_flag() {
    // `0x45ef06` tests the in-memory +0x7c flag (set by `0x463fa3` only
    // when a slope block was appended): false -> `0x45efef` pushes index 0,
    // true -> `0x45ef14` evaluates local_frame * step + base.
    let mut v = clip(&["a.png", "b.png", "c.png"], 800);
    assert_eq!(v.image_at(0), Some("a.png"));
    assert_eq!(v.image_at(400), Some("a.png"));
    assert_eq!(v.image_at(799), Some("a.png"));
    // `g_007.vce` keeps image_base=1 with the flag clear: the original
    // shows the second sprite for the whole key span, not the first.
    for k in &mut v.keys { k.image_base = 1.0; }
    assert_eq!(v.image_at(0), Some("b.png"));
    assert_eq!(v.image_at(799), Some("b.png"));
    for k in &mut v.keys { k.image_base = 0.0; }
    let mut key = Transform::default_at(0);
    key.has_slopes = true;
    key.image_mode = 3;
    key.image_step = 1.0;
    let mut end = Transform::default_at(800);
    end.has_slopes = true;
    end.image_mode = 3;
    end.image_step = 1.0;
    v.keys = vec![key, end];
    assert_eq!(v.image_at(0), Some("a.png"));
    assert_eq!(v.image_at(1), Some("b.png"));
    assert_eq!(v.image_at(3), Some("a.png"));
}

#[test]
fn real_clip_key_count_follows_the_block_count() {
    // BG_8_1.vce stores 9 0x7c blocks after the image table: four
    // key+slope pairs and one trailing single block -> 5 keyframe records
    // (0x463f99 pairs only on the next block's +4 u16 == 1). Scanning to
    // EOF used to add phantom keys from unrelated data.
    let d = std::fs::read(format!("{REAL}BG_8_1.vce")).unwrap();
    let v = parse_vcm(&unmask_vce(&d)).unwrap();
    assert_eq!(v.keys.len(), 5);
    assert_eq!(v.keys.iter().filter(|k| k.has_slopes).count(), 4);
}

#[test]
fn real_clip_animates_between_sprite_swaps() {
    use std::collections::HashSet;
    // A slide show swaps 4 sprites with one static transform each. The
    // original evaluates rotation / quad / colour slopes on every frame of
    // the active key, so a real clip must produce hundreds of transforms.
    let d = std::fs::read(format!("{REAL}BG_8_1.vce")).unwrap();
    let v = parse_vcm(&unmask_vce(&d)).unwrap();
    let mut rots = HashSet::new();
    let mut sprites = HashSet::new();
    for f in 0..v.frames {
        if v.key_for(f).is_none() {
            continue;
        }
        rots.insert(v.transform_at(f).rotation.to_bits());
        if let Some(img) = v.image_at(f) {
            sprites.insert(img);
        }
    }
    assert_eq!(sprites.len(), 4, "the 4-sprite cycle must still resolve");
    assert!(rots.len() > 200, "only {} distinct rotations: per-frame slopes lost", rots.len());
    // In-memory offset X sits 4 bytes earlier on disk. Reading the fields
    // verbatim turned origin/UV/rotation into colour and noise words, and
    // the draw path into a fixed full-screen rectangle.
    assert_eq!(v.keys[0].origin, [400.0, 300.0]);
    assert_eq!(v.keys[0].uv, [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(v.keys[0].image_mode, 3);
    assert!((v.keys[0].image_step - 0.5).abs() < 1e-6);
    assert_ne!(v.keys[1].rotation_slope, 0.0);
    assert!((v.keys[1].rotation - 97.65).abs() < 0.01);
}

/// `0x463da0` starts at data+0x18 and `0x46400d` loops until the file is
/// consumed; `0x463ff5` appends every segment as a group, and `0x45ec60`
/// walks the group vector every frame. A single-.vce-two-segment clip must
/// therefore push two quads on the same frame.
#[test]
fn every_vce_segment_draws_its_own_group() {
    fn key(frame: u32) -> Vec<u8> {
        let mut b = vec![0u8; 0x7c];
        b[0..4].copy_from_slice(&frame.to_le_bytes());
        b[4..8].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // +4 u16 = 0
        b[0x8..0x20].copy_from_slice(&f32s(&[400.0, 300.0, 0.0, 0.0, 1.0, 1.0]));
        b[0x30..0x50].copy_from_slice(&f32s(&[
            -128.0, 128.0, 128.0, -128.0,
            -128.0, -128.0, 128.0, 128.0,
        ]));
        b[0x60..0x70].copy_from_slice(&f32s(&[255.0; 4]));
        b[0x70..0x78].copy_from_slice(&u32s(&[5, 6]));
        b
    }
    let mut d = b"VCMF".to_vec();
    d.extend(u32s(&[0x201, 0, 60, 800, 2])); // 0x18-byte header
    d.extend(vec![0u8; 0x2c - d.len()]);     // empty first segment
    for name in ["a.png", "b.png"] {
        d.extend(u32s(&[1]));                 // image count
        d.extend(name_field(name));
        d.extend(u32s(&[u32::MAX, u32::MAX, 1]));
        d.extend(u32s(&[1]));                 // one 0x7c key block
        d.extend(key(0));
    }
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.groups.len(), 3, "empty segment + two image groups");
    assert_eq!(v.images, ["a.png"], "mirror is the first non-empty group");
    assert_eq!(v.groups[1].images, ["a.png"]);
    assert_eq!(v.groups[2].images, ["b.png"]);
    assert!(v.groups[1].keys.iter().all(|k| !k.hidden));

    let mut clips = HashMap::new();
    clips.insert("bg_8_1.vce".to_string(), v);
    clips.insert("g_002.vce".to_string(), clip(&["c.png"], 400));
    let t = Timeline::new(parse_vcq(&vcq_of(b"VCQF", false)).unwrap(), clips);
    let mut arr = t.clip_array();
    for f in 0..104 { t.records_at(&mut arr, f); }
    let recs = t.records_at(&mut arr, 104);
    assert_eq!(recs.len(), 2, "one draw record per group, in file order");
    assert_eq!(recs[0].image, "a.png");
    assert_eq!(recs[1].image, "b.png");
    assert!(recs.iter().all(|r| r.transform.frame == 0));
}


/// `0x45ecc5` gives a one-key group its own branch: `0x45eccd` compares the
/// key's stamp with the local frame and `0x45eccf` skips the draw unless they
/// are equal. Only with >=2 keys does `0x45ed01` scan for the last key at or
/// before the frame.
#[test]
fn a_single_key_group_draws_only_on_its_stamp() {
    use o2mania_rs::djmax_bga::VcmGroup;
    let key = Transform::default_at(0);
    let single = Vcm {
        fps: FPS,
        frames: 400,
        images: vec!["a.png".to_string()],
        keys: vec![key.clone()],
        groups: vec![VcmGroup {
            images: vec!["a.png".to_string()],
            keys: vec![key],
        }],
    };
    let mut clips = HashMap::new();
    clips.insert("bg_8_1.vce".to_string(), single);
    clips.insert("g_002.vce".to_string(), clip(&["c.png"], 400));
    let t = Timeline::new(parse_vcq(&vcq_of(b"VCQF", false)).unwrap(), clips);
    let mut arr = t.clip_array();
    for f in 0..104 {
        t.records_at(&mut arr, f);
    }
    assert_eq!(t.records_at(&mut arr, 104).len(), 1);
    assert!(t.records_at(&mut arr, 105).is_empty());
    // The later two-key clip still draws from its own start frame.
    for f in 106..2399 {
        t.records_at(&mut arr, f);
    }
    assert_eq!(t.records_at(&mut arr, 2399).len(), 1);
}


#[test]
fn key_rotation_comes_from_0x5c_with_a_slope() {
    // `0x45f04a` divides the in-memory +0x5c word by 180 and multiplies by
    // pi, then takes sin/cos at `0x45f07b`. `0x45eeea` evaluates it as
    // `base + slope(+0xdc) * delta`. On disk both words sit 4 bytes earlier
    // because the in-memory record starts with the frame stamp.
    let mut d = vcm_of(&["a.png"], 1);
    let p = 0xc0; // first 0x7c key block; slope block follows at p + 0x7c
    d[p + 0x5c..p + 0x60].copy_from_slice(&90.0f32.to_le_bytes());
    d[p + 0x7c + 0x5c..p + 0x7c + 0x60].copy_from_slice(&0.5f32.to_le_bytes());
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].rotation, 90.0);
    assert_eq!(v.keys[0].rotation_slope, 0.5);
    assert_eq!(v.keys[0].scale, [1.0, 1.0], "+0x14/+0x18 are UV, not scale");
    assert_eq!(v.keys[0].uv, [0.0, 0.0, 1.0, 1.0]);
    // Key frame stamp is 400; transform_at(500) has delta 100.
    assert_eq!(v.transform_at(400).rotation, 90.0);
    assert_eq!(v.transform_at(500).rotation, 140.0);
    assert_eq!(v.transform_at(500).scale, [1.0, 1.0]);
}

#[test]
fn key_blend_preset_comes_from_0x70() {
    use o2mania_rs::djmax_bga::BlendMode;
    // 0x45ed7e / 0x45ed92 copy in-memory +0x70 SRCBLEND and +0x74
    // DESTBLEND into the draw record. (2,2) = ONE/ONE additive,
    // (5,6) = SRCALPHA/INVSRCALPHA.
    let mut d = vcm_of(&["a.png"], 1);
    let p = 0xc0; // first 0x7c key block
    d[p + 0x70..p + 0x78].copy_from_slice(&u32s(&[2, 2]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode::ADD);
    assert_eq!(v.transform_at(500).blend, BlendMode::ADD, "eval_at keeps the preset");
    d[p + 0x70..p + 0x78].copy_from_slice(&u32s(&[5, 6]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode::ALPHA);
    assert_eq!(v.transform_at(500).blend, BlendMode::ALPHA);
    // scene02.vce of the shipped Hypersonic library uses (5,2) =
    // SRCALPHA/ONE for its black-backed light sprite. Treating it as
    // (5,6) painted the black backdrop as an opaque rectangle.
    d[p + 0x70..p + 0x78].copy_from_slice(&u32s(&[5, 2]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode { src: 5, dest: 2 });
    // a=1 bright texel: src + dst (additive); a=0 black texel: dst
    // unchanged (no black rectangle).
    assert_eq!(v.keys[0].blend.factors(1.0, 1.0, 0.0), (1.0, 1.0));
    assert_eq!(v.keys[0].blend.factors(0.0, 0.0, 0.0), (0.0, 1.0));
    assert_eq!(v.keys[0].blend.factors(0.0, 0.5, 0.0), (0.5, 1.0));
    // (9,8) is DESTCOLOR/INVDESTALPHA in d3d8types.h, not SRCALPHASAT:
    // with backbuffer alpha 1 it multiplies dst by src, which is how the
    // black gear blades of baram appear over the library backdrop.
    d[p + 0x70..p + 0x78].copy_from_slice(&u32s(&[9, 8]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode { src: 9, dest: 8 });
    assert_eq!(v.keys[0].blend.factors(0.0, 1.0, 0.4), (0.4, 0.0));
    assert_eq!(v.keys[0].blend.factors(0.0, 1.0, 1.0), (1.0, 0.0));
}

#[test]
fn bga_resource_lookup_keys_cover_every_layout() {
    use o2mania_rs::djmax_bga::{entry_dir, is_vcq_name, norm_bga_name, resource_keys};

    // The original's pak path, the unpacked folder and a differently-cased
    // folder all normalize to the same prefix.
    assert_eq!(norm_bga_name(r"song\AI\BGA\AI_ORG.vcq"), "song/ai/bga/ai_org.vcq");
    assert_eq!(entry_dir(r"song\AI\BGA\AI_ORG.vcq").as_deref(), Some("song/ai/bga/"));
    assert!(is_vcq_name(r"song\ai\BGA\AI_ORG.vcq"));
    assert!(is_vcq_name("AI_ORG.VCQ"));
    assert!(!is_vcq_name(r"song\ai\BGA\clip.vce"));
    // A pack whose folder tag differs from the .pt tag must still be found.
    assert!(is_vcq_name(r"song\other\BGA\other_ORG.vcq"));

    // Bare clip names, path-qualified names and the VCQ directory prefix.
    assert_eq!(resource_keys("bg_8_1.vce", Some("song/ai/bga/")),
        vec!["song/ai/bga/bg_8_1.vce", "bg_8_1.vce"]);
    assert_eq!(resource_keys(r"song\ai\BGA\img.png", Some("song/ai/bga/")),
        vec!["song/ai/bga/img.png", "img.png"]);
    assert_eq!(resource_keys("light.vce", None), vec!["light.vce"]);
}

/// Modern DJMAX libraries ship one 0x7c key block per frame (the block's
/// +0 u32 is the frame stamp, +4 low u16 is 0). Only a following block with
/// +4 low u16 == 1 is a slope block (`0x463f99`). A fixed 0xf8 pairing grid
/// drops half of these frames and reads the neighbours as slope data.
#[test]
fn one_key_block_per_frame_is_not_paired() {
    let mut d = b"VCMF".to_vec();
    d.extend(u32s(&[0x201, 0, 60, 90, 2]));
    d.extend(vec![0u8; 0x2c - d.len()]);
    d.extend(u32s(&[2])); // image count at +0x2c
    for s in ["a.png", "b.png"] {
        d.extend(name_field(s));
        d.extend(u32s(&[u32::MAX, u32::MAX, 1]));
    }
    d.extend(u32s(&[3])); // three 0x7c blocks
    for i in 0..3u32 {
        let mut b = vec![0u8; 0x7c];
        b[0..4].copy_from_slice(&i.to_le_bytes());
        b[4..8].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        b[0x8..0x20].copy_from_slice(&f32s(&[
            400.0 + i as f32, 300.0, 0.0, 0.0, 1.0, 1.0,
        ]));
        b[0x30..0x50].copy_from_slice(&f32s(&[
            -128.0, 128.0, 128.0, -128.0, -128.0, -128.0, 128.0, 128.0,
        ]));
        b[0x50..0x54].copy_from_slice(&(i as f32).to_le_bytes());
        b[0x60..0x70].copy_from_slice(&f32s(&[255.0, 255.0, 255.0, 255.0]));
        b[0x70..0x78].copy_from_slice(&u32s(&[5, 6]));
        d.extend(b);
    }
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.images, ["a.png", "b.png"]);
    assert_eq!(v.keys.len(), 3, "each 0x7c block is its own keyframe");
    assert_eq!(v.keys.iter().map(|k| k.frame).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(v.keys.iter().all(|k| !k.has_slopes));
    assert_eq!(v.keys[1].origin, [401.0, 300.0]);
    // has_slopes clear -> `0x45eff5` uses +0x50 image base as the index.
    assert_eq!(v.image_at(1), Some("b.png"));
}
