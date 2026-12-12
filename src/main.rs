// No black console window behind the game on Windows. Startup diagnostics go
// to o2mania-rs.log beside the exe instead (see log_line below).
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use o2mania_rs::chart::LANE_COUNT;
use o2mania_rs::config::Config;
use o2mania_rs::draw::Viewport;
use o2mania_rs::game::{self, App, Input, Screen};
use o2mania_rs::gfx::Gfx;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};
use winit::event::{
    ElementState, Event, Ime, KeyboardInput, MouseButton, MouseScrollDelta, VirtualKeyCode as Vk,
    WindowEvent,
};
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
    // No command-line flags at all. Offset / volume / speed live in the GUI
    // settings, song folders in the library manager, auto-play on a button.
    let config = Config::load();
    if !config.songs_dir.exists() {
        log_line(&format!(
            "[songs] default folder not found: {} (add one in the library manager)",
            config.songs_dir.display()
        ));
    }

    let event_loop = EventLoop::new();
    let window = match WindowBuilder::new()
        .with_title("o2mania-rs")
        .with_inner_size(winit::dpi::LogicalSize::new(1280.0f64, 800.0f64))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            log_line(&format!("[window] cannot create window: {e:?}"));
            return;
        }
    };
    // winit 0.28 的 IME 需要在窗口上显式允许；否则中文/日文/韩文候选
    // 只会留下拼音/假名等 ASCII 按键，提交后的字符进不了输入框。
    window.set_ime_allowed(true);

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
    let mut typed: Vec<char> = Vec::new();
    // IME 提交走 Ime::Commit；部分平台还会为同一批字符补发
    // ReceivedCharacter，用短时队列吞掉重复，避免中文被打两遍。
    let mut ime_active = false;
    let mut ime_skip: VecDeque<char> = VecDeque::new();
    let mut ime_skip_until: Option<Instant> = None;
    let mut mouse: (f32, f32) = (0.0, 0.0);
    let mut clicks: Vec<(f32, f32)> = Vec::new();
    let mut double_clicks: Vec<(f32, f32)> = Vec::new();
    let mut wheel = 0i32;
    let mut right_click: Option<(f32, f32)> = None;
    let mut last_click: Option<(Instant, f32, f32)> = None;
    let mut last_frame = Instant::now();
    let mut frame_input = Input::default();
    let mut gpu_error_logged = false;
    // Redraw only when something changed or something is actually moving.
    // A static song-select screen parked in the background must not keep
    // rebuilding the scene and submitting identical frames 60 times a second.
    let mut dirty = true;
    let mut animating = false;
    let mut focused = true;

    event_loop.run(move |event, _, control_flow| {
        if let Event::WindowEvent { event: we, .. } = &event {
            if let WindowEvent::Focused(f) = we {
                focused = *f;
            } else {
                dirty = true;
            }
        }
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
            Event::WindowEvent {
                event: WindowEvent::CursorMoved { position, .. },
                ..
            } => {
                // CursorMoved and inner_size() are both in physical pixels on
                // winit 0.28, so these coordinates match the render viewport.
                mouse = (position.x as f32, position.y as f32);
            }
            Event::WindowEvent {
                event: WindowEvent::MouseInput { state: ElementState::Pressed, button, .. },
                ..
            } => match button {
                MouseButton::Left => {
                    let now = Instant::now();
                    let is_double = last_click.map_or(false, |(t, x, y)| {
                        now.duration_since(t) < Duration::from_millis(350)
                            && (mouse.0 - x).abs() < 8.0
                            && (mouse.1 - y).abs() < 8.0
                    });
                    if is_double {
                        double_clicks.push(mouse);
                        last_click = None;
                    } else {
                        clicks.push(mouse);
                        last_click = Some((now, mouse.0, mouse.1));
                    }
                }
                MouseButton::Right => right_click = Some(mouse),
                _ => {}
            },
            Event::WindowEvent {
                event: WindowEvent::MouseWheel { delta, .. },
                ..
            } => {
                // Wheels report LineDelta, touchpads PixelDelta; both occur in
                // practice and must move the list. Positive = scroll up.
                let d = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as f32,
                };
                wheel += if d > 0.0 { -1 } else if d < 0.0 { 1 } else { 0 };
            }
            Event::WindowEvent {
                event: WindowEvent::ReceivedCharacter(c),
                ..
            } => {
                // Enter / Backspace / Tab also emit a control character; those
                // are handled as key edges. Direct Unicode characters reach
                // here; IME committed text is handled by Ime::Commit below.
                if !c.is_control() {
                    if let Some(t) = ime_skip_until {
                        if Instant::now() >= t {
                            ime_skip.clear();
                            ime_skip_until = None;
                        }
                    }
                    if !ime_active {
                        if let Some(&front) = ime_skip.front() {
                            if front == c {
                                ime_skip.pop_front();
                            } else {
                                ime_skip.clear();
                                ime_skip_until = None;
                                typed.push(c);
                            }
                        } else {
                            typed.push(c);
                        }
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Enabled),
                ..
            } => {
                ime_active = true;
                ime_skip.clear();
                ime_skip_until = None;
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Preedit(_, _)),
                ..
            } => {
                ime_active = true;
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Commit(s)),
                ..
            } => {
                ime_skip.clear();
                for ch in s.chars() {
                    if !ch.is_control() {
                        typed.push(ch);
                        ime_skip.push_back(ch);
                    }
                }
                ime_skip_until = Some(Instant::now() + Duration::from_millis(120));
            }
            Event::WindowEvent {
                event: WindowEvent::Ime(Ime::Disabled),
                ..
            } => {
                ime_active = false;
            }
            Event::MainEventsCleared => {
                if ime_skip_until.map_or(false, |t| Instant::now() >= t) {
                    ime_skip.clear();
                    ime_skip_until = None;
                }
                let mut input = Input::default();
                input.typed = std::mem::take(&mut typed);
                input.mouse = mouse;
                input.click = clicks.drain(..).next();
                input.double_click = double_clicks.drain(..).next();
                input.wheel = std::mem::take(&mut wheel);
                // 坐标原样交给 game.rs：选曲界面落在歌曲行上弹右键菜单，
                // 其余界面由 game.rs 转成「返回」。
                input.right_click = right_click.take();
                for (lane, key) in LANE_VK.iter().enumerate() {
                    input.lane_down[lane] = held.contains(key);
                }
                for vk in just.drain(..) {
                    // A tap shorter than one frame is invisible in `held`, but
                    // it still happened: record it as an edge so the keysound
                    // is not swallowed.
                    if let Some(lane) = LANE_VK.iter().position(|&k| k == vk) {
                        input.lane_pressed[lane] = true;
                    }
                    match vk {
                        Vk::Up => input.up = true,
                        Vk::Down => input.down_key = true,
                        Vk::Left => input.left = true,
                        Vk::Right => input.right = true,
                        Vk::Return | Vk::NumpadEnter => input.enter = true,
                        Vk::Tab => input.tab = true,
                        Vk::A => input.add = true,
                        Vk::R => input.rename = true,
                        Vk::E => input.toggle = true,
                        Vk::Delete => input.delete = true,
                        Vk::Back => input.backspace = true,
                        Vk::Escape => input.escape = true,
                        // 游玩界面调整音符下落倍率，每次按下走一步。
                        Vk::Minus => input.slower = true,
                        Vk::Equals => input.faster = true,
                        _ => {}
                    }
                }
                frame_input = input;
                // Play needs a steady clock (notes, judgement, keysounds, FPS).
                // Select only needs frames while a clipped line is scrolling.
                let playing = matches!(app.screen, Screen::Playing(_));
                let animate = playing || (animating && focused);
                if dirty {
                    dirty = false;
                    window.request_redraw();
                }
                *control_flow = if animate {
                    ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16))
                } else {
                    ControlFlow::Wait
                };
            }
            Event::RedrawRequested(_) => {
                let now = Instant::now();
                let dt = now.duration_since(last_frame).as_secs_f64();
                last_frame = now;
                if dt > 0.0 && dt < 1.0 {
                    // 指数平滑，避免窗口拖动 / 掉帧时数字跳得没法看。
                    app.fps = app.fps * 0.9 + (1.0 / dt) * 0.1;
                }
                let size = window.inner_size();
                let vp = Viewport {
                    w: size.width.max(1) as f32,
                    h: size.height.max(1) as f32,
                };
                // Hits come from the SAME layout pass that draws the scene.
                // A click can switch screen, so rebuild afterwards to keep the
                // displayed frame and the next frame's hit regions in sync.
                let scene = o2mania_rs::render::build(&app, vp, mouse);
                game::update(&mut app, &frame_input, &scene.hits);
                let scene = o2mania_rs::render::build(&app, vp, mouse);
                // `cover_songs` is exactly the on-screen window of rows, so the
                // cache decodes those songs only -- not every matching song.
                let covers_changed = app.ensure_covers(&scene.cover_songs);
                let bga = match &app.screen {
                    Screen::Playing(p) => p.bga.as_ref(),
                    _ => None,
                };
                match gfx.draw(&scene.draws, &app.font, bga, &app.covers, vp) {
                    Ok(a) => animating = a,
                    Err(e) => {
                        animating = false;
                        if !gpu_error_logged {
                            log_line(&format!("[wgpu] {e}"));
                            gpu_error_logged = true;
                        }
                    }
                }
                // `update` may just have switched to Play, and `animating` is
                // only known after the draw: decide the next frame from the
                // fresh state so neither case stalls on ControlFlow::Wait.
                if covers_changed
                    || matches!(app.screen, Screen::Playing(_))
                    || (animating && focused)
                {
                    *control_flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(16));
                    window.request_redraw();
                } else {
                    *control_flow = ControlFlow::Wait;
                }
            }
            _ => {}
        }
    });
}
