//! Webcam mode: live video from the W9968CF bridge + OmniVision sensor.
//!
//! Register sequences follow the hardware behaviour documented by the Linux gspca
//! driver (w996Xcf.c / ov519.c) for this bridge and the OV7620 sensor.

use std::os::raw::{c_int, c_uint, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use libusb1_sys as ffi;
use libusb1_sys::constants::*;
use log::{debug, info};

use crate::device::{encode_i2c_byte, CamError, Device, I2cFlag, Result};

const SENSOR_ADDR: u8 = 0x42; // OV7xx0 write address

/// Sensor register defaults for the OV7620 (gspca `norm_7620`).
const NORM_7620: &[(u8, u8)] = &[
    (0x12, 0x80), (0x00, 0x00), (0x01, 0x80), (0x02, 0x80), (0x03, 0xc0), (0x06, 0x60),
    (0x07, 0x00), (0x0c, 0x24), (0x0c, 0x24), (0x0d, 0x24), (0x11, 0x01), (0x12, 0x24),
    (0x13, 0x01), (0x14, 0x84), (0x15, 0x01), (0x16, 0x03), (0x17, 0x2f), (0x18, 0xcf),
    (0x19, 0x06), (0x1a, 0xf5), (0x1b, 0x00), (0x20, 0x18), (0x21, 0x80), (0x22, 0x80),
    (0x23, 0x00), (0x26, 0xa2), (0x27, 0xea), (0x28, 0x22), (0x29, 0x00), (0x2a, 0x10),
    (0x2b, 0x00), (0x2c, 0x88), (0x2d, 0x91), (0x2e, 0x80), (0x2f, 0x44), (0x60, 0x27),
    (0x61, 0x02), (0x62, 0x5f), (0x63, 0xd5), (0x64, 0x57), (0x65, 0x83), (0x66, 0x55),
    (0x67, 0x92), (0x68, 0xcf), (0x69, 0x76), (0x6a, 0x22), (0x6b, 0x00), (0x6c, 0x02),
    (0x6d, 0x44), (0x6e, 0x80), (0x6f, 0x1d), (0x70, 0x8b), (0x71, 0x00), (0x72, 0x14),
    (0x73, 0x54), (0x74, 0x00), (0x75, 0x8e), (0x76, 0x00), (0x77, 0xff), (0x78, 0x80),
    (0x79, 0x80), (0x7a, 0x80), (0x7b, 0xe2), (0x7c, 0x00),
];

/// Sensor register defaults for the OV7610 (gspca `norm_7610`), the sensor of the
/// Creative WebCam Go.
const NORM_7610: &[(u8, u8)] = &[
    (0x10, 0xff), (0x16, 0x06), (0x28, 0x24), (0x2b, 0xac), (0x12, 0x00), (0x38, 0x81),
    (0x28, 0x24), (0x0f, 0x85), (0x15, 0x01), (0x20, 0x1c), (0x23, 0x2a), (0x24, 0x10),
    (0x25, 0x8a), (0x26, 0xa2), (0x27, 0xc2), (0x2a, 0x04), (0x2c, 0xfe), (0x2d, 0x93),
    (0x30, 0x71), (0x31, 0x60), (0x32, 0x26), (0x33, 0x20), (0x34, 0x48), (0x12, 0x24),
    (0x11, 0x01), (0x0c, 0x24), (0x0d, 0x24),
];

/// OV7610 settings used by the original Creative driver (WbcgoVid.sys table @0x1DCAC).
const CREATIVE_7610: &[(u8, u8)] = &[
    (0x00, 0x00), (0x01, 0x80), (0x02, 0x80), (0x03, 0xC0), (0x04, 0x80), (0x05, 0x00),
    (0x06, 0x50), (0x07, 0x80), (0x08, 0x00), (0x09, 0x00), (0x0A, 0x00), (0x0B, 0x00),
    (0x0C, 0x24), (0x0D, 0x24), (0x0E, 0x16), (0x0F, 0x13), (0x10, 0x7F), (0x11, 0x00),
    (0x12, 0x24), (0x13, 0x01), (0x14, 0x04), (0x15, 0x01), (0x16, 0x03), (0x17, 0x36),
    (0x18, 0x03), (0x19, 0x05), (0x1A, 0xF4), (0x1B, 0x28), (0x1E, 0xC4), (0x1F, 0x04),
    (0x20, 0x38), (0x21, 0x80), (0x22, 0x80), (0x23, 0x2A), (0x24, 0x10), (0x25, 0x8A),
    (0x26, 0x90), (0x27, 0xC2), (0x28, 0x20), (0x29, 0x13), (0x2A, 0x80), (0x2B, 0x20),
    (0x2C, 0xFE), (0x2D, 0x97), (0x2E, 0x80), (0x2F, 0x30), (0x30, 0x71), (0x31, 0x60),
    (0x32, 0x26), (0x33, 0x20), (0x34, 0x48), (0x35, 0x1E), (0x36, 0x80), (0x37, 0x80),
    (0x24, 0x10), (0x25, 0x8A),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensor {
    Ov7620,
    Ov7620Ae,
    Ov76Be,
    Ov7610,
    Other(u8),
}

/// Quantisation tables (zig-zag order) used by the camera for its photos; the same
/// tables are uploaded to the bridge's JPEG encoder in video mode.
const Q_Y: [u8; 64] = [
    0x04, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x04, 0x04, 0x04, 0x05, 0x05, 0x04, 0x05, 0x06, 0x0a,
    0x07, 0x06, 0x06, 0x06, 0x06, 0x0d, 0x09, 0x0a, 0x08, 0x0a, 0x0e, 0x0d, 0x10, 0x0f, 0x0f, 0x0d,
    0x0e, 0x0e, 0x10, 0x12, 0x17, 0x14, 0x10, 0x11, 0x16, 0x12, 0x0e, 0x0e, 0x14, 0x1c, 0x15, 0x16,
    0x18, 0x19, 0x1a, 0x1a, 0x1a, 0x10, 0x14, 0x1d, 0x1f, 0x1c, 0x19, 0x1e, 0x17, 0x1a, 0x1a, 0x19,
];
const Q_UV: [u8; 64] = [
    0x05, 0x05, 0x05, 0x06, 0x06, 0x06, 0x0c, 0x07, 0x07, 0x0c, 0x19, 0x11, 0x0e, 0x11, 0x19, 0x19,
    0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19,
    0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19,
    0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19, 0x19,
];
/// Standard Huffman tables (4 DHT segments), as written in the camera's photos.
const DHT: &[u8] = include_bytes!("dht.bin");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// uncompressed UYVY 4:2:2 (only small sizes fit the USB 1.1 bandwidth)
    Uyvy,
    /// planar JPEG from the bridge's hardware encoder
    Jpeg,
}

/// A frame as delivered by the bridge.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub format: Format,
    /// UYVY bytes, or a complete JPEG file (header added by us)
    pub data: Vec<u8>,
}

