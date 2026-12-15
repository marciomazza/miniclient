//! `MINI_HEADED` windows and `MINI_SLOWMO_MS` pauses. AppKit lets only the main thread create
//! windows, while Servo runs on a thread of its own: the main thread builds each window and its
//! rendering context in [`pump`], and Servo's thread paints into it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use servo::{RenderingContext, WindowRenderingContext};
use tokio::sync::oneshot;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{Window, WindowId};

/// The pause `MINI_SLOWMO_MS` asks for after each page action, or why its value is unusable.
pub(crate) fn slowmo() -> Result<Duration, String> {
    parse_slowmo(std::env::var("MINI_SLOWMO_MS").ok().as_deref())
}

fn parse_headed(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

fn parse_slowmo(value: Option<&str>) -> Result<Duration, String> {
    let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
        return Ok(Duration::ZERO);
    };
    value
        .trim()
        .parse()
        .map(Duration::from_millis)
        .map_err(|_| {
            format!("MINI_SLOWMO_MS must be a whole number of milliseconds, not {value:?}")
        })
}

/// Set once a thread serves windows; until then every page runs headless.
static SERVED: AtomicBool = AtomicBool::new(false);
/// Windows Servo's thread waits for, which the serving thread opens on its next [`pump`].
static REQUESTS: Mutex<Vec<oneshot::Sender<Opened>>> = Mutex::new(Vec::new());

thread_local! {
    // Leaked: dropping windows while the thread tears down its locals aborts the process.
    static HOST: Cell<Option<&'static RefCell<Host>>> = const { Cell::new(None) };
}

/// Makes the calling thread, which must be the main one, serve the windows `MINI_HEADED` asks
/// for. Answers whether it does; the thread must then call [`pump`] every few milliseconds.
pub fn serve() -> Result<bool, String> {
    if !parse_headed(std::env::var("MINI_HEADED").ok().as_deref()) {
        return Ok(false);
    }
    if HOST.get().is_none() {
        HOST.set(Some(Box::leak(Box::new(RefCell::new(Host::new()?)))));
    }
    SERVED.store(true, Ordering::Release);
    Ok(true)
}

/// Opens the windows requested since the last call, closes those of closed pages and serves
/// the OS events of the rest. Does nothing on a thread that does not [`serve`].
pub fn pump() {
    let Some(host) = HOST.get() else { return };
    let Host {
        event_loop,
        windows,
    } = &mut *host.borrow_mut();
    event_loop.pump_app_events(Some(Duration::ZERO), windows);
}

/// A new page's window, or `None` while no thread serves windows. Called on Servo's thread.
pub(crate) fn request_window() -> Option<oneshot::Receiver<Opened>> {
    if !SERVED.load(Ordering::Acquire) {
        return None;
    }
    let (reply, rx) = oneshot::channel();
    REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(reply);
    Some(rx)
}

/// The window a page renders into, closed once this is dropped.
pub(crate) struct PageWindow {
    pub rendering: Rc<dyn RenderingContext>,
    pub scale: f32,
    _alive: Arc<()>,
}

pub(crate) struct Opened(Result<(WindowRenderingContext, f32, Arc<()>), String>);

// SAFETY: the rendering context moves whole to Servo's thread, so none of its `Rc`s stays
// shared with the main thread, and its GL context is current on no thread until Servo's.
unsafe impl Send for Opened {}

impl Opened {
    pub(crate) fn into_window(self) -> Result<PageWindow, String> {
        let (rendering, scale, alive) = self.0?;
        Ok(PageWindow {
            rendering: Rc::new(rendering),
            scale,
            _alive: alive,
        })
    }
}

struct Host {
    event_loop: EventLoop<()>,
    windows: Windows,
}

impl Host {
    fn new() -> Result<Self, String> {
        if !on_main_thread() {
            return Err("MINI_HEADED needs the browser created on the main thread".into());
        }
        Ok(Self {
            event_loop: EventLoop::new().map_err(|e| e.to_string())?,
            windows: Windows(Vec::new()),
        })
    }
}

/// Each window with the liveness of its page. Pages take no input from their window, only
/// from the test.
struct Windows(Vec<(Window, Weak<()>)>);

impl ApplicationHandler for Windows {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let requests = std::mem::take(&mut *REQUESTS.lock().unwrap_or_else(|e| e.into_inner()));
        for reply in requests {
            reply.send(Opened(self.open(event_loop))).ok();
        }
        // Dropping a window closes it.
        self.0.retain(|(_, alive)| alive.strong_count() > 0);
    }
}

impl Windows {
    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<(WindowRenderingContext, f32, Arc<()>), String> {
        let window = event_loop
            .create_window(
                Window::default_attributes()
                    .with_title("mini")
                    // The size of the headless viewport, so layout matches.
                    .with_inner_size(LogicalSize::new(1280, 800)),
            )
            .map_err(|e| e.to_string())?;
        let rendering = WindowRenderingContext::new(
            event_loop.display_handle().map_err(|e| e.to_string())?,
            window.window_handle().map_err(|e| e.to_string())?,
            window.inner_size(),
        )
        .map_err(|e| format!("{e:?}"))?;
        // Servo's thread makes the context current before each paint; it must not stay
        // current here too.
        rendering
            .surfman_details()
            .0
            .make_no_context_current()
            .map_err(|e| format!("{e:?}"))?;
        let scale = window.scale_factor() as f32;
        let alive = Arc::new(());
        self.0.push((window, Arc::downgrade(&alive)));
        Ok((rendering, scale, alive))
    }
}

fn on_main_thread() -> bool {
    #[cfg(target_os = "macos")]
    // SAFETY: a plain query of the calling thread.
    return unsafe { libc::pthread_main_np() } == 1;
    #[cfg(target_os = "linux")]
    // gettid() came in glibc 2.30, newer than the wheel's manylinux 2.28 floor.
    // SAFETY: plain queries of the calling process and thread.
    return unsafe { libc::getpid() as libc::c_long == libc::syscall(libc::SYS_gettid) };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    return false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headed_is_off_unless_set_to_something_but_zero() {
        assert!(!parse_headed(None));
        assert!(!parse_headed(Some("")));
        assert!(!parse_headed(Some("0")));
        assert!(parse_headed(Some("1")));
    }

    #[test]
    fn slowmo_is_off_when_unset() {
        assert_eq!(parse_slowmo(None), Ok(Duration::ZERO));
        assert_eq!(parse_slowmo(Some("")), Ok(Duration::ZERO));
    }

    #[test]
    fn slowmo_reads_milliseconds() {
        assert_eq!(parse_slowmo(Some("250")), Ok(Duration::from_millis(250)));
    }

    #[test]
    fn slowmo_rejects_a_value_that_is_not_milliseconds() {
        let err = parse_slowmo(Some("1s")).unwrap_err();
        assert!(err.contains("MINI_SLOWMO_MS"), "{err}");
    }
}
