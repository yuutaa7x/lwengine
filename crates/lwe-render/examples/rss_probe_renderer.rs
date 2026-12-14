//! Renderer probe: drive the real `Renderer` (attach -> configure -> present)
//! against a self-owned window and print RSS at each step.
//!
//! Used to verify the attach path presents, and to measure NFR-4 memory for the
//! GPU (shader/video) path without a desktop shell. Runs ~6 s then exits.

use std::process;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lwe_core::config::Fit;
use lwe_core::monitor::MonitorId;
use lwe_core::native::NativeWindow;
use lwe_render::{Nv12Planes, Renderer, builtin_shader};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::Window;

fn main() {
    let event_loop = EventLoop::new().unwrap();
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App { ran: false };
    event_loop.run_app(&mut app).unwrap();
}

struct ProbeWindow {
    window: Arc<Window>,
    monitor: MonitorId,
}

impl std::fmt::Debug for ProbeWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeWindow").finish_non_exhaustive()
    }
}

impl HasWindowHandle for ProbeWindow {
    fn window_handle(
        &self,
    ) -> Result<winit::raw_window_handle::WindowHandle<'_>, winit::raw_window_handle::HandleError>
    {
        self.window.window_handle()
    }
}

impl HasDisplayHandle for ProbeWindow {
    fn display_handle(
        &self,
    ) -> Result<winit::raw_window_handle::DisplayHandle<'_>, winit::raw_window_handle::HandleError>
    {
        self.window.display_handle()
    }
}

use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};

impl NativeWindow for ProbeWindow {
    fn size(&self) -> (u32, u32) {
        let size = self.window.inner_size();
        (size.width.max(1), size.height.max(1))
    }

    fn monitor(&self) -> &MonitorId {
        &self.monitor
    }

    fn is_alive(&self) -> bool {
        true
    }
}

struct App {
    ran: bool,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.ran {
            return;
        }
        self.ran = true;
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Renderer RSS probe")
                        .with_inner_size(LogicalSize::new(1920.0, 1080.0)),
                )
                .unwrap(),
        );
        println!("after_window: {:.1} MB", rss());

        let mut renderer = match Renderer::new(&[]) {
            Ok(renderer) => renderer,
            Err(error) => {
                eprintln!("Renderer::new: {error}");
                event_loop.exit();
                return;
            }
        };
        println!("after_renderer_new: {:.1} MB", rss());

        let probe = Arc::new(ProbeWindow {
            window: Arc::clone(&window),
            monitor: MonitorId::from_str("PROBE:0x0").unwrap(),
        });
        if let Err(error) = renderer.attach(1, probe) {
            eprintln!("attach: {error}");
            event_loop.exit();
            return;
        }
        println!("after_attach: {:.1} MB", rss());
        println!("adapter: {:?}", renderer.adapter_info());

        // The content type under test comes from argv[1] (default: shader), so
        // each measurement runs in a fresh process and measures only that
        // content type instead of inheriting the previous phase's blocks.
        let kind = std::env::args()
            .nth(1)
            .unwrap_or_else(|| "shader".to_owned());
        let size = (1920u32, 1080u32);
        match kind.as_str() {
            "image" => {
                let rgba = vec![128u8; (size.0 * size.1 * 4) as usize];
                if let Err(error) = renderer.set_image(1, size, &rgba, Fit::Cover) {
                    eprintln!("set_image: {error}");
                    event_loop.exit();
                    return;
                }
            }
            "video" => {
                let (luma, chroma) = nv12_frame(size);
                let planes = Nv12Planes {
                    size,
                    luma: &luma,
                    chroma: &chroma,
                };
                if let Err(error) = renderer.update_video(1, planes, Fit::Cover) {
                    eprintln!("update_video: {error}");
                    event_loop.exit();
                    return;
                }
            }
            _ => match builtin_shader("plasma") {
                Some(source) => {
                    if let Err(error) = renderer.set_shader(1, source) {
                        eprintln!("set_shader: {error}");
                        event_loop.exit();
                        return;
                    }
                }
                None => {
                    eprintln!("no builtin plasma shader");
                    event_loop.exit();
                    return;
                }
            },
        }
        println!("after_set_{kind}: {:.1} MB", rss());
        render_for(&mut renderer, &kind, Duration::from_secs(6));

        println!("final: {:.1} MB", rss());
        event_loop.exit();
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _id: winit::window::WindowId,
        _event: WindowEvent,
    ) {
    }
}

fn render_for(renderer: &mut Renderer, label: &str, duration: Duration) {
    let started = Instant::now();
    let mut frames = 0u32;
    while started.elapsed() < duration {
        renderer.render_all();
        frames += 1;
        std::thread::sleep(Duration::from_millis(16));
    }
    println!("phase={label} frames={frames}: {:.1} MB", rss());
}

fn nv12_frame(size: (u32, u32)) -> (Vec<u8>, Vec<u8>) {
    let luma = vec![16u8; (size.0 * size.1) as usize];
    let chroma = vec![128u8; (size.0.div_ceil(2) * size.1.div_ceil(2) * 2) as usize];
    (luma, chroma)
}

fn rss() -> f64 {
    let pid = process::id();
    let out = process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("(Get-Process -Id {pid}).WorkingSet64/1MB"),
        ])
        .output();
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            s.parse::<f64>().unwrap_or(0.0)
        }
        Err(_) => 0.0,
    }
}