impl Frame {
    /// Converts the frame to packed RGB24 (`None` if a JPEG frame is corrupt).
    pub fn to_rgb(&self) -> Option<Vec<u8>> {
        match self.format {
            Format::Uyvy => Some(self.uyvy_to_rgb()),
            Format::Jpeg => {
                let mut dec = jpeg_decoder::Decoder::new(std::io::Cursor::new(&self.data));
                let px = dec.decode().ok()?;
                let info = dec.info()?;
                if info.pixel_format != jpeg_decoder::PixelFormat::RGB24
                    || info.width as u32 != self.width
                    || info.height as u32 != self.height
                {
                    return None;
                }
                Some(px)
            }
        }
    }

    fn uyvy_to_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.width * self.height * 3) as usize);
        for q in self.data.chunks_exact(4) {
            let (u, y0, v, y1) = (q[0] as f32 - 128.0, q[1] as f32, q[2] as f32 - 128.0, q[3] as f32);
            for y in [y0, y1] {
                let r = y + 1.402 * v;
                let g = y - 0.344_136 * u - 0.714_136 * v;
                let b = y + 1.772 * u;
                out.extend([r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8]);
            }
        }
        out
    }
}

pub struct Webcam {
    dev: Device,
    /// upper bits of reg 0x01 found at power-up (0x0300 on the WebCam Go): they look
    /// like general-purpose outputs wired on the board, so every write keeps them
    gpio: u16,
    pub sensor: Sensor,
    width: u32,
    height: u32,
    format: Format,
    streaming: bool,
    /// quantisation tables in use
    q: [[u8; 64]; 2],
}

