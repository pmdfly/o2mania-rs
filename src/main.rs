// No black console window behind the game on Windows. Startup diagnostics go
// to o2mania-rs.log beside the exe instead (see log_line below).
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use macroquad::prelude::*;
use o2mania_rs::config::{Config, HELP};
use o2mania_rs::game::{self, App};

#[cfg(target_os = "windows")]
fn log_line(line: &str) {
    use std::io::Write;
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let path = dir.join("o2mania-rs.log");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn log_line(line: &str) {
    eprintln!("{line}");
}

fn window_conf() -> Conf {
    Conf {
        window_title: "O2Mania-rs | O2Jam 7-key".to_string(),
        window_width: 1280,
        window_height: 800,
        ..Default::default()
    }
}

#[macroquad::main(window_conf)]
async fn main() {
    let config = match Config::parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            log_line(&format!("{e}\n\n{HELP}"));
            return;
        }
    };
    if !config.songs_dir.exists() {
        log_line(&format!(
            "[songs] folder not found: {} (use --songs <DIR>)",
            config.songs_dir.display()
        ));
    }
    let mut app = App::new(config);
    loop {
        game::update(&mut app);
        o2mania_rs::render::draw(&app);
        next_frame().await;
    }
}
