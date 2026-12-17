//! Headless inspection tool. Useful for validating a real O2Jam song folder
//! before trying to play it, and for recovering samples from an OJM.
//!
//!   ojninfo song.ojn [--difficulty <D>] [--extract DIR] [--encoding <E>]
//!                     [--m30-32-plain]
//!   ojninfo song.ojm [--extract DIR] [--encoding <E>] [--m30-32-plain]
//!
//! Full option list is in USAGE below.

use o2mania_rs::binary::{set_text_encoding, TextEncoding};
use o2mania_rs::chart::Chart;
use o2mania_rs::ojm::{M30Mode, SampleBank};
use o2mania_rs::ojn::{Difficulty, OjnFile};
use std::path::{Path, PathBuf};

const USAGE: &str = "\
usage: ojninfo <file.ojn|file.ojm> [options]

  --difficulty <D>   easy | normal | hard (default: hard)
  --extract <DIR>    write decoded samples to DIR
  --encoding <E>     auto | utf8 | gbk | euc-kr | big5 | shift-jis | latin1
  --m30-32-plain     treat M30 encryption_flag=32 as plain Ogg
  --help             show this text
";

struct Args {
    file: PathBuf,
    difficulty: Difficulty,
    extract: Option<PathBuf>,
    mode: M30Mode,
    encoding: TextEncoding,
}

fn parse_args() -> Result<Option<Args>, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut file = None;
    let mut difficulty = Difficulty::Hard;
    let mut extract = None;
    let mut mode = M30Mode::Auto;
    let mut encoding = TextEncoding::Auto;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--difficulty" | "-d" => {
                i += 1;
                let v = args.get(i).ok_or("--difficulty needs a value")?;
                difficulty = Difficulty::parse(v).ok_or_else(|| format!("bad difficulty `{v}`"))?;
            }
            "--extract" => {
                i += 1;
                extract = Some(PathBuf::from(args.get(i).ok_or("--extract needs a value")?));
            }
            "--encoding" => {
                i += 1;
                let v = args.get(i).ok_or("--encoding needs a value")?;
                encoding = TextEncoding::parse(v).ok_or_else(|| format!("bad encoding `{v}`"))?;
            }
            "--m30-32-plain" => mode = M30Mode::Plain32,
            other if other.starts_with('-') => return Err(format!("unknown option `{other}`")),
            other => file = Some(PathBuf::from(other)),
        }
        i += 1;
    }
    Ok(Some(Args {
        file: file.ok_or("missing input file")?,
        difficulty,
        extract,
        mode,
        encoding,
    }))
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

fn extract_samples(bank: &SampleBank, dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut ids: Vec<u32> = bank.samples.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        let s = &bank.samples[&id];
        let path = dir.join(format!("{:04}_{}", id, safe_name(&s.name)));
        std::fs::write(&path, &s.data)?;
        println!("  wrote {} ({} bytes)", path.display(), s.data.len());
    }
    Ok(())
}

fn print_bank(bank: &SampleBank) {
    println!("  format        : {}", bank.format.label());
    println!("  encryption    : flag {}", bank.encryption_flag);
    println!("  samples       : {}", bank.len());
    if let Some(r) = bank.bgm_ref {
        println!("  BGM ref       : {r} (whole-song Ogg; no W-bank keysounds)");
    }
    let mut ids: Vec<u32> = bank.samples.keys().copied().collect();
    ids.sort_unstable();
    for id in ids.iter().take(12) {
        let s = &bank.samples[id];
        let magic = if s.data.starts_with(b"OggS") {
            "OggS"
        } else if s.data.starts_with(b"RIFF") {
            "RIFF"
        } else {
            "????"
        };
        println!(
            "    ref {:>4}  codec {:>2}  {:>8} bytes  {:<5}  {}",
            id, s.codec_code, s.data.len(), magic, s.name
        );
    }
    if ids.len() > 12 {
        println!("    ... {} more", ids.len() - 12);
    }
    for w in &bank.warnings {
        println!("  ! {w}");
    }
}

