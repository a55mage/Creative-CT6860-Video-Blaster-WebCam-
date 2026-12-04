//! High-level API: list, download and delete the photos stored on the camera.
//!
//! Deletion is per file only (op 0x06, like the original driver) and is verified by
//! listing again. The command that probably formats the memory (0x0B/0x08) is
//! deliberately not implemented.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use log::{info, warn};

use crate::device::{CamError, Device, Result};

/// Maximum block per op 0x03 (as in the original driver).
const CHUNK: usize = 0xC000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Photo {
    pub name: String,
    pub size: u32,
    /// directory field +0x16 (progressive index)
    pub index: u16,
    /// directory field +0x18, repeated in the CTID trailer of the file
    pub tag: u16,
}

impl Photo {
    pub fn is_jpeg(&self) -> bool {
        self.name.to_ascii_lowercase().ends_with(".jpg")
    }
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub size: u32,
    pub f14: u16,
    pub f16: u16,
    pub f18: u16,
    pub raw: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct MemoryInfo {
    pub total: u64,
    pub free: u64,
    pub files: u16,
    pub words: [u16; 8],
}

#[derive(Clone, Debug)]
pub struct DownloadResult {
    pub path: PathBuf,
    pub problem: Option<String>,
    pub attempts: u32,
}

impl DownloadResult {
    pub fn ok(&self) -> bool {
        self.problem.is_none()
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub fn parse_dir(buf: &[u8]) -> Vec<DirEntry> {
    if buf.len() < 32 {
        return Vec::new();
    }
    let count = (u32::from_le_bytes(buf[0x10..0x14].try_into().unwrap()) >> 5) as usize;
    let mut out = Vec::new();
    for i in 0..count.min(buf.len() / 32) {
        let e = &buf[i * 32..(i + 1) * 32];
        let c = e[0];
        if c == 0x00 || c == 0xFF {
            break;
        }
        if c == 0xE5 {
            continue; // deleted entry
        }
        if !(c == b'.' || (0x41..=0x7A).contains(&c) || c.is_ascii_digit()) {
            continue;
        }
        let end = e[..16].iter().position(|&b| b == 0).unwrap_or(16);
        let name: String = e[..end].iter().map(|&b| b as char).collect(); // latin-1
        out.push(DirEntry {
            name,
            size: u32::from_le_bytes(e[0x10..0x14].try_into().unwrap()),
            f14: u16_at(e, 0x14),
            f16: u16_at(e, 0x16),
            f18: u16_at(e, 0x18),
            raw: e.try_into().unwrap(),
        });
    }
    out
}

/// Structural check of the Creative format: SOI ... EOI "CTID" xx xx EOI.
/// Returns `None` if the file is intact, otherwise a description of the problem.
pub fn check_jpeg(data: &[u8]) -> Option<String> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Some("JPEG start marker missing".into());
    }
    let n = data.len();
    // On odd-sized files the camera does not send the last byte (0xD9); a stale value
    // arrives instead. fix_jpeg restores it.
    let last_ok = n > 0 && (data[n - 1] == 0xD9 || n % 2 == 1);
    if n < 10 || data[n - 10..n - 8] != [0xFF, 0xD9] || &data[n - 8..n - 4] != b"CTID" || data[n - 2] != 0xFF || !last_ok {
        return Some("end of file missing or misplaced".into());
    }
    let scan = find(data, &[0xFF, 0xDA], 0).unwrap_or(0);
    for i in scan + 2..n - 10 {
        // EOI (0xD9) may appear in the middle: some photos have an EOI between two
        // scans already in the camera memory, and they decode fine.
        if data[i] == 0xFF {
            let m = data[i + 1];
            if m != 0x00 && m != 0xDA && m != 0xD9 && !(0xD0..=0xD7).contains(&m) {
                return Some(format!("invalid data at offset {i} (lost block?)"));
            }
        }
    }
    None
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// Makes the Creative JPEG readable everywhere: in the SOS headers Se is 0xFF instead
/// of 63, and odd-sized files miss their final 0xD9.
pub fn fix_jpeg(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut i = find(&out, &[0xFF, 0xDA], 0);
    while let Some(p) = i {
        if p + 4 > out.len() {
            break;
        }
        let len = u16::from_be_bytes([out[p + 2], out[p + 3]]) as usize;
        let se = p + 2 + len - 2; // Ss, Se, AhAl are the last 3 bytes
        if se < out.len() && out[se] == 0xFF {
            out[se] = 0x3F;
        }
        i = find(&out, &[0xFF, 0xDA], p + 2);
    }
    let n = out.len();
    if n >= 10 && &out[n - 8..n - 4] == b"CTID" && out[n - 2] == 0xFF {
        out[n - 1] = 0xD9;
    }
    out
}

/// Camera session. All methods must be called from the same thread.
pub struct Camera {
    dev: Device,
}

impl Camera {
    pub fn open() -> Result<Camera> {
        let mut dev = Device::open()?;
        dev.cam_init()?;
        dev.fs_open()?;
        Ok(Camera { dev })
    }

