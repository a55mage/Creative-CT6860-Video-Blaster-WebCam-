//! User-space driver for the Creative Video Blaster WebCam Go (CT6860, USB 1046:9967).

pub mod camera;
pub mod device;

pub use camera::{check_jpeg, fix_jpeg, not_found_help, Camera, DownloadResult, MemoryInfo, Photo};
pub use device::{CamError, Device};
pub mod gui;
pub mod video;
