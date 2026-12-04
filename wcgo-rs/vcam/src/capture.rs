//! Camera capture thread for the virtual camera: keeps the latest frame as RGB24.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use wcgo::video::Webcam;

use crate::log;

pub const FRAME_W: u32 = 640;
pub const FRAME_H: u32 = 480;

pub struct Capture {
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    /// Opens the camera on a background thread and streams 640x480 frames. If the
    /// camera is missing or busy it keeps retrying every 2 seconds.
    pub fn start() -> Capture {
        let stop = Arc::new(AtomicBool::new(false));
        let latest: Arc<Mutex<Option<Arc<Vec<u8>>>>> = Arc::new(Mutex::new(None));
        let (s, l) = (stop.clone(), latest.clone());
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match run(&s, &l) {
                    Ok(()) => {}
                    Err(e) => log::line(&format!("camera: {e}")),
                }
                for _ in 0..20 {
                    if s.load(Ordering::SeqCst) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            log::line("capture thread finished");
        });
        Capture { stop, latest, thread: Some(thread) }
    }

    /// Latest frame (RGB24, 640x480), if any arrived yet.
    pub fn latest(&self) -> Arc<Vec<u8>> {
        self.latest.lock().unwrap().clone().unwrap_or_default()
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn run(stop: &AtomicBool, latest: &Mutex<Option<Arc<Vec<u8>>>>) -> Result<(), wcgo::CamError> {
    let mut cam = Webcam::open()?;
    log::line(&format!("camera opened, sensor {:?}", cam.sensor));
    cam.start(FRAME_W, FRAME_H)?;
    let mut n = 0u64;
    cam.stream(Duration::from_secs(5), |f| {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        if let Some(rgb) = f.to_rgb() {
            if rgb.len() == (FRAME_W * FRAME_H * 3) as usize {
                *latest.lock().unwrap() = Some(Arc::new(rgb));
                n += 1;
                if n == 1 {
                    log::line("first frame received");
                }
            }
        }
        true
    })?;
    log::line(&format!("camera stream ended after {n} frames"));
    Ok(())
}
