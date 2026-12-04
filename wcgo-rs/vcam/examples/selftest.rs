//! In-process test of the media source (no registration needed): creates it through
//! the class factory, reads samples with a Source Reader and saves one frame.
use std::ffi::c_void;
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, IClassFactory, COINIT_MULTITHREADED};

fn main() -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mut f: *mut c_void = std::ptr::null_mut();
        wcgo_vcam::DllGetClassObject(&wcgo_vcam::CLSID_WCGO_VCAM, &IClassFactory::IID, &mut f).ok()?;
        let factory = IClassFactory::from_raw(f);
        let act: IMFActivate = factory.CreateInstance(None)?;
        let source: IMFMediaSource = act.ActivateObject()?;
        println!("media source created");
        let reader = MFCreateSourceReaderFromMediaSource(&source, None)?;
        // ask for RGB32 to check the second format too
        let want = MFCreateMediaType()?;
        want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        let nv12 = std::env::var("NV12").is_ok();
        want.SetGUID(&MF_MT_SUBTYPE, if nv12 { &MFVideoFormat_NV12 } else { &MFVideoFormat_RGB32 })?;
        reader.SetCurrentMediaType(0, None, &want)?;
        let t0 = std::time::Instant::now();
        let mut n = 0;
        let mut last = None;
        while t0.elapsed().as_secs() < 8 {
            let mut flags = 0u32;
            let mut sample = None;
            reader.ReadSample(0, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if let Some(s) = sample {
                n += 1;
                last = Some(s);
            }
        }
        println!("{n} samples in 8 s");
        if let Some(s) = last {
            let b = s.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            b.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, len as usize);
            let (w, h) = (wcgo_vcam::FRAME_W as usize, wcgo_vcam::FRAME_H as usize);
            if nv12 {
                std::fs::write(std::env::args().nth(1).unwrap() + ".nv12", data).unwrap();
            }
            let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
            for px in data.chunks_exact(4).take(w * h) {
                ppm.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            b.Unlock()?;
            let out = std::env::args().nth(1).unwrap_or("vcam_frame.ppm".into());
            std::fs::write(&out, ppm).unwrap();
            println!("saved {out} ({len} bytes)");
        }
        source.Shutdown()?;
        let _ = GUID::zeroed();
    }
    Ok(())
}