impl Webcam {
    pub fn open() -> Result<Webcam> {
        let dev = Device::open()?;
        let gpio = if std::env::var("WCGO_NOGPIO").is_ok() { 0 } else { dev.reg_r(0x01)? & 0xFF00 };
        debug!("reg 0x01 upper bits: 0x{gpio:04X}");
        let mut cam = Webcam { dev, gpio, sensor: Sensor::Other(0), width: 0, height: 0, format: Format::Uyvy, streaming: false, q: [Q_Y, Q_UV] };
        cam.configure()?;
        cam.sensor = cam.detect_sensor()?;
        info!("sensor: {:?}", cam.sensor);
        cam.bridge_init()?;
        if cam.is_7620() {
            for &(r, v) in NORM_7620 {
                cam.i2c_w(r, v)?;
            }
        } else if std::env::var("WCGO_CREATIVE_TABLE").is_ok() {
            // settings of the original driver: gives a strong magenta cast without the
            // runtime colour adjustments the Windows driver applies on top
            cam.i2c_w(0x12, 0x80)?;
            std::thread::sleep(Duration::from_millis(10));
            for &(r, v) in CREATIVE_7610 {
                cam.i2c_w(r, v)?;
            }
        } else {
            for &(r, v) in NORM_7610 {
                cam.i2c_w(r, v)?;
            }
            cam.i2c_w_mask(0x0e, 0x00, 0x40)?;
            // As the Creative driver: without this the even and odd columns differ by
            // ~15 luma levels at full resolution (fine vertical stripes)
            cam.i2c_w(0x20, 0x38)?;
        }
        Ok(cam)
    }

    fn is_7620(&self) -> bool {
        matches!(self.sensor, Sensor::Ov7620 | Sensor::Ov7620Ae)
    }

    pub fn device(&self) -> &Device {
        &self.dev
    }

    // -- serial bus, bit-banged through reg 0x01 (gspca w9968cf_*_sb) ------------
    fn sb_w(&self, v: u16) -> Result<()> {
        self.dev.reg_w(0x01, v | self.gpio)
    }
    fn sb_r(&self) -> Result<u16> {
        self.dev.reg_r(0x01)
    }
    fn smbus_start(&self) -> Result<()> {
        self.sb_w(0x0011)?;
        self.sb_w(0x0010)
    }
    fn smbus_stop(&self) -> Result<()> {
        self.sb_w(0x0010)?;
        self.sb_w(0x0011)?;
        self.sb_w(0x0013)
    }
    fn smbus_write_byte(&self, mut v: u8) -> Result<()> {
        for _ in 0..8 {
            let sda = if v & 0x80 != 0 { 2 } else { 0 };
            v <<= 1;
            self.sb_w(0x10 | sda)?;
            self.sb_w(0x11 | sda)?;
            self.sb_w(0x10 | sda)?;
        }
        Ok(())
    }
    fn smbus_read_byte(&self) -> Result<u8> {
        let mut v = 0u8;
        for _ in 0..8 {
            v <<= 1;
            self.sb_w(0x0013)?;
            if self.sb_r()? & 0x0008 != 0 {
                v |= 1;
            }
            self.sb_w(0x0012)?;
        }
        Ok(v)
    }
    fn smbus_read_ack(&self) -> Result<bool> {
        self.sb_w(0x0012)?;
        self.sb_w(0x0013)?;
        let sda = self.sb_r()?;
        self.sb_w(0x0012)?;
        Ok(sda & 0x08 == 0)
    }
    fn smbus_write_nack(&self) -> Result<()> {
        self.sb_w(0x0013)?;
        self.sb_w(0x0012)
    }

    /// Reads a sensor register (S Addr Wr [A] Reg [A] P S Addr+1 Rd [A] [Value] NA P).
    pub fn i2c_r(&self, reg: u8) -> Result<u8> {
        self.sb_w(0x0013)?; // fast serial bus off
        self.smbus_start()?;
        self.smbus_write_byte(SENSOR_ADDR)?;
        let a1 = self.smbus_read_ack()?;
        self.smbus_write_byte(reg)?;
        let a2 = self.smbus_read_ack()?;
        self.smbus_stop()?;
        self.smbus_start()?;
        self.smbus_write_byte(SENSOR_ADDR + 1)?;
        let a3 = self.smbus_read_ack()?;
        let v = self.smbus_read_byte()?;
        self.smbus_write_nack()?;
        self.smbus_stop()?;
        self.sb_w(0x0030)?; // fast serial bus back on
        if !(a1 && a2 && a3) {
            return Err(CamError::Protocol(format!("no I2C acknowledge reading sensor reg 0x{reg:02X}")));
        }
        Ok(v)
    }

    /// Writes a sensor register through the fast serial bus.
    pub fn i2c_w(&self, reg: u8, val: u8) -> Result<()> {
        self.dev.fsb_w(encode_i2c_byte(SENSOR_ADDR, I2cFlag::Start))?;
        self.dev.fsb_w(encode_i2c_byte(reg, I2cFlag::Data))?;
        self.dev.fsb_w(encode_i2c_byte(val, I2cFlag::Last))
    }