fn print_chart(chart: &Chart) {
    println!("  difficulty    : {}", chart.difficulty.label());
    println!("  level / bpm   : {} / {:.2}", chart.level, chart.base_bpm);
    println!("  playable notes: {}", chart.notes.len());
    println!("  autoplay keys : {}", chart.auto.len());
    println!("  timing points : {}", chart.timings.len());
    println!("  judgement pts : {}", chart.total_judgement_points);
    println!("  duration      : {:.2}s", chart.duration_ms / 1000.0);
    if let Some(first) = chart.notes.first() {
        println!("  first note    : {:.1}ms  lane {}  ref {}", first.time_ms, first.lane, first.sample_ref);
    }
    if let Some(last) = chart.notes.last() {
        println!("  last note     : {:.1}ms", last.end_ms());
    }
    let holds = chart
        .notes
        .iter()
        .filter(|n| matches!(n.kind, o2mania_rs::chart::NoteKind::Hold { .. }))
        .count();
    println!("  long notes    : {holds}");
}

fn run(args: Args) -> Result<(), String> {
    set_text_encoding(args.encoding);
    let ext = args
        .file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "ojn" => {
            let ojn = OjnFile::load(&args.file).map_err(|e| e.to_string())?;
            let h = &ojn.header;
            println!("OJN  {}", args.file.display());
            println!("  id / version  : {} / {:.2}", h.song_id, h.encode_version);
            println!("  title         : {}", h.title);
            println!("  artist        : {}", h.artist);
            println!("  noter         : {}", h.noter);
            println!("  genre         : {}", h.genre_name());
            println!("  bpm           : {:.2}", h.bpm);
            println!("  levels        : E{} N{} H{}", h.levels[0], h.levels[1], h.levels[2]);
            println!("  ojm file      : {}", h.ojm_file);
            println!("  offsets       : {:?}", h.note_offsets);
            println!("  cover / thumb : {} / {} bytes", h.cover_size, h.thumbnail_size);
            println!("  encrypted     : {}", ojn.encrypted);
            for d in Difficulty::ALL {
                match ojn.packages(d) {
                    Ok(p) => println!("  {} packages: {}", d.label(), p.len()),
                    Err(e) => println!("  {} packages: error {e}", d.label()),
                }
            }
            println!("\nCHART");
            match Chart::build(&ojn, args.difficulty) {
                Ok(c) => print_chart(&c),
                Err(e) => println!("  cannot build: {e}"),
            }

            let ojm_path = args.file.parent().unwrap_or(Path::new(".")).join(&h.ojm_file);
            let ojm_path = if ojm_path.is_file() {
                ojm_path
            } else {
                args.file.with_extension("ojm")
            };
            if ojm_path.is_file() {
                println!("\nSAMPLE BANK  {}", ojm_path.display());
                match SampleBank::load_with(&ojm_path, args.mode) {
                    Ok(bank) => {
                        print_bank(&bank);
                        if let Some(dir) = &args.extract {
                            extract_samples(&bank, dir).map_err(|e| e.to_string())?;
                        }
                    }
                    Err(e) => println!("  cannot load: {e}"),
                }
            } else {
                println!("\nSAMPLE BANK  (not found: {})", ojm_path.display());
            }
        }
        "ojm" => {
            println!("OJM  {}", args.file.display());
            let bank = SampleBank::load_with(&args.file, args.mode).map_err(|e| e.to_string())?;
            print_bank(&bank);
            if let Some(dir) = &args.extract {
                extract_samples(&bank, dir).map_err(|e| e.to_string())?;
            }
        }
        other => return Err(format!("unsupported extension `.{other}` (expected .ojn or .ojm)")),
    }
    Ok(())
}

fn main() {
    match parse_args().and_then(|a| a.map(run).transpose()) {
        Ok(_) => {}
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}