    pub fn device(&self) -> &Device {
        &self.dev
    }

    pub fn status_raw(&self) -> Result<Vec<u8>> {
        self.dev.xact(&[0x11, 0, 0], 0x200)
    }

    /// Memory status (op 0x11). Units of 8 KB: w1 = total blocks, w3 = free blocks,
    /// w4 = number of files (verified with a deletion: 17 KB file -> +3 free, -1 file).
    pub fn memory_info(&self) -> Result<MemoryInfo> {
        let d = self.status_raw()?;
        let mut w = [0u16; 8];
        for (i, x) in w.iter_mut().enumerate() {
            *x = u16_at(&d, i * 2);
        }
        Ok(MemoryInfo { total: w[1] as u64 * 8192, free: w[3] as u64 * 8192, files: w[4], words: w })
    }

    pub fn list_raw(&self) -> Result<Vec<DirEntry>> {
        self.dev.xact(&[0x0D, 0, 0], 0)?;
        let data = self.dev.xact(&[0x07, 0x01, b'/', 0], 0x20000)?;
        Ok(parse_dir(&data))
    }

    pub fn list_photos(&self) -> Result<Vec<Photo>> {
        Ok(self
            .list_raw()?
            .into_iter()
            .filter(|e| e.name != "." && e.name != "..")
            .map(|e| Photo { name: e.name, size: e.size, index: e.f16, tag: e.f18 })
            .collect())
    }

    fn name_cmd(op: u8, name: &str) -> Vec<u8> {
        let mut c = vec![op];
        c.extend(name.chars().map(|ch| ch as u8)); // latin-1
        c.push(0);
        c
    }

    /// Reads the raw content of a file. `progress(done, total)` may return `false`
    /// to abort.
    pub fn read(&self, photo: &Photo, progress: &mut dyn FnMut(usize, usize) -> bool) -> Result<Vec<u8>> {
        let mut size = photo.size as usize;
        if size % 512 == 1 {
            size -= 1; // same correction as the original driver
        }
        self.dev.xact(&Self::name_cmd(0x01, &photo.name), 0x200)?;
        let mut out = Vec::with_capacity(size);
        let res = (|| {
            while out.len() < size {
                let n = (size - out.len()).min(CHUNK);
                out.extend(self.dev.xact(&[0x03, (n & 0xFF) as u8, (n >> 8) as u8], n)?);
                if !progress(out.len(), size) {
                    return Err(CamError::Protocol("cancelled".into()));
                }
            }
            Ok(())
        })();
        self.dev.xact(&[0x05, 0, 0], 0)?;
        res.map(|_| out)
    }

