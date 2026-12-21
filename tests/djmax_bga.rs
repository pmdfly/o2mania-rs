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

/// Build a VCMF clip with 0xf8 on-disk keyframe blocks laid out exactly
/// like the original: 6 base words at +0x8, 8 quad coords at +0x30,
/// 4 colour words at +0x60, slopes at +0x80 offset, frame stamp at +0xf4.
fn vcm_of(images: &[&str], keys: usize) -> Vec<u8> {
    let mut d = b"VCMF".to_vec();
    d.extend(u32s(&[0x201, 0, 60, 800, 2]));
    d.extend(vec![0u8; 0x2c - d.len()]);
    d.extend(u32s(&[images.len() as u32]));
    for s in images {
        d.extend(name_field(s));
        d.extend(u32s(&[u32::MAX, u32::MAX, 1]));
    }
    d.extend(u32s(&[keys as u32, 0])); // block count, then first frame
    for k in 0..keys {
        let mut block = vec![0u8; 0xf8];
        block[0..4].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        // Base channels: origin slides 200px right per key; the first
        // keyframe also carries a 0.5 px/frame slope so `base + slope*delta`
        // is observable (the original evaluates this, not a lerp).
        block[8..32].copy_from_slice(&f32s(&[
            400.0 + 200.0 * k as f32, 300.0, 0.0, 1.0, 1.0, 0.0,
        ]));
        // Quad x array (+0x30) then quad y array (+0x40).
        block[0x30..0x50].copy_from_slice(&f32s(&[
            -128.0, 128.0, -128.0, 128.0,
            -128.0, -128.0, 128.0, 128.0,
        ]));
        block[0x50..0x54].copy_from_slice(&0.0001f32.to_le_bytes());
        block[0x54..0x58].copy_from_slice(&0u32.to_le_bytes()); // mode 0: clamp
        block[0x58..0x5c].copy_from_slice(&0.0025f32.to_le_bytes()); // 2/800
        block[0x60..0x70].copy_from_slice(&f32s(&[255.0, 255.0, 255.0, 255.0]));
        block[0x7c..0x80].copy_from_slice(&65537u32.to_le_bytes()); // has slopes
        let slope: f32 = if k == 0 { 0.5 } else { 0.0 };
        block[0x88..0x8c].copy_from_slice(&slope.to_le_bytes());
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
    assert_eq!(v.image_at(0), Some("img-1-0001.png"));
    assert_eq!(v.image_at(399), Some("img-1-0001.png"));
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

#[test]
fn timeline_picks_the_running_clip_per_track() {
    let vcq = parse_vcq(&vcq_of(b"VCQF", false)).unwrap();
    let mut clips = HashMap::new();
    clips.insert("bg_8_1.vce".to_string(), clip(&["a.png", "b.png"], 799));
    clips.insert("g_002.vce".to_string(), clip(&["c.png"], 400));
    let t = Timeline::new(vcq, clips);
    assert!(t.has_events());
    assert!(t.active(103).is_empty());
    let a = t.active(104);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].0, 0);
    assert_eq!(a[0].1, "bg_8_1.vce");
    assert_eq!(a[0].2, 0);
    assert_eq!(a[0].3, 3);
    // Later event on the same track takes over while its clip runs.
    let a = t.active(2400);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].1, "g_002.vce");
    assert_eq!(a[0].2, 1);
    // kind 3 is a looping clip: at frame 104+799 the local frame wraps to 0.
    let looped = t.active(104 + 799);
    assert_eq!(looped.len(), 1);
    assert_eq!(looped[0].1, "bg_8_1.vce");
    assert_eq!(looped[0].2, 0);
    assert_eq!(looped[0].3, 3);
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
        assert!(v.image_at(0).is_some());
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
fn key_rotation_comes_from_0x5c_with_a_slope() {
    // `0x45f04a` divides the +0x5c word by 180 and multiplies by pi, then
    // takes sin/cos at `0x45f07b`. `0x45eeea` evaluates that word as
    // `base + slope(+0xdc) * delta`. It is NOT base[5] (+0x1c), which is
    // the UV dv word: real clips have 0 there, so rotation used to be lost.
    let mut d = vcm_of(&["a.png"], 1);
    let p = 0xc4; // first 0xf8 key block in vcm_of
    d[p + 0x5c..p + 0x60].copy_from_slice(&90.0f32.to_le_bytes());
    d[p + 0xdc..p + 0xe0].copy_from_slice(&0.5f32.to_le_bytes());
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].rotation, 90.0);
    assert_eq!(v.keys[0].rotation_slope, 0.5);
    assert_eq!(v.keys[0].scale, [1.0, 1.0], "+0x14/+0x18 are UV, not scale");
    assert_eq!(v.keys[0].uv, [0.0, 1.0, 1.0, 0.0]);
    // Key frame stamp is 400; transform_at(500) has delta 100.
    assert_eq!(v.transform_at(400).rotation, 90.0);
    assert_eq!(v.transform_at(500).rotation, 140.0);
    assert_eq!(v.transform_at(500).scale, [1.0, 1.0]);
}

#[test]
fn key_blend_preset_comes_from_0x70() {
    use o2mania_rs::djmax_bga::BlendMode;
    // 0x45ed87 -> draw record +0xe4 -> 0x410f60's SRCBLEND/DESTBLEND.
    // 2 selects ONE/ONE (0x4101f0), 6 SRCALPHA/INVSRCALPHA (0x410190).
    let mut d = vcm_of(&["a.png"], 1);
    let p = 0xc4;
    d[p + 0x70..p + 0x74].copy_from_slice(&2u32.to_le_bytes());
    let v = parse_vcm(&d).unwrap();
    assert_eq!(v.keys[0].blend, BlendMode::Add);
    assert_eq!(v.transform_at(500).blend, BlendMode::Add, "eval_at keeps the preset");
    d[p + 0x70..p + 0x74].copy_from_slice(&6u32.to_le_bytes());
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
