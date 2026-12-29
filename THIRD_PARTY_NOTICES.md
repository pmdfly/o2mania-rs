# Third-party notices for o2mania-rs

This file accompanies the portable Windows build (`o2mania-rs.exe`,
`ojninfo.exe`, `assets/`) and the source distribution. It lists the
copyright/license status of third-party components that are compiled into, or
shipped alongside, the binaries. The license texts referenced below are
included in the same distribution: `LICENSE-APACHE`, `LICENSE-MIT`,
`LICENSE-MPL-2.0` in the release zip's `LICENSE/` folder, plus
`assets/fonts/OFL.txt`.

The project's own code is dual-licensed `MIT OR Apache-2.0`; see `LICENSE`,
`LICENSE-MIT` and `LICENSE-APACHE`.

## Direct Cargo dependencies

Versions below are the compatibility ranges in `Cargo.toml`; the exact resolved
versions are the ones Cargo selects at build time (see the CI build log).
License identifiers are the SPDX expressions from the crates.io registry
metadata for the corresponding release track.

| Crate | Range | License | Used for |
|---|---|---|---|
| `encoding_rs` | 0.8 | `(Apache-2.0 OR MIT) AND BSD-3-Clause` | OJN/BMS text encoding detection and decoding |
| `zip` | 9 | `MIT` | store/deflate zip import container for batch replay and song import (feature `game`) |
| `serde_json` | 1 | `MIT OR Apache-2.0` | `.bmson` JSON chart parsing (core, headless) |
| `winit` | 0.30 | `Apache-2.0` | windowing and input (feature `game`) |
| `wgpu` | 31 | `MIT OR Apache-2.0` | rendering (feature `game`) |
| `rodio` | 0.23 | `MIT OR Apache-2.0` | audio playback and decoding (feature `game`) |
| `image` | 0.25 | `MIT OR Apache-2.0` | cover/BGA image decoding (feature `game`) |
| `fontdue` | 0.9 | `Apache-2.0 OR MIT OR Zlib` | glyph rasterisation (feature `game`) |
| `ttf-parser` | 0.25 | `MIT OR Apache-2.0` | font-face validation (feature `game`) |
| `bytemuck` | 1 | `Zlib OR Apache-2.0 OR MIT` | GPU instance data casting (feature `game`) |
| `pollster` | 1 | `MIT OR Apache-2.0` | blocking on wgpu futures (feature `game`) |
| `arboard` | 3 | `MIT OR Apache-2.0` | clipboard in text inputs (feature `game`) |
| `windows` | 0.101 | `MIT OR Apache-2.0` | Media Foundation video BGA, Windows only |
| `winresource` | 0.1 | `MIT` | build script: embed the icon resource |

`zip` 9.x is MIT-only (the 2.x track was `MIT OR Apache-2.0`); its MSRV
1.89 is below this crate's `rust-version = 1.100.1`. With
`default-features = false` and only `deflate-flate2-zlib-rs`, its dependency
tree is the deflate reader (`flate2` + `zlib-rs`, Zlib), `crc32fast`,
`indexmap`/`memchr`/`typed-path` and the other permissive families covered by
the catch-all row below; no compression writer or crypto backend is enabled.

`encoding_rs` carries the additional `BSD-3-Clause` condition for its
WHATWG-derived encoding data; all three notices (Apache-2.0 / MIT /
BSD-3-Clause) apply to that crate.

## Transitive dependencies requiring explicit notice

