//! Low-level access to the Creative Video Blaster WebCam Go (CT6860, USB 1046:9967).
//!
//! USB bridge: Winbond W9968CF. Photos live behind a Creative microcontroller on the
//! bridge's internal I2C bus. Protocol: see `docs/protocollo.md`.

use std::collections::BTreeMap;
use std::os::raw::{c_int, c_uint, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use libusb1_sys as ffi;
use libusb1_sys::constants::*;
use log::debug;

pub const VID: u16 = 0x1046;
pub const PID: u16 = 0x9967;
const MCU_ADDR: u8 = 0xC2;
const TIMEOUT_MS: c_uint = 1000;

#[derive(Debug, thiserror::Error)]
pub enum CamError {
    #[error("{0}")]
    NotFound(String),
    #[error("USB error: {0}")]
    Usb(String),
    #[error("{0}")]
    Protocol(String),
}

pub type Result<T> = std::result::Result<T, CamError>;

fn usb_err(what: &str, code: c_int) -> CamError {
    let name = unsafe { std::ffi::CStr::from_ptr(ffi::libusb_error_name(code)) };
    CamError::Usb(format!("{what}: {}", name.to_string_lossy()))
}

// --------------------------------------------------------------------------- //
//  I2C byte -> 4 FSB words (WbcgoVid.sys:0x14EE2, same as gspca w9968cf_i2c_w)
// --------------------------------------------------------------------------- //
const BITS: [&[(usize, u16)]; 8] = [
    &[(0, 0x0015)],
    &[(0, 0x0540)],
    &[(0, 0x5000), (1, 0x0001)],
    &[(1, 0x0054)],
    &[(1, 0x1500)],
    &[(1, 0x4000), (2, 0x0005)],
    &[(2, 0x0150)],
    &[(2, 0x5400)],
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum I2cFlag {
    Data,
    Last,
    Start,
}

pub fn encode_i2c_byte(byte: u8, flag: I2cFlag) -> [u16; 4] {
    let mut w = [0x8208u16, 0x0820, 0x2082, 0x001D];
    for (i, masks) in BITS.iter().enumerate() {
        if byte & (0x80 >> i) != 0 {
            for &(idx, m) in masks.iter() {
                w[idx] |= m;
            }
        }
    }
    match flag {
        I2cFlag::Last => w[3] = 0xFE1D,
        I2cFlag::Start => {
            w = [
                ((w[0] & 0xFF) << 8) | 0x2F,
                ((w[1] & 0xFF) << 8) | (w[0] >> 8),
                ((w[2] & 0xFF) << 8) | (w[1] >> 8),
                ((w[3] & 0xFF) << 8) | (w[2] >> 8),
            ];
        }
        I2cFlag::Data => {}
    }
    w
}

// --------------------------------------------------------------------------- //
//  Device
// --------------------------------------------------------------------------- //
pub struct Device {
    pub(crate) ctx: *mut ffi::libusb_context,
    pub(crate) h: *mut ffi::libusb_device_handle,
    pub iso_ep: u8,
    /// alternate setting -> bytes per isochronous packet
    pub alt_maxpkt: BTreeMap<u8, usize>,
    saved: Vec<(u16, u16)>,
    /// initial wait per 512-byte block before polling for "ready" (see `xact`)
    pub block_ms: u64,
}

// The device is only ever used from one thread at a time (moved into a worker).
unsafe impl Send for Device {}

impl Device {
    pub fn open() -> Result<Device> {
        unsafe {
            let mut ctx = ptr::null_mut();
            let r = ffi::libusb_init(&mut ctx);
            if r < 0 {
                return Err(usb_err("libusb_init", r));
            }
            let h = ffi::libusb_open_device_with_vid_pid(ctx, VID, PID);
            if h.is_null() {
                ffi::libusb_exit(ctx);
                return Err(CamError::NotFound(
                    "camera 1046:9967 not found or not accessible".into(),
                ));
            }
            if ffi::libusb_kernel_driver_active(h, 0) == 1 {
                ffi::libusb_detach_kernel_driver(h, 0);
            }
            let r = ffi::libusb_claim_interface(h, 0);
            if r < 0 {
                ffi::libusb_close(h);
                ffi::libusb_exit(ctx);
                return Err(CamError::NotFound(format!(
                    "cannot claim the USB interface ({})",
                    std::ffi::CStr::from_ptr(ffi::libusb_error_name(r)).to_string_lossy()
                )));
            }
            let mut dev = Device {
                ctx,
                h,
                iso_ep: 0,
                alt_maxpkt: BTreeMap::new(),
                saved: Vec::new(),
                block_ms: 10,
            };
            dev.set_alt(0)?;
            dev.find_iso()?;
            Ok(dev)
        }
    }

    fn find_iso(&mut self) -> Result<()> {
        unsafe {
            let d = ffi::libusb_get_device(self.h);
            let mut cfg: *const ffi::libusb_config_descriptor = ptr::null();
            let r = ffi::libusb_get_active_config_descriptor(d, &mut cfg);
            if r < 0 {
                return Err(usb_err("config descriptor", r));
            }
            for i in 0..(*cfg).bNumInterfaces as isize {
                let iface = &*(*cfg).interface.offset(i);
                for a in 0..iface.num_altsetting as isize {
                    let alt = &*iface.altsetting.offset(a);
                    for e in 0..alt.bNumEndpoints as isize {
                        let ep = &*alt.endpoint.offset(e);
                        if ep.bmAttributes & 3 == 1 && ep.bEndpointAddress & 0x80 != 0 {
                            self.iso_ep = ep.bEndpointAddress;
                            let mp = ep.wMaxPacketSize as usize;
                            self.alt_maxpkt
                                .insert(alt.bAlternateSetting, (mp & 0x7FF) * (1 + ((mp >> 11) & 3)));
                        }
                    }
                }
            }
            ffi::libusb_free_config_descriptor(cfg);
        }
        if self.iso_ep == 0 {
            return Err(CamError::Protocol("no isochronous endpoint".into()));
        }
        Ok(())
    }

    /// (bus, address, speed)
    pub fn location(&self) -> (u8, u8, i32) {
        unsafe {
            let d = ffi::libusb_get_device(self.h);
            (
                ffi::libusb_get_bus_number(d),
                ffi::libusb_get_device_address(d),
                ffi::libusb_get_device_speed(d),
            )
        }
    }

    pub(crate) fn set_alt(&self, alt: u8) -> Result<()> {
        let r = unsafe { ffi::libusb_set_interface_alt_setting(self.h, 0, alt as c_int) };
        if r < 0 {
            return Err(usb_err("set alternate setting", r));
        }
        Ok(())
    }

    // -- W9968CF primitives -------------------------------------------------
    pub fn reg_r(&self, reg: u16) -> Result<u16> {
        let mut buf = [0u8; 2];
        let r = unsafe {
            ffi::libusb_control_transfer(self.h, 0xC0, 0x01, 0, reg, buf.as_mut_ptr(), 2, TIMEOUT_MS)
        };
        if r < 0 {
            return Err(usb_err(&format!("read reg 0x{reg:02X}"), r));
        }
        if r != 2 {
            return Err(CamError::Protocol(format!("read reg 0x{reg:02X}: {r} bytes")));
        }
        Ok(u16::from_le_bytes(buf))
    }

    pub fn reg_w(&self, reg: u16, val: u16) -> Result<()> {
        debug!("reg[0x{reg:02X}] <- 0x{val:04X}");
        let r = unsafe {
            ffi::libusb_control_transfer(self.h, 0x40, 0x00, val, reg, ptr::null_mut(), 0, TIMEOUT_MS)
        };
        if r < 0 {
            return Err(usb_err(&format!("write reg 0x{reg:02X}"), r));
        }
        Ok(())
    }

    pub(crate) fn fsb_w(&self, w: [u16; 4]) -> Result<()> {
        // With xHCI controllers the bridge cannot cope with back-to-back writes
        // (gspca waits 150 us as well).
        std::thread::sleep(Duration::from_millis(1));
        let mut data = [0u8; 6];
        for i in 0..3 {
            data[i * 2..i * 2 + 2].copy_from_slice(&w[i + 1].to_le_bytes());
        }
        let r = unsafe {
            ffi::libusb_control_transfer(self.h, 0x40, 0x00, w[0], 0x06, data.as_mut_ptr(), 6, TIMEOUT_MS)
        };
        if r < 0 {
            return Err(usb_err("serial bus write", r));
        }
        Ok(())
    }

    fn i2c_write(&self, addr: u8, payload: &[u8]) -> Result<()> {
        self.fsb_w(encode_i2c_byte(addr, I2cFlag::Start))?;
        for &b in payload {
            self.fsb_w(encode_i2c_byte(b, I2cFlag::Data))?;
        }
        self.fsb_w([0xAAAA, 0xFFFF, 0xFFFF, 0xFFFF]) // STOP / idle bus
    }

    // -- init (CamInitialize, WbcgoVid.sys:0x107CD) ------------------------
    pub fn cam_init(&self) -> Result<()> {
        let r0 = self.reg_r(0x00)?;
        self.reg_w(0x00, (r0 & 0xBFFF) | 0x0010)?;
        std::thread::sleep(Duration::from_millis(200));
        let r1 = self.reg_r(0x01)?;
        self.reg_w(0x01, r1 | 0x0010)?;
        self.reg_w(0x01, r1 & 0xFFEF)
    }

    // -- file-system session (cmd 0x601 / 0x602) --------------------------
    pub fn fs_open(&mut self) -> Result<()> {
        self.fsb_w([0xFFFF; 4])?;
        self.reg_w(0x01, 0x0023)?;
        let r0 = self.reg_r(0x00)?;
        self.reg_w(0x00, (r0 & 0xBFFF) | 0x0010)?;
        self.saved.clear();
        for reg in [0x20u16, 0x21, 0x39, 0x16] {
            let v = self.reg_r(reg)?;
            self.saved.push((reg, v));
        }
        let get = |r: u16| self.saved.iter().find(|(k, _)| *k == r).unwrap().1;
        self.reg_w(0x20, 0x1000)?;
        self.reg_w(0x21, 0x0000)?;
        self.reg_w(0x39, get(0x39) & !0x0002)?;
        self.reg_w(0x16, get(0x16) & 0x7F7F)
    }

    pub fn fs_close(&mut self) -> Result<()> {
        for (reg, val) in std::mem::take(&mut self.saved) {
            self.reg_w(reg, val)?;
        }
        Ok(())
    }

    // -- transaction with the microcontroller (cmd 0x603) ------------------
    pub fn xact(&self, cmd: &[u8], readlen: usize) -> Result<Vec<u8>> {
        debug!("cmd {cmd:02x?} readlen {readlen}");
        if !cmd.is_empty() {
            // the "ready" bit may still be set from before: clear it first
            let r2 = self.reg_r(0x02)?;
            if r2 & 0x4000 != 0 {
                self.reg_w(0x02, r2 & 0xBFFF)?;
            }
            self.i2c_write(MCU_ADDR, cmd)?;
        }
        // Wait for bit 0x4000 of reg[0x02]. The microcontroller needs time to copy the
        // data into the bridge memory and polling too often makes it drop 512-byte
        // blocks, so first wait in proportion to readlen, then poll every 50 ms.
        let blocks = (readlen >> 9) as u64;
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_millis(1000 + blocks * 150);
        std::thread::sleep(Duration::from_millis(blocks * self.block_ms));
        loop {
            let r2 = self.reg_r(0x02)?;
            if r2 & 0x4000 != 0 {
                self.reg_w(0x02, r2 & 0xBFFF)?;
                debug!("ready after {:?}", t0.elapsed());
                break;
            }
            if Instant::now() > deadline {
                // Like Wbcgofsd.dll: commands without data (0x0D, 0x05) never raise it;
                // for the others the original driver reads anyway.
                debug!("no ready signal (reg2=0x{r2:04X}), continuing");
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if readlen == 0 {
            return Ok(Vec::new());
        }
        let mut data = self.upload(readlen + (readlen & 1))?;
        data.truncate(readlen);
        Ok(data)
    }

    fn upload(&self, n: usize) -> Result<Vec<u8>> {
        let saved = [self.reg_r(0x3C)?, self.reg_r(0x3D)?, self.reg_r(0x3E)?];
        let res = (|| {
            self.reg_w(0x3C, 0x0A05)?;
            let r0 = self.reg_r(0x00)?;
            self.reg_w(0x00, r0 | 0x0002)?;
            std::thread::sleep(Duration::from_millis(5));
            self.reg_w(0x00, r0 & !0x0002)?;
            self.reg_w(0x3E, ((n >> 17) & 0x1F) as u16)?;
            self.reg_w(0x3D, ((n >> 1) & 0xFFFF) as u16)?;
            self.reg_w(0x3C, 0x8A05)?; // bit 15 = start transfer
            let alt = self.pick_alt(n)?;
            self.iso_read(alt, n)
        })();
        let _ = self.set_alt(0);
        self.reg_w(0x3E, saved[2])?;
        self.reg_w(0x3D, saved[1])?;
        self.reg_w(0x3C, saved[0])?;
        res
    }

    fn pick_alt(&self, n: usize) -> Result<u8> {
        let table = [(0xBF, 14u8), (0xFF, 13), (0x13F, 12), (0x17F, 11), (0x1BF, 10), (0x1FF, 9), (0x23F, 8)];
        let first = table.iter().find(|(lim, _)| n <= *lim).map(|t| t.1).unwrap_or(3);
        for a in [first, 8, 12, 13, 14, 15, 16] {
            if self.alt_maxpkt.get(&a).copied().unwrap_or(0) > 0 && self.set_alt(a).is_ok() {
                return Ok(a);
            }
        }
        Err(CamError::Protocol("no usable isochronous alternate setting".into()))
    }

    /// Reads `n` bytes from the isochronous endpoint. The bridge repeats its buffer
    /// cyclically; a zero-length packet marks the start of the "frame". Everything up
    /// to the first empty packet is discarded, then data is accumulated until n bytes;
    /// a packet error restarts the synchronisation.
    fn iso_read(&self, alt: u8, n: usize) -> Result<Vec<u8>> {
        const NPK: usize = 32;
        const NXFER: usize = 4;
        let pkt = self.alt_maxpkt[&alt];

        struct State {
            n: usize,
            data: Vec<u8>,
            synced: bool,
            done: bool,
            in_flight: usize,
        }
        extern "system" fn callback(t: *mut ffi::libusb_transfer) {
            unsafe {
                let st = &mut *((*t).user_data as *mut State);
                if (*t).status == LIBUSB_TRANSFER_COMPLETED {
                    let base = (*t).buffer;
                    let descs = (*t).iso_packet_desc.as_ptr();
                    let mut off = 0usize;
                    for i in 0..(*t).num_iso_packets as usize {
                        let d = &*descs.add(i);
                        if st.data.len() >= st.n {
                            break;
                        }
                        if d.status != LIBUSB_TRANSFER_COMPLETED {
                            st.synced = false;
                            st.data.clear();
                        } else if d.actual_length == 0 {
                            if st.synced && !st.data.is_empty() {
                                st.data.clear(); // short frame: start again
                            }
                            st.synced = true;
                        } else if st.synced {
                            let s = std::slice::from_raw_parts(base.add(off), d.actual_length as usize);
                            st.data.extend_from_slice(s);
                        }
                        off += d.length as usize;
                    }
                }
                if !st.done && st.data.len() < st.n && ffi::libusb_submit_transfer(t) == 0 {
                    return;
                }
                st.in_flight -= 1;
            }
        }

        let mut st = Box::new(State { n, data: Vec::with_capacity(n + pkt * NPK), synced: false, done: false, in_flight: 0 });
        let mut buffers: Vec<Vec<u8>> = (0..NXFER).map(|_| vec![0u8; pkt * NPK]).collect();
        let mut xfers = Vec::new();
        unsafe {
            for buf in buffers.iter_mut() {
                let t = ffi::libusb_alloc_transfer(NPK as c_int);
                if t.is_null() {
                    continue;
                }
                ffi::libusb_fill_iso_transfer(
                    t,
                    self.h,
                    self.iso_ep,
                    buf.as_mut_ptr(),
                    (pkt * NPK) as c_int,
                    NPK as c_int,
                    callback,
                    &mut *st as *mut State as *mut c_void,
                    2000,
                );
                ffi::libusb_set_iso_packet_lengths(t, pkt as c_uint);
                if ffi::libusb_submit_transfer(t) == 0 {
                    st.in_flight += 1;
                }
                xfers.push(t);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut tv = libc::timeval { tv_sec: 0, tv_usec: 100_000 };
            while st.data.len() < n && st.in_flight > 0 && Instant::now() < deadline {
                ffi::libusb_handle_events_timeout_completed(self.ctx, &mut tv, ptr::null_mut());
            }
            st.done = true;
            for &t in &xfers {
                ffi::libusb_cancel_transfer(t);
            }
            let end = Instant::now() + Duration::from_secs(2);
            while st.in_flight > 0 && Instant::now() < end {
                ffi::libusb_handle_events_timeout_completed(self.ctx, &mut tv, ptr::null_mut());
            }
            if st.in_flight == 0 {
                for t in xfers {
                    ffi::libusb_free_transfer(t);
                }
            } else {
                // transfers still owned by libusb: leak them (and their buffers) rather
                // than freeing memory that may still be written to
                std::mem::forget(buffers);
                std::mem::forget(st);
                return Err(CamError::Usb("isochronous transfers did not stop".into()));
            }
        }
        if st.data.len() < n {
            return Err(CamError::Protocol(format!("incomplete isochronous read: {}/{} bytes", st.data.len(), n)));
        }
        let mut data = std::mem::take(&mut st.data);
        data.truncate(n);
        Ok(data)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            ffi::libusb_set_interface_alt_setting(self.h, 0, 0);
            ffi::libusb_release_interface(self.h, 0);
            ffi::libusb_close(self.h);
            ffi::libusb_exit(self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i2c_encoding_matches_gspca() {
        // Values cross-checked against gspca w9968cf_i2c_w and the Python port.
        assert_eq!(encode_i2c_byte(0xC2, I2cFlag::Start), [0x5d2f, 0x2087, 0xd208, 0x1d21]);
        assert_eq!(encode_i2c_byte(0x00, I2cFlag::Data), [0x8208, 0x0820, 0x2082, 0x001d]);
        assert_eq!(encode_i2c_byte(0xFF, I2cFlag::Data), [0xd75d, 0x5d75, 0x75d7, 0x001d]);
        assert_eq!(encode_i2c_byte(0x11, I2cFlag::Data), [0x8208, 0x0874, 0x7482, 0x001d]);
    }
}