    fn i2c_w_mask(&self, reg: u8, val: u8, mask: u8) -> Result<()> {
        let old = self.i2c_r(reg)?;
        self.i2c_w(reg, (old & !mask) | (val & mask))
    }

    // -- bring-up ----------------------------------------------------------------
    fn configure(&self) -> Result<()> {
        self.dev.reg_w(0x00, 0xff00)?; // power-down
        self.dev.reg_w(0x00, 0xbf17)?; // reset everything
        self.dev.reg_w(0x00, 0xbf10)?; // normal operation
        self.sb_w(0x0010)?;
        self.sb_w(0x0000)?;
        self.sb_w(0x0010)?;
        self.sb_w(0x0030) // SDA/SCL in fast serial bus mode
    }

    fn detect_sensor(&self) -> Result<Sensor> {
        let mut ok = false;
        for _ in 0..10 {
            self.i2c_w(0x12, 0x80)?; // reset
            std::thread::sleep(Duration::from_millis(150));
            if self.i2c_r(0x1c).ok() == Some(0x7f) && self.i2c_r(0x1d).ok() == Some(0xa2) {
                ok = true;
                break;
            }
        }
        if !ok {
            return Err(CamError::Protocol("OmniVision sensor not responding".into()));
        }
        let comi = self.i2c_r(0x29)?;
        Ok(match comi & 3 {
            3 => Sensor::Ov7610,
            1 => {
                if self.i2c_r(0x15)? & 1 != 0 { Sensor::Ov7620Ae } else { Sensor::Ov76Be }
            }
            0 => Sensor::Ov7620,
            x => Sensor::Other(x),
        })
    }

