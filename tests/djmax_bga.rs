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

/// Build a VCMF clip with 0xf8 on-disk keyframe blocks. The original's
/// in-memory record is 0xfc: a leading frame stamp plus this whole block, so
/// every in-memory offset `X` (`+0x8` base, `+0x30` quad, `+0x60` colour,
/// `+0x88` slopes, ...) sits on disk at `X - 4`. Frame stamp is at +0xf4.
fn vcm_of(images: &[&str], keys: usize) -> Vec<u8> {
    let mut d = b"VCMF".to_vec();
    d.extend(u32s(&[0x201, 0, 60, 800, 2]));
    d.extend(vec![0u8; 0x2c - d.len()]);
    d.extend(u32s(&[images.len() as u32]));
    for s in images {
        d.extend(name_field(s));
        d.extend(u32s(&[u32::MAX, u32::MAX, 1]));
    }
    d.extend(u32s(&[2 * keys as u32, 0])); // 0x7c-block count, then first frame
    for k in 0..keys {
        let mut block = vec![0u8; 0xf8];
        block[0..4].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        // Base channels: origin slides 200px right per key; the first
        // keyframe also carries a 0.5 px/frame slope so `base + slope*delta`
        // is observable (the original evaluates this, not a lerp).
        block[0x4..0x1c].copy_from_slice(&f32s(&[
            400.0 + 200.0 * k as f32, 300.0, 0.0, 0.0, 1.0, 1.0,
        ]));
        // Quad x array (in-memory +0x30) then quad y array (+0x40).
        block[0x2c..0x4c].copy_from_slice(&f32s(&[
            -128.0, 128.0, 128.0, -128.0,
            -128.0, -128.0, 128.0, 128.0,
        ]));
        // +0x50 image base, +0x54 loop mode, +0x58 per-frame step.
        block[0x4c..0x50].copy_from_slice(&0.0001f32.to_le_bytes());
        block[0x50..0x54].copy_from_slice(&0u32.to_le_bytes()); // mode 0: clamp
        block[0x54..0x58].copy_from_slice(&0.0025f32.to_le_bytes()); // 2/800
        // +0x60 colour RGBA; +0x70 SRCBLEND / +0x74 DESTBLEND.
        block[0x5c..0x6c].copy_from_slice(&f32s(&[255.0, 255.0, 255.0, 255.0]));
        block[0x6c..0x70].copy_from_slice(&5u32.to_le_bytes()); // SRCALPHA
        block[0x70..0x74].copy_from_slice(&6u32.to_le_bytes()); // INVSRCALPHA
        // +0x7c flag: nonzero enables the slopes at +0x88 / +0xb0 / +0xe0.
        block[0x78..0x7c].copy_from_slice(&65537u32.to_le_bytes());
        let slope: f32 = if k == 0 { 0.5 } else { 0.0 };
        block[0x84..0x88].copy_from_slice(&slope.to_le_bytes());
        let frame = (k as u32 + 1) * 400;
        block[0xf4..0xf8].copy_from_slice(&frame.to_le_bytes());
        d.extend(block);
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
    let v = parse_vcm(&masked).unwrap();
    assert_eq!(v.images, ["light.png"]);
    assert_eq!(v.keys.len(), 1);
}

fn clip(images: &[&str], frames: u32) -> Vcm {
    Vcm {
        fps: FPS,
        frames,
        images: images.iter().map(|s| s.to_string()).collect(),
        keys: vec![Transform::default_at(0)],
    }
}

/// Advance the original's stateful clip array to `to` and return that
/// frame's draw-record names (and their local frames).
fn records_at(t: &Timeline, arr: &mut o2mania_rs::djmax_bga::ClipArray, from: u32, to: u32)
    -> Vec<(String, u32)> {
    for f in from..to {
        t.records_at(arr, f);
    }
    t.records_at(arr, to).into_iter().map(|(n, tr)| (n, tr.frame)).collect()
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
    assert_eq!(arr.entries.len(), 3);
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
        let v = parse_vcm(&d).unwrap();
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
    // The fourth colour channel in real VCMF keys is a D3DCOLOR word whose
    // bit pattern reads back as a denormal f32. Treating that as a normalised
    // alpha made the composed BGA tile black, i.e. the BGA never appeared.
    for file in ["Light.vce", "BG_8_1.vce"] {
        let d = std::fs::read(format!("{REAL}{file}")).unwrap();
        let v = parse_vcm(&d).unwrap();
        assert!(!v.keys.is_empty());
        for k in &v.keys {
            assert_eq!(k.alpha, 1.0, "{file} key {} faded out", k.frame);
            assert!(k.color[0..3].iter().all(|&c| c >= 0.0));
        }
        // A mid-clip transform must still be fully opaque.
        assert_eq!(v.transform_at(v.frames / 2).alpha, 1.0);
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
    v.keys[0].image_base = 1.0;
    assert_eq!(v.image_at(0), Some("b.png"));
    assert_eq!(v.image_at(799), Some("b.png"));
    v.keys[0].image_base = 0.0;
    let mut key = Transform::default_at(0);
    key.has_slopes = true;
    key.image_mode = 3;
    key.image_step = 1.0;
    v.keys = vec![key];
    assert_eq!(v.image_at(0), Some("a.png"));
    assert_eq!(v.image_at(1), Some("b.png"));
    assert_eq!(v.image_at(3), Some("a.png"));
}

#[test]
fn real_clip_key_count_follows_the_block_count() {
    // BG_8_1.vce stores 9 0x7c blocks after the image table -> 4 keyframe
    // records. Scanning to EOF used to add phantom keys from unrelated data.
    let d = std::fs::read(format!("{REAL}BG_8_1.vce")).unwrap();
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys.len(), 4);
    assert!(v.keys.iter().all(|k| k.has_slopes));
}

#[test]
fn real_clip_animates_between_sprite_swaps() {
    use std::collections::HashSet;
    // A slide show swaps 4 sprites with one static transform each. The
    // original evaluates rotation / quad / colour slopes on every frame of
    // the active key, so a real clip must produce hundreds of transforms.
    let d = std::fs::read(format!("{REAL}BG_8_1.vce")).unwrap();
    let v = parse_vcm(&d).unwrap();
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

#[test]
fn key_rotation_comes_from_0x5c_with_a_slope() {
    // `0x45f04a` divides the in-memory +0x5c word by 180 and multiplies by
    // pi, then takes sin/cos at `0x45f07b`. `0x45eeea` evaluates it as
    // `base + slope(+0xdc) * delta`. On disk both words sit 4 bytes earlier
    // because the in-memory record starts with the frame stamp.
    let mut d = vcm_of(&["a.png"], 1);
    let p = 0xc4; // first 0xf8 key block in vcm_of
    d[p + 0x58..p + 0x5c].copy_from_slice(&90.0f32.to_le_bytes());
    d[p + 0xd8..p + 0xdc].copy_from_slice(&0.5f32.to_le_bytes());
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
    let p = 0xc4;
    d[p + 0x6c..p + 0x74].copy_from_slice(&u32s(&[2, 2]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode::Add);
    assert_eq!(v.transform_at(500).blend, BlendMode::Add, "eval_at keeps the preset");
    d[p + 0x6c..p + 0x74].copy_from_slice(&u32s(&[5, 6]));
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode::Alpha);
    assert_eq!(v.transform_at(500).blend, BlendMode::Alpha);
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