| Component | License | Why it is called out |
|---|---|---|
| `symphonia`, `symphonia-bundle-*`, `symphonia-codec-*`, `symphonia-format-*`, `symphonia-core`, `symphonia-metadata` (pulled in through rodio's `mp3`, `mp4`, `flac`, `vorbis`, `wav` features) | **`MPL-2.0`** | File-level copyleft: distribution in executable form requires the covered source to be made available and recipients to be informed how to obtain it (§3.2), plus retention of notices (§3.4). Full text: `LICENSE-MPL-2.0`. |
| `cpal` (rodio's `playback` backend) | `Apache-2.0` | Apache-2.0 §4 retention of copyright, patent, trademark and attribution notices, and copy of the license. |
| `serde`, `itoa`, `ryu`, `memchr` (pulled in through `serde_json`) | permissive (MIT / Apache-2.0 family) | Same "retain copyright notice and license text" obligation. |
| `naga`, `wgpu-core`, `wgpu-hal`, `wgpu-types`, `windows-sys`, `bytemuck_derive` and the rest of the Cargo graph | permissive (MIT / Apache-2.0 / Zlib / BSD-3-Clause / ISC family) | Same "retain copyright notice and license text" obligation; not verified crate-by-crate in this document. |

### MPL-2.0 source availability

The MPL-2.0 covered software is the unmodified upstream Symphonia crates, not
files of this project. Its Source Code Form is obtainable by resolving
`Cargo.toml` (the rodio feature list determines the exact `symphonia-*` crates
and versions) and downloading the corresponding `.crate` source packages from
crates.io, or from the upstream repository at
`https://github.com/pdeljanov/Symphonia`. The source of this repository is
published at the GitHub repository that produced the Release. The full license
text is shipped as `LICENSE-MPL-2.0`.

## What each license family requires here

| Family | Requirement | How this distribution satisfies it |
|---|---|---|
| MIT, BSD-3-Clause, Zlib, ISC | Copyright notice and license text in all copies or substantial portions | This notice file plus the license texts in the release zip's `LICENSE/` folder |
| Apache-2.0 | Copy of the license; retention of all copyright/patent/trademark/attribution notices; reproduction of upstream NOTICE content where present; marking modified files | `LICENSE/LICENSE-APACHE` in the release zip; no upstream crate source files are modified or vendored here |
| MPL-2.0 | Retain notices (§3.4); executable-form distribution must be accompanied by information on obtaining Source Code Form (§3.2) | § above; `LICENSE/LICENSE-MPL-2.0` in the release zip |
| OFL-1.1 | Copyright notice and full license text with every copy of the Font Software; Reserved Font Name restrictions; font remains under OFL | `assets/fonts/OFL.txt`; see `assets/fonts/FONT-NOTICES.md` |

## Fonts

Two font files are shipped in `assets/fonts/`. Their copyright holders,
reserved names and license texts are recorded in
`assets/fonts/FONT-NOTICES.md`, with the OFL full text in `assets/fonts/OFL.txt`
and the Apache-2.0 full text in `LICENSE/LICENSE-APACHE`.

## Not part of the distributed binaries

- GitHub Actions workflow references (`actions/checkout`,
  `dtolnay/rust-toolchain`, `actions/upload-artifact`,
  `softprops/action-gh-release`) are hosted service references, not code
  compiled into or shipped inside the release zip.
- `tools/make_demo.py` uses only the Python standard library. Regenerating the
  demo song additionally requires `ffmpeg`/libvorbis, which is not distributed.
- The bundled demo song is synthesised locally and contains no third-party
  music.
- O2Mania 1.4.2 is a closed-source program used as a reverse-engineering
  reference for behaviour (judgement windows, internal channel mapping, etc.);
  no code from it is included. BMS/BM98 format specifications, OutFox channel
  tables, bmsrs documentation and similar public documentation were used as
  specifications only, without copying source code.

## Scope and how to regenerate a complete list

This notice covers the direct dependency declarations and the transitive
components with obligations beyond "retain the notice". It is **not** a
crate-by-crate enumeration of the roughly 300 packages Cargo resolves for the
`game` feature. To generate an exhaustive, version-pinned list for a specific
build, run from a machine with the Rust toolchain:

```bash
cargo install --locked cargo-about
cargo about init
cargo about generate about.hbs > third-party-notices.html
# or: cargo metadata --format-version 1 | jq '.packages[] | {name, version, license}'
```

The generated output should be checked against, and can replace, this file for
release attachments. No GPL/LGPL/AGPL-licensed code is knowingly linked into
the binaries: WenQuanYi Micro Hei is dual-licensed Apache-2.0 / GPLv3 with a
font-embedding exception, and this distribution uses the Apache-2.0 option.