    fn bridge_init(&self) -> Result<()> {
        let w = |r: u16, v: u32| self.dev.reg_w(r, v as u16);
        w(0x00, 0xff00)?;
        w(0x00, 0xbf10)?;
        // DRAM timings: gspca uses 0x405d, the Creative driver 0x4a5d
        let r3 = std::env::var("WCGO_REG3").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0x4a5d);
        w(0x03, r3)?;
        w(0x04, 0x0030)?; // SDRAM timings
        w(0x36, 0x0000)?; // JPEG restart interval
        w(0x37, 0x0804)?; // JPEG VLE FIFO threshold
        w(0x38, 0x0000)?; // no hardware up-scaling
        w(0x3f, 0x0000)
    }

    /// Frame buffer layout. Addresses are in 16-bit words and the WebCam Go has 512 K
    /// words (1 MB) of memory: gspca's fixed layout (up to 1.2 M words) wraps around and
    /// the JPEG output overwrites the image planes. So size everything for the actual
    /// frame: two sets of Y/U/V planes (4:2:0) for double buffering, then the JPEG
    /// output buffer up to the end of memory. Without double buffering the capture of
    /// the next frame overwrites the colour planes while they are being encoded.
    fn set_buffers(&self, width: u32, height: u32) -> Result<()> {
        let mem_words = mem_words();
        let px = width * height;
        let (y0, u0, v0, y1, u1, v1, jpg);
        if self.format == Format::Jpeg {
            let planes = px / 2 + px / 4; // Y + U + V (4:2:0) in words
            y0 = 0;
            u0 = y0 + px / 2;
            v0 = u0 + px / 8;
            if self.double_buffer(width, height) {
                y1 = planes;
                u1 = y1 + px / 2;
                v1 = u1 + px / 8;
                jpg = 2 * planes;
            } else {
                (y1, u1, v1) = (y0, u0, v0);
                jpg = planes;
            }
            debug!("JPEG output buffer: {} KB", (mem_words - jpg) * 2 / 1024);
        } else {
            y0 = 0;
            u0 = y0 + px / 2;
            v0 = u0 + px / 4;
            y1 = mem_words / 2;
            u1 = y1 + px / 2;
            v1 = u1 + px / 4;
            jpg = y1;
        }
        for (lo, addr) in [(0x20u16, y0), (0x24, u0), (0x28, v0), (0x22, y1), (0x26, u1), (0x2a, v1),
                           (0x32, jpg), (0x34, jpg)] {
            self.dev.reg_w(lo, (addr & 0xffff) as u16)?;
            self.dev.reg_w(lo + 1, (addr >> 16) as u16)?;
        }
        Ok(())
    }

    /// Double buffering avoids encoding a frame while it is still being captured; it
    /// fits in memory (with at least 64 KB left for the JPEG output) up to 640x480.
    fn double_buffer(&self, width: u32, height: u32) -> bool {
        let px = width * height;
        2 * (px / 2 + px / 4) + 32 * 1024 <= mem_words() && std::env::var("WCGO_NODB").is_err()
    }

    /// Starts streaming frames of the given size (the bridge scales down from the
    /// sensor's 640x480). Sizes up to 176x144 are uncompressed, larger ones JPEG.
    pub fn start(&mut self, width: u32, height: u32) -> Result<()> {
        self.width = width;
        self.height = height;
        self.format = if width * height > 176 * 144 { Format::Jpeg } else { Format::Uyvy };
        let jpeg = self.format == Format::Jpeg;
        let d = &self.dev;
        self.set_buffers(width, height)?;
        let (max_w, max_h) = (640i64, 480i64);
        // crop window start (gspca w9968cf_set_crop_window; OV7620 at 60 Hz: 105/37)
        // (gspca uses 320/35 for the OV7610, which on this camera starts the window too
        // late and leaves garbage on the right; valid pixels span about 148..790)
        let (mut sx, mut sy) = if self.is_7620() { (105i64, 37i64) } else { (148i64, 35i64) };
        // diagnostics: WCGO_CROP=x,y overrides the crop start
        if let Some((a, b)) = std::env::var("WCGO_CROP").ok().as_deref().and_then(|v| v.split_once(',')) {
            sx = a.parse().unwrap_or(sx);
            sy = b.parse().unwrap_or(sy);
        }
        let sc = |x: i64| x << 10;
        let fw = sc(width as i64) / max_w;
        let fh = sc(height as i64) / max_h;
        let cw = if fw >= fh { max_w } else { sc(width as i64) / fh };
        let ch = if fw >= fh { sc(height as i64) / fw } else { max_h };
        let x = (max_w - cw) / 2;
        let y = (max_h - ch) / 2;
        d.reg_w(0x10, (sx + x) as u16)?;
        d.reg_w(0x11, (sy + y) as u16)?;
        d.reg_w(0x12, (sx + x + cw) as u16)?;
        d.reg_w(0x13, (sy + y + ch) as u16)?;
        d.reg_w(0x14, width as u16)?;
        d.reg_w(0x15, height as u16)?;
        d.reg_w(0x30, width as u16)?;
        d.reg_w(0x31, height as u16)?;
        if jpeg {
            d.reg_w(0x2c, (width / 2) as u16)?; // Y / UV strides in words
            let uvs = std::env::var("WCGO_UVSTRIDE").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(width / 4);
            d.reg_w(0x2d, uvs as u16)?;
        } else {
            d.reg_w(0x2c, width as u16)?;
        }
        d.reg_w(0x00, 0xbf17)?;
        d.reg_w(0x00, 0xbf10)?;
        let words = width * height;
        d.reg_w(0x3d, (words & 0xffff) as u16)?;
        d.reg_w(0x3e, (words >> 16) as u16)?;
        // video capture control: VS polarity (+HS for the OV7620), double buffering, enable
        if jpeg {
            // Coarser quantisation only if the JPEG buffer were small (diagnostics)
            let scale = std::env::var("WCGO_QSCALE").ok().and_then(|v| v.parse::<u16>().ok()).unwrap_or(1);
            for (t, base) in self.q.iter_mut().zip([Q_Y, Q_UV]) {
                for (o, b) in t.iter_mut().zip(base) {
                    *o = (b as u16 * scale).min(255) as u8;
                }
            }
            let (qy, quv) = (self.q[0], self.q[1]);
            let d = &self.dev;
            // upload the quantisation tables to the JPEG encoder
            d.reg_w(0x39, 0x0010)?; // JPEG clock on
            for i in 0..32 {
                d.reg_w(0x40 + i as u16, qy[2 * i] as u16 | (qy[2 * i + 1] as u16) << 8)?;
                d.reg_w(0x60 + i as u16, quv[2 * i] as u16 | (quv[2 * i + 1] as u16) << 8)?;
            }
            // JPEG encoder on (Creative driver: 0x0013, gspca: 0x0012)
            let r39 = std::env::var("WCGO_R39").ok().and_then(|v| u16::from_str_radix(&v, 16).ok()).unwrap_or(0x0013);
            d.reg_w(0x39, r39)?;
        }
        let d = &self.dev;
        let hs = if self.is_7620() { 1 << 11 } else { 0 };
        // YUV420 planar for the encoder, otherwise hardware double buffering
        let mut mode = if !jpeg { 0x0080 } else if self.double_buffer(width, height) { 0x0083 } else { 0x0003 };
        if let Some(m) = std::env::var("WCGO_R16").ok().and_then(|v| u16::from_str_radix(&v, 16).ok()) {
            mode = m; // diagnostics
        }
        d.reg_w(0x16, (1 << 12) | hs | mode | 0x8000)?;

        // sensor in VGA mode + window (gspca mode_init_ov_sensor_regs / set_ov_sensor_window)
        let (hws, hwe, vws, vwe);
        if self.is_7620() {
            self.i2c_w_mask(0x14, 0x00, 0x20)?;
            self.i2c_w_mask(0x28, 0x20, 0x20)?;
            self.i2c_w(0x24, 0x3a)?;
            self.i2c_w(0x25, 0x60)?;
            self.i2c_w_mask(0x2d, 0x00, 0x40)?;
            self.i2c_w_mask(0x67, 0x90, 0xf0)?;
            self.i2c_w_mask(0x74, 0x00, 0x20)?;
            (hws, hwe, vws, vwe) = (0x2fu8, 0x2fu8, 0x05u8, 0x05u8);
        } else {
            self.i2c_w_mask(0x14, 0x00, 0x20)?;
            self.i2c_w(0x35, 0x9e)?;
            (hws, hwe, vws, vwe) = (0x38, 0x3a, 0x05, 0x05);
        }
        self.i2c_w_mask(0x13, 0x00, 0x20)?; // 16-bit data bus
        self.i2c_w_mask(0x12, 0x04, 0x06)?; // AWB on, no test pattern
        let clk = std::env::var("WCGO_CLKDIV").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
        self.i2c_w(0x11, clk)?; // clock divider
        self.i2c_w(0x17, hws)?;
        self.i2c_w(0x18, hwe + (640u32 >> 2) as u8)?;
        self.i2c_w(0x19, vws)?;
        self.i2c_w(0x1a, vwe + (480u32 >> 1) as u8)?;

        // diagnostics: WCGO_SREG="0f=13,2d=97" writes extra sensor registers
        if let Ok(list) = std::env::var("WCGO_SREG") {
            for kv in list.split(',') {
                if let Some((k, v)) = kv.split_once('=') {
                    if let (Ok(k), Ok(v)) = (u8::from_str_radix(k.trim(), 16), u8::from_str_radix(v.trim(), 16)) {
                        self.i2c_w(k, v)?;
                    }
                }
            }
        }
        if std::env::var("WCGO_TESTPATTERN").is_ok() {
            self.i2c_w_mask(0x12, 0x02, 0x02)?; // sensor colour-bar test pattern (diagnostics)
        }
        if log::log_enabled!(log::Level::Debug) {
            for r in [0x00u8, 0x10, 0x11, 0x12, 0x13, 0x14, 0x17, 0x18, 0x19, 0x1a, 0x28, 0x35] {
                debug!("sensor reg 0x{r:02X} = 0x{:02X}", self.i2c_r(r).unwrap_or(0xEE));
            }
        }
        self.dev.reg_w(0x3c, 0x8a05)?; // USB FIFO enable
        self.streaming = true;
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if self.streaming {
            self.streaming = false;
            self.dev.reg_w(0x3c, 0x0a05)?; // stop USB transfer
            self.dev.reg_w(0x39, 0x0000)?;
            self.dev.reg_w(0x16, 0x0000)?;
        }
        Ok(())
    }

    /// Streams frames, calling `on_frame` for each complete one until it returns
    /// `false` or `timeout` passes without a frame.
    pub fn stream(&mut self, timeout: Duration, mut on_frame: impl FnMut(Frame) -> bool) -> Result<()> {
        let frame_len = (self.width * self.height * 2) as usize;
        let (w, h, format, q) = (self.width, self.height, self.format, self.q);
        let mut stats = (0usize, 0usize); // (complete frames, discarded frames)
        let mut asm = FrameAssembler::new(frame_len, format == Format::Jpeg);
        // Every other JPEG frame comes out nearly empty (the encoder runs on a buffer
        // that has not been captured): skip frames much smaller than recent good ones.
        let mut recent = 0usize;
        let mut skipped = 0usize;
        let mut blank_run = 0usize;
        let r = iso_stream(&self.dev, 1, timeout, &mut asm, &mut |data| {
            if format == Format::Jpeg {
                log::trace!("frame {} bytes (recent {recent})", data.len());
                if data.len() * 3 < recent {
                    skipped += 1;
                    recent = recent * 15 / 16; // adapt if the scene really gets simpler
                    return true;
                }
                recent = recent.max(data.len()) * 7 / 8 + data.len() / 8;
            }
            if format == Format::Uyvy && is_blank_uyvy(&data, w as usize) && blank_run < 8 {
                // same pattern as in JPEG mode: some frames come from a buffer that was
                // not (completely) captured. After 8 in a row deliver anyway (lens
                // covered, very dark scene).
                skipped += 1;
                blank_run += 1;
                return true;
            }
            blank_run = 0;
            stats.0 += 1;
            let data = if format == Format::Jpeg { build_jpeg(&data, &q) } else { data };
            on_frame(Frame { width: w, height: h, format, data })
        }, &mut stats.1);
        debug!("frames: {} complete, {} discarded, {} empty skipped", stats.0, stats.1, skipped);
        r
    }
}