    /// Downloads a photo, checks it (retrying with longer waits if damaged) and saves
    /// it into `dest_dir` as a standard JPEG.
    pub fn download(
        &mut self,
        photo: &Photo,
        dest_dir: &Path,
        progress: &mut dyn FnMut(usize, usize) -> bool,
        keep_original: bool,
    ) -> Result<DownloadResult> {
        let base_ms = self.dev.block_ms;
        let tries = 3;
        let mut data = Vec::new();
        let mut problem = None;
        let mut attempts = 0;
        let res = (|| {
            for attempt in 1..=tries {
                attempts = attempt;
                data = self.read(photo, progress)?;
                problem = if photo.is_jpeg() { check_jpeg(&data) } else { None };
                match &problem {
                    None => break,
                    Some(p) => {
                        warn!("{}: {p}, retrying ({attempt}/{tries})", photo.name);
                        self.dev.block_ms = (self.dev.block_ms * 2).min(40);
                    }
                }
            }
            Ok::<(), CamError>(())
        })();
        self.dev.block_ms = base_ms;
        res?;
        fs::create_dir_all(dest_dir).map_err(|e| CamError::Protocol(format!("cannot create folder: {e}")))?;
        let path = dest_dir.join(&photo.name);
        let tmp = dest_dir.join(format!("{}.part", photo.name));
        let content = if photo.is_jpeg() { fix_jpeg(&data) } else { data.clone() };
        let write = || -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&content)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, &path)?;
            if keep_original {
                fs::write(dest_dir.join(format!("{}.orig", photo.name)), &data)?;
            }
            Ok(())
        };
        write().map_err(|e| CamError::Protocol(format!("cannot save {}: {e}", photo.name)))?;
        Ok(DownloadResult { path, problem, attempts })
    }

    /// Deletes the given photos from the camera memory.
    ///
    /// Same sequence as the original driver (Wbcgofsd.dll:0x1C30284C): op 0x0D, then
    /// op 0x06 + name, reading 0x4000 bytes of (unused) reply. Lists again at the end
    /// and returns the photos that are still present.
    pub fn delete(&self, photos: &[Photo]) -> Result<Vec<Photo>> {
        let current: Vec<String> = self.list_photos()?.into_iter().map(|p| p.name).collect();
        for p in photos {
            if !current.contains(&p.name) || p.name == "." || p.name == ".." || p.name.trim().is_empty() {
                continue;
            }
            info!("deleting {}", p.name);
            self.dev.xact(&[0x0D, 0, 0], 0)?;
            self.dev.xact(&Self::name_cmd(0x06, &p.name), 0x4000)?;
        }
        let remaining: Vec<String> = self.list_photos()?.into_iter().map(|p| p.name).collect();
        Ok(photos.iter().filter(|p| remaining.contains(&p.name)).cloned().collect())
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.dev.fs_close();
    }
}

/// Explanation for the user when the camera cannot be opened.
pub fn not_found_help() -> &'static str {
    if cfg!(windows) {
        "Connect the camera (if Windows reports an error, use a USB 2.0 hub) and make sure it \
         uses the WinUSB driver: Device Manager → right-click the device USB\\VID_1046&PID_9967 → \
         Update driver → Browse my computer → Let me pick → Universal Serial Bus devices → \
         WinUsb Device."
    } else if cfg!(target_os = "macos") {
        "Connect the camera and try again. Close any other app that may be using it."
    } else {
        "Connect the camera. To use it without root, install the udev rule: \
         sudo cp linux/60-creative-webcamgo.rules /etc/udev/rules.d/ && \
         sudo udevadm control --reload && sudo udevadm trigger, then reconnect it."
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_restores_se_and_trailer() {
        let mut d = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0xFF, 0x00, 0x12, 0x34];
        d.extend_from_slice(&[0xFF, 0xD9, b'C', b'T', b'I', b'D', 0x86, 0xF5, 0xFF, 0x7B]);
        let f = fix_jpeg(&d);
        assert_eq!(f[10], 0x3F);
        assert_eq!(*f.last().unwrap(), 0xD9);
    }
}
