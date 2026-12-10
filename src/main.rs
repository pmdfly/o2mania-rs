// No black console window behind the game on Windows. Startup diagnostics go
// to o2mania-rs.log beside the exe instead (see log_line below).
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use o2mania_rs::chart::LANE_COUNT;
use o2mania_rs::config::{Config, HELP};
use o2mania_rs::draw::Viewport;
use o2mania_rs::game::{self, App, Input, Screen};
use o2mania_rs::gfx::Gfx;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use winit::event::{ElementState, Event, KeyboardInput, VirtualKeyCode as Vk, WindowEvent};
use winit::event_loop::{ControlFlow, EventLoop};
use winit::window::WindowBuilder;

const LANE_VK: [Vk; LANE_COUNT] = [Vk::S, Vk::D, Vk::F, Vk::Space, Vk::J, Vk::K, Vk::L];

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

fn main() {
    let config: Config = match Config::parse_args() {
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

    let event_loop = EventLoop::new();
    let window = match WindowBuilder::new()
        .with_title("O2Mania-rs | O2Jam 7-key (wgpu)")
        .with_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 800.0f64))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            log_line(&format!("[window] cannot create window: {e:?}"));
            return;
        }
    };

    let mut gfx = match Gfx::new(&window) {
        Ok(g) => g,
        Err(e) => {
            log_line(&format!("[wgpu] cannot start renderer: {e}"));
            return;
        }
    };
    log_line("[wgpu] renderer ready");

    let mut app = App::new(config);
    let mut held: HashSet<Vk> = HashSet::new();
    let mut just: Vec<Vk> = Vec::new();
    let mut frame_input = Input::default();
    let mut gpu_error_logged = false;

    event_loop.run(move |event, _, control_flow| {
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                control_flow.set_exit();
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } => {
                gfx.resize(size.width, size.height);
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        input: KeyboardInput { state, virtual_keycode: Some(vk), .. },
                        ..
                    },
                ..
            } => {
                if state == ElementState::Pressed {
                    if held.insert(vk) {
                        just.push(vk);
                    }
                } else {
                    held.remove(&vk);
                }
            }
            Event::MainEventsCleared => {
                let mut input = Input::default();
                for (lane, key) in LANE_VK.iter().enumerate() {
                    input.lane_down[lane] = held.contains(key);
                }
                for vk in just.drain(..) {
                    match vk {
                        Vk::Up => input.up = true,
                        Vk::Down => input.down_key = true,
                        Vk::Left => input.left = true,
                        Vk::Right => input.right = true,
                        Vk::Return | Vk::NumpadEnter => input.enter = true,
                        Vk::P => input.pause = true,
                        Vk::Escape => {
                            input.pause = true;
                            input.escape = true;
                        }
                        _ => {}
                    }
                }
                frame_input = input;
                *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16));
                window.request_redraw();
            }
            Event::RedrawRequested(_) => {
                let size = window.inner_size();
                let vp = Viewport {
                    w: size.width.max(1) as f32,
                    h: size.height.max(1) as f32,
                };
                game::update(&mut app, &frame_input);
                let frame = o2mania_rs::render::build(&app, vp);
                let bga = match &app.screen {
                    Screen::Playing(p) => p.bga.as_ref(),
                    _ => None,
                };
                if let Err(e) = gfx.draw(&frame, app.font.as_ref(), bga, vp) {
                    if !gpu_error_logged {
                        log_line(&format!("[wgpu] {e}"));
                        gpu_error_logged = true;
                    }
                }
            }
            _ => {}
        }
    });
}