impl Drop for Webcam {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// True if an uncompressed frame was not completely captured: the missing part is
/// filled with the bridge's black level, whole rows of luma exactly 16. A real image
/// practically never has a full row sitting exactly on 16.
fn is_blank_uyvy(data: &[u8], width: usize) -> bool {
    let row = width * 2;
    if row == 0 {
        return false;
    }
    data.chunks_exact(row).any(|r| r.iter().skip(1).step_by(2 * (width / 16).max(1)).all(|&y| y == 16))
}

/// Size of the bridge memory in 16-bit words: 512 K words (1 MB) on the WebCam Go.
/// (gspca's layout, up to 1.2 M words, does not fit; WCGO_MEMK overrides, in K words.)
fn mem_words() -> u32 {
    std::env::var("WCGO_MEMK").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(512) * 1024
}

/// Collects packets into frames: an empty packet ends a frame; frames with the
/// wrong length (missed packets, start mid-frame) are discarded.
struct FrameAssembler {
    len: usize,
    buf: Vec<u8>,
    synced: bool,
    jpeg: bool,
}

impl FrameAssembler {
    fn new(len: usize, jpeg: bool) -> Self {
        FrameAssembler { len, buf: Vec::with_capacity(len + 2048), synced: false, jpeg }
    }
    /// Returns a complete frame when one ends with this packet.
    fn push(&mut self, pkt: Option<&[u8]>, discarded: &mut usize) -> Option<Vec<u8>> {
        if self.jpeg {
            return self.push_jpeg(pkt, discarded);
        }
        match pkt {
            None => {
                // packet error: drop the current frame
                self.synced = false;
                self.buf.clear();
                None
            }
            Some([]) => {
                let out = if self.synced && self.buf.len() == self.len {
                    Some(std::mem::replace(&mut self.buf, Vec::with_capacity(self.len + 2048)))
                } else {
                    if self.synced && !self.buf.is_empty() {
                        *discarded += 1;
                    }
                    None
                };
                self.buf.clear();
                self.synced = true;
                out
            }
            Some(d) => {
                if self.synced {
                    self.buf.extend_from_slice(d);
                    if self.buf.len() > self.len {
                        *discarded += 1;
                        self.synced = false;
                        self.buf.clear();
                    }
                }
                None
            }
        }
    }
}

impl FrameAssembler {
    /// JPEG mode: empty packets may occur inside a frame; a packet starting with the
    /// SOI marker (FF D8) begins a new frame and completes the previous one.
    fn push_jpeg(&mut self, pkt: Option<&[u8]>, discarded: &mut usize) -> Option<Vec<u8>> {
        match pkt {
            None => {
                if self.synced {
                    *discarded += 1;
                }
                self.synced = false;
                self.buf.clear();
                None
            }
            Some([]) => None,
            Some(d) if d.len() >= 2 && d[0] == 0xFF && d[1] == 0xD8 => {
                let out = if self.synced && self.buf.len() > 2 {
                    Some(std::mem::replace(&mut self.buf, Vec::with_capacity(self.len / 4)))
                } else {
                    None
                };
                self.buf.clear();
                self.buf.extend_from_slice(d);
                self.synced = true;
                out
            }
            Some(d) => {
                if self.synced {
                    self.buf.extend_from_slice(d);
                    // a compressed frame is never larger than the raw one: a missed SOI
                    // would otherwise make us glue many frames together
                    if self.buf.len() > self.len {
                        *discarded += 1;
                        self.synced = false;
                        self.buf.clear();
                    }
                }
                None
            }
        }
    }
}

/// Turns the bridge's JPEG stream (SOI, SOF, DRI, then one SOS per component, no
/// tables) into a standard JPEG file: adds DQT/DHT and fixes the SOS headers.
fn build_jpeg(stream: &[u8], q: &[[u8; 64]; 2]) -> Vec<u8> {
    let mut out = Vec::with_capacity(stream.len() + 700);
    out.extend_from_slice(&[0xFF, 0xD8]);
    for (id, q) in [(0u8, &q[0]), (1u8, &q[1])] {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, id]);
        out.extend_from_slice(q);
    }
    out.extend_from_slice(DHT);
    out.extend_from_slice(&stream[2..]); // without the stream's own SOI
    // the encoder writes Se = 0xFF in SOS headers, as in the photos
    crate::camera::fix_jpeg(&out)
}

/// Continuous isochronous streaming on the given alternate setting.
fn iso_stream(
    dev: &Device,
    alt: u8,
    timeout: Duration,
    asm: &mut FrameAssembler,
    on_frame: &mut dyn FnMut(Vec<u8>) -> bool,
    discarded: &mut usize,
) -> Result<()> {
    const NPK: usize = 32;
    const NXFER: usize = 8;
    let pkt = *dev.alt_maxpkt.get(&alt).ok_or_else(|| CamError::Protocol("alternate setting missing".into()))?;
    dev.set_alt(alt)?;

    struct State<'a> {
        asm: &'a mut FrameAssembler,
        on_frame: &'a mut dyn FnMut(Vec<u8>) -> bool,
        discarded: &'a mut usize,
        stop: bool,
        last_frame: Instant,
        in_flight: usize,
    }
    extern "system" fn callback(t: *mut ffi::libusb_transfer) {
        unsafe {
            let st = &mut *((*t).user_data as *mut State);
            if (*t).status == LIBUSB_TRANSFER_COMPLETED && !st.stop {
                let base = (*t).buffer;
                let descs = (*t).iso_packet_desc.as_ptr();
                let mut off = 0usize;
                for i in 0..(*t).num_iso_packets as usize {
                    let d = &*descs.add(i);
                    let pkt = if d.status != LIBUSB_TRANSFER_COMPLETED {
                        None
                    } else {
                        Some(std::slice::from_raw_parts(base.add(off), d.actual_length as usize))
                    };
                    off += d.length as usize;
                    if let Some(frame) = st.asm.push(pkt, st.discarded) {
                        st.last_frame = Instant::now();
                        if !(st.on_frame)(frame) {
                            st.stop = true;
                            break;
                        }
                    }
                }
            }
            if !st.stop && ffi::libusb_submit_transfer(t) == 0 {
                return;
            }
            st.in_flight -= 1;
        }
    }

    let mut st = Box::new(State { asm, on_frame, discarded, stop: false, last_frame: Instant::now(), in_flight: 0 });
    let mut buffers: Vec<Vec<u8>> = (0..NXFER).map(|_| vec![0u8; pkt * NPK]).collect();
    let mut xfers = Vec::new();
    let mut result = Ok(());
    unsafe {
        for buf in buffers.iter_mut() {
            let t = ffi::libusb_alloc_transfer(NPK as c_int);
            if t.is_null() {
                continue;
            }
            ffi::libusb_fill_iso_transfer(t, dev.h, dev.iso_ep, buf.as_mut_ptr(), (pkt * NPK) as c_int,
                                          NPK as c_int, callback, &mut *st as *mut State as *mut c_void, 2000);
            ffi::libusb_set_iso_packet_lengths(t, pkt as c_uint);
            if ffi::libusb_submit_transfer(t) == 0 {
                st.in_flight += 1;
            }
            xfers.push(t);
        }
        let mut tv = libc::timeval { tv_sec: 0, tv_usec: 100_000 };
        while !st.stop && st.in_flight > 0 {
            ffi::libusb_handle_events_timeout_completed(dev.ctx, &mut tv, ptr::null_mut());
            if st.last_frame.elapsed() > timeout {
                result = Err(CamError::Protocol("no video frames received".into()));
                break;
            }
        }
        st.stop = true;
        for &t in &xfers {
            ffi::libusb_cancel_transfer(t);
        }
        let end = Instant::now() + Duration::from_secs(2);
        while st.in_flight > 0 && Instant::now() < end {
            ffi::libusb_handle_events_timeout_completed(dev.ctx, &mut tv, ptr::null_mut());
        }
        if st.in_flight == 0 {
            for t in xfers {
                ffi::libusb_free_transfer(t);
            }
        } else {
            std::mem::forget(buffers);
            std::mem::forget(st);
            return Err(CamError::Usb("isochronous transfers did not stop".into()));
        }
    }
    let _ = dev.set_alt(0);
    result
}
