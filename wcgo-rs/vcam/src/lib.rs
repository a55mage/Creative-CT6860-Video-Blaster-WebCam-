//! Windows 11 virtual camera for the Creative Video Blaster WebCam Go.
//!
//! A Media Foundation "custom media source" COM object, registered in HKLM and exposed
//! to every application with `MFCreateVirtualCamera` (see the `wcgo-vcam` tool).
//! Windows loads this DLL in several processes (Frame Server, camera monitor, the
//! client app); only the Frame Server starts the stream, and only then the camera is
//! opened (through WinUSB/libusb, like the rest of wcgo) on a capture thread.
//!
//! Structure follows Microsoft's virtual camera model as shown by the MIT-licensed
//! VCamSample (github.com/smourier/VCamSample): Activator (IMFActivate) -> MediaSource
//! (IMFMediaSourceEx + IMFGetService + IKsControl + IMFSampleAllocatorControl) ->
//! one MediaStream (IMFMediaStream2 + IKsControl).

#![allow(non_snake_case)]

mod capture;
mod log;

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows::core::{implement, Interface, Ref, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, E_POINTER,
    HMODULE, S_FALSE, S_OK,
};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows_core::{AsImpl, BOOL};

pub use capture::{FRAME_H, FRAME_W};

/// CLSID of the media source.
pub const CLSID_WCGO_VCAM: GUID = GUID::from_u128(0xa802cc47_7733_48d0_9d07_a1447aaefe2a);

static LOCKS: AtomicU32 = AtomicU32::new(0);
const ERROR_SET_NOT_FOUND: HRESULT = HRESULT(0x80070492u32 as i32);
const FRAME_DURATION: i64 = 333_333; // 30 fps nominal, in 100 ns

// --------------------------------------------------------------------------- //
//  IMFAttributes delegation
// --------------------------------------------------------------------------- //

/// Implements every IMFAttributes method by forwarding to `self.attrs`.
macro_rules! delegate_attributes {
    ($impl_ty:ident) => {
        impl IMFAttributes_Impl for $impl_ty {
            fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetItem)(self.attrs.as_raw(), k, v).ok() }
            }
            fn GetItemType(&self, k: *const GUID) -> windows::core::Result<MF_ATTRIBUTE_TYPE> {
                unsafe { self.attrs.GetItemType(k) }
            }
            fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> windows::core::Result<BOOL> {
                let mut r = BOOL(0);
                unsafe { (Interface::vtable(&self.attrs).CompareItem)(self.attrs.as_raw(), k, v, &mut r).ok()? };
                Ok(r)
            }
            fn Compare(&self, t: Ref<IMFAttributes>, m: MF_ATTRIBUTES_MATCH_TYPE) -> windows::core::Result<BOOL> {
                let mut r = BOOL(0);
                unsafe {
                    (Interface::vtable(&self.attrs).Compare)(self.attrs.as_raw(), std::mem::transmute_copy(&t), m, &mut r).ok()?
                };
                Ok(r)
            }
            fn GetUINT32(&self, k: *const GUID) -> windows::core::Result<u32> {
                unsafe { self.attrs.GetUINT32(k) }
            }
            fn GetUINT64(&self, k: *const GUID) -> windows::core::Result<u64> {
                unsafe { self.attrs.GetUINT64(k) }
            }
            fn GetDouble(&self, k: *const GUID) -> windows::core::Result<f64> {
                unsafe { self.attrs.GetDouble(k) }
            }
            fn GetGUID(&self, k: *const GUID) -> windows::core::Result<GUID> {
                unsafe { self.attrs.GetGUID(k) }
            }
            fn GetStringLength(&self, k: *const GUID) -> windows::core::Result<u32> {
                unsafe { self.attrs.GetStringLength(k) }
            }
            fn GetString(&self, k: *const GUID, s: PWSTR, n: u32, l: *mut u32) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetString)(self.attrs.as_raw(), k, s, n, l).ok() }
            }
            fn GetAllocatedString(&self, k: *const GUID, s: *mut PWSTR, l: *mut u32) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetAllocatedString)(self.attrs.as_raw(), k, s, l).ok() }
            }
            fn GetBlobSize(&self, k: *const GUID) -> windows::core::Result<u32> {
                unsafe { self.attrs.GetBlobSize(k) }
            }
            fn GetBlob(&self, k: *const GUID, b: *mut u8, n: u32, l: *mut u32) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetBlob)(self.attrs.as_raw(), k, b, n, l).ok() }
            }
            fn GetAllocatedBlob(&self, k: *const GUID, b: *mut *mut u8, l: *mut u32) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetAllocatedBlob)(self.attrs.as_raw(), k, b, l).ok() }
            }
            fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetUnknown)(self.attrs.as_raw(), k, riid, ppv).ok() }
            }
            fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).SetItem)(self.attrs.as_raw(), k, v).ok() }
            }
            fn DeleteItem(&self, k: *const GUID) -> windows::core::Result<()> {
                unsafe { self.attrs.DeleteItem(k) }
            }
            fn DeleteAllItems(&self) -> windows::core::Result<()> {
                unsafe { self.attrs.DeleteAllItems() }
            }
            fn SetUINT32(&self, k: *const GUID, v: u32) -> windows::core::Result<()> {
                unsafe { self.attrs.SetUINT32(k, v) }
            }
            fn SetUINT64(&self, k: *const GUID, v: u64) -> windows::core::Result<()> {
                unsafe { self.attrs.SetUINT64(k, v) }
            }
            fn SetDouble(&self, k: *const GUID, v: f64) -> windows::core::Result<()> {
                unsafe { self.attrs.SetDouble(k, v) }
            }
            fn SetGUID(&self, k: *const GUID, v: *const GUID) -> windows::core::Result<()> {
                unsafe { self.attrs.SetGUID(k, v) }
            }
            fn SetString(&self, k: *const GUID, v: &PCWSTR) -> windows::core::Result<()> {
                unsafe { self.attrs.SetString(k, *v) }
            }
            fn SetBlob(&self, k: *const GUID, b: *const u8, n: u32) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).SetBlob)(self.attrs.as_raw(), k, b, n).ok() }
            }
            fn SetUnknown(&self, k: *const GUID, u: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).SetUnknown)(self.attrs.as_raw(), k, std::mem::transmute_copy(&u)).ok() }
            }
            fn LockStore(&self) -> windows::core::Result<()> {
                unsafe { self.attrs.LockStore() }
            }
            fn UnlockStore(&self) -> windows::core::Result<()> {
                unsafe { self.attrs.UnlockStore() }
            }
            fn GetCount(&self) -> windows::core::Result<u32> {
                unsafe { self.attrs.GetCount() }
            }
            fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).GetItemByIndex)(self.attrs.as_raw(), i, k, v).ok() }
            }
            fn CopyAllItems(&self, d: Ref<IMFAttributes>) -> windows::core::Result<()> {
                unsafe { (Interface::vtable(&self.attrs).CopyAllItems)(self.attrs.as_raw(), std::mem::transmute_copy(&d)).ok() }
            }
        }
    };
}

fn new_attributes() -> windows::core::Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 8)? };
    a.ok_or_else(|| E_FAIL.into())
}

/// A VT_I8 PROPVARIANT (event timestamps).
fn propvariant_i64(v: i64) -> PROPVARIANT {
    let mut raw = [0u8; std::mem::size_of::<PROPVARIANT>()];
    raw[0..2].copy_from_slice(&20u16.to_le_bytes()); // VT_I8
    raw[8..16].copy_from_slice(&v.to_le_bytes());
    unsafe { std::mem::transmute(raw) }
}

// --------------------------------------------------------------------------- //
//  Media stream
// --------------------------------------------------------------------------- //

struct StreamState {
    state: MF_STREAM_STATE,
    format: GUID,
    allocator: Option<IMFVideoSampleAllocatorEx>,
    capture: Option<capture::Capture>,
    last_sample: Option<std::time::Instant>,
}

#[implement(IMFMediaStream2, IMFAttributes, IKsControl)]
struct MediaStream {
    attrs: IMFAttributes,
    queue: IMFMediaEventQueue,
    descriptor: IMFStreamDescriptor,
    source: Mutex<Option<IMFMediaSource>>,
    st: Mutex<StreamState>,
}

delegate_attributes!(MediaStream_Impl);

fn video_type(subtype: &GUID, stride: u32, bpp_x2: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, ((FRAME_W as u64) << 32) | FRAME_H as u64)?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, FRAME_W * FRAME_H * bpp_x2 / 2 * 8 * 30)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        Ok(t)
    }
}

impl MediaStream {
    fn create(index: u32) -> windows::core::Result<IMFMediaStream2> {
        unsafe {
            let attrs = new_attributes()?;
            attrs.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            attrs.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, index)?;
            attrs.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            attrs.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
            // NV12 first: most capture pipelines prefer it; RGB32 as alternative
            let nv12 = video_type(&MFVideoFormat_NV12, FRAME_W, 3)?;
            let rgb32 = video_type(&MFVideoFormat_RGB32, FRAME_W * 4, 8)?;
            let types = [Some(nv12.clone()), Some(rgb32)];
            let descriptor = MFCreateStreamDescriptor(index, &types)?;
            descriptor.GetMediaTypeHandler()?.SetCurrentMediaType(&nv12)?;
            let queue = MFCreateEventQueue()?;
            let s = MediaStream {
                attrs,
                queue,
                descriptor,
                source: Mutex::new(None),
                st: Mutex::new(StreamState {
                    state: MF_STREAM_STATE_STOPPED,
                    format: MFVideoFormat_NV12,
                    allocator: None,
                    capture: None,
                    last_sample: None,
                }),
            };
            Ok(s.into())
        }
    }
}

impl MediaStream {
    fn set_source(&self, src: IMFMediaSource) {
        *self.source.lock().unwrap() = Some(src);
    }

    fn start(&self, ty: Option<&IMFMediaType>) -> windows::core::Result<()> {
        let mut st = self.st.lock().unwrap();
        if let Some(t) = ty {
            st.format = unsafe { t.GetGUID(&MF_MT_SUBTYPE)? };
        }
        log::line(&format!("stream start, format NV12={}", st.format == MFVideoFormat_NV12));
        if let Some(a) = &st.allocator {
            let cur = unsafe { self.descriptor.GetMediaTypeHandler()?.GetCurrentMediaType()? };
            let t = ty.cloned().unwrap_or(cur);
            if let Err(e) = unsafe { a.InitializeSampleAllocator(10, &t) } {
                log::line(&format!("InitializeSampleAllocator failed: {e}"));
            }
        }
        if st.capture.is_none() {
            st.capture = Some(capture::Capture::start());
        }
        st.state = MF_STREAM_STATE_RUNNING;
        drop(st);
        unsafe { self.queue.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        Ok(())
    }

    fn stop(&self) -> windows::core::Result<()> {
        let mut st = self.st.lock().unwrap();
        log::line("stream stop");
        if let Some(c) = st.capture.take() {
            c.stop();
        }
        if let Some(a) = &st.allocator {
            let _ = unsafe { a.UninitializeSampleAllocator() };
        }
        st.state = MF_STREAM_STATE_STOPPED;
        drop(st);
        unsafe { self.queue.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        Ok(())
    }

    fn shutdown(&self) {
        let mut st = self.st.lock().unwrap();
        if let Some(c) = st.capture.take() {
            c.stop();
        }
        st.allocator = None;
        drop(st);
        let _ = unsafe { self.queue.Shutdown() };
        *self.source.lock().unwrap() = None;
    }

    fn set_allocator(&self, unk: &windows::core::IUnknown) -> windows::core::Result<()> {
        self.st.lock().unwrap().allocator = Some(unk.cast()?);
        Ok(())
    }

    fn state(&self) -> MF_STREAM_STATE {
        self.st.lock().unwrap().state
    }

    /// Fills a sample with the latest camera frame in the negotiated format.
    fn make_sample(&self) -> windows::core::Result<IMFSample> {
        // Pace the output at 30 fps: some readers request samples as fast as they come.
        let wait = {
            let mut st = self.st.lock().unwrap();
            let now = std::time::Instant::now();
            let w = st.last_sample.map(|t| std::time::Duration::from_micros(33_333).saturating_sub(now - t));
            st.last_sample = Some(now + w.unwrap_or_default());
            w
        };
        if let Some(w) = wait {
            std::thread::sleep(w);
        }
        let st = self.st.lock().unwrap();
        let nv12 = st.format == MFVideoFormat_NV12;
        let size = if nv12 { FRAME_W * FRAME_H * 3 / 2 } else { FRAME_W * FRAME_H * 4 };
        let sample = match &st.allocator {
            Some(a) => match unsafe { a.AllocateSample() } {
                Ok(s) => s,
                Err(e) => {
                    log::line(&format!("AllocateSample failed ({e}), using a memory buffer"));
                    memory_sample(size)?
                }
            },
            None => memory_sample(size)?,
        };
        let frame = st.capture.as_ref().map(|c| c.latest());
        drop(st);
        unsafe {
            let buffer = sample.GetBufferByIndex(0)?;
            if let Ok(b2) = buffer.cast::<IMF2DBuffer2>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                let mut start = std::ptr::null_mut();
                let mut len = 0u32;
                b2.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan0, &mut pitch, &mut start, &mut len)?;
                fill(scan0, pitch as isize, nv12, frame.as_ref().map(|v| v.as_slice()));
                b2.Unlock2D()?;
            } else {
                let mut p = std::ptr::null_mut();
                let mut max = 0u32;
                buffer.Lock(&mut p, Some(&mut max), None)?;
                let pitch = if nv12 { FRAME_W } else { FRAME_W * 4 } as isize;
                if max >= size {
                    fill(p, pitch, nv12, frame.as_ref().map(|v| v.as_slice()));
                }
                buffer.Unlock()?;
                buffer.SetCurrentLength(size)?;
            }
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(FRAME_DURATION)?;
        }
        Ok(sample)
    }
}

fn memory_sample(size: u32) -> windows::core::Result<IMFSample> {
    unsafe {
        let s = MFCreateSample()?;
        let b = MFCreateMemoryBuffer(size)?;
        b.SetCurrentLength(size)?;
        s.AddBuffer(&b)?;
        Ok(s)
    }
}

/// Writes an RGB24 frame (or a dark grey placeholder) as NV12 or RGB32 (BGRX).
fn fill(dst: *mut u8, pitch: isize, nv12: bool, rgb: Option<&[u8]>) {
    let (w, h) = (FRAME_W as usize, FRAME_H as usize);
    let px = |x: usize, y: usize| -> (i32, i32, i32) {
        match rgb {
            Some(f) if f.len() >= w * h * 3 => {
                let i = (y * w + x) * 3;
                (f[i] as i32, f[i + 1] as i32, f[i + 2] as i32)
            }
            _ => (40, 40, 40),
        }
    };
    unsafe {
        if nv12 {
            for y in 0..h {
                let row = dst.offset(y as isize * pitch);
                for x in 0..w {
                    let (r, g, b) = px(x, y);
                    *row.add(x) = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
                }
            }
            let uv = dst.offset(h as isize * pitch);
            for y in (0..h).step_by(2) {
                let row = uv.offset((y / 2) as isize * pitch);
                for x in (0..w).step_by(2) {
                    let (mut r, mut g, mut b) = (0, 0, 0);
                    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let p = px(x + dx, y + dy);
                        r += p.0;
                        g += p.1;
                        b += p.2;
                    }
                    let (r, g, b) = (r / 4, g / 4, b / 4);
                    *row.add(x) = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                    *row.add(x + 1) = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                }
            }
        } else {
            for y in 0..h {
                let row = dst.offset(y as isize * pitch);
                for x in 0..w {
                    let (r, g, b) = px(x, y);
                    let o = row.add(x * 4);
                    *o = b as u8;
                    *o.add(1) = g as u8;
                    *o.add(2) = r as u8;
                    *o.add(3) = 255;
                }
            }
        }
    }
}

impl IMFMediaEventGenerator_Impl for MediaStream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> windows::core::Result<IMFMediaEvent> {
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
        unsafe { self.queue.BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, r: Ref<IMFAsyncResult>) -> windows::core::Result<IMFMediaEvent> {
        unsafe { self.queue.EndGetEvent(r.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, v: *const PROPVARIANT) -> windows::core::Result<()> {
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, v) }
    }
}

impl IMFMediaStream_Impl for MediaStream_Impl {
    fn GetMediaSource(&self) -> windows::core::Result<IMFMediaSource> {
        self.source.lock().unwrap().clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> windows::core::Result<IMFStreamDescriptor> {
        Ok(self.descriptor.clone())
    }
    fn RequestSample(&self, token: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
        let sample = self.make_sample().map_err(|e| {
            log::line(&format!("RequestSample failed: {e}"));
            e
        })?;
        unsafe {
            if let Some(t) = token.as_ref() {
                sample.SetUnknown(&MFSampleExtension_Token, t)?;
            }
            self.queue.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)
        }
    }
}

impl IMFMediaStream2_Impl for MediaStream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> windows::core::Result<()> {
        if self.state() == value {
            return Ok(());
        }
        match value {
            MF_STREAM_STATE_PAUSED => {
                self.st.lock().unwrap().state = value;
                Ok(())
            }
            MF_STREAM_STATE_RUNNING => self.start(None),
            MF_STREAM_STATE_STOPPED => self.stop(),
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }
    fn GetStreamState(&self) -> windows::core::Result<MF_STREAM_STATE> {
        Ok(self.state())
    }
}

impl IKsControl_Impl for MediaStream_Impl {
    fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
    fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
    fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
}

// --------------------------------------------------------------------------- //
//  Media source
// --------------------------------------------------------------------------- //

#[implement(IMFMediaSourceEx, IMFAttributes, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
struct MediaSource {
    attrs: IMFAttributes,
    queue: Mutex<Option<IMFMediaEventQueue>>,
    descriptor: IMFPresentationDescriptor,
    stream: IMFMediaStream2,
}

delegate_attributes!(MediaSource_Impl);

impl MediaSource {
    fn create(init: &IMFAttributes) -> windows::core::Result<IMFMediaSourceEx> {
        unsafe {
            let attrs = new_attributes()?;
            init.CopyAllItems(&attrs)?;
            // sensor profile (as Windows' own cameras declare)
            if let (Ok(coll), Ok(profile)) = (
                MFCreateSensorProfileCollection(),
                MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null()),
            ) {
                let filter: Vec<u16> = "((RES==;FRT<=30,1;SUT==))\0".encode_utf16().collect();
                if profile.AddProfileFilter(0, PCWSTR(filter.as_ptr())).is_ok() && coll.AddProfile(&profile).is_ok() {
                    attrs.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &coll)?;
                }
            }
            let stream = MediaStream::create(0)?;
            let sd = stream.GetStreamDescriptor()?;
            let descriptor = MFCreatePresentationDescriptor(Some(&[Some(sd)]))?;
            descriptor.SelectStream(0)?; // the only stream is selected by default
            let src = MediaSource { attrs, queue: Mutex::new(Some(MFCreateEventQueue()?)), descriptor, stream: stream.clone() };
            let src: IMFMediaSourceEx = src.into();
            stream_impl(&stream).set_source(src.cast()?);
            Ok(src)
        }
    }
}

fn stream_impl(s: &IMFMediaStream2) -> &MediaStream {
    unsafe { s.as_impl() }
}

impl MediaSource_Impl {
    fn queue(&self) -> windows::core::Result<IMFMediaEventQueue> {
        self.queue.lock().unwrap().clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
}

impl IMFMediaEventGenerator_Impl for MediaSource_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> windows::core::Result<IMFMediaEvent> {
        let q = self.queue()?;
        unsafe { q.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
        unsafe { self.queue()?.BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, r: Ref<IMFAsyncResult>) -> windows::core::Result<IMFMediaEvent> {
        unsafe { self.queue()?.EndGetEvent(r.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, v: *const PROPVARIANT) -> windows::core::Result<()> {
        unsafe { self.queue()?.QueueEventParamVar(met, ext, hr, v) }
    }
}

impl IMFMediaSource_Impl for MediaSource_Impl {
    fn GetCharacteristics(&self) -> windows::core::Result<u32> {
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }
    fn CreatePresentationDescriptor(&self) -> windows::core::Result<IMFPresentationDescriptor> {
        unsafe { self.descriptor.Clone() }
    }
    fn Start(&self, pd: Ref<IMFPresentationDescriptor>, fmt: *const GUID, _start: *const PROPVARIANT) -> windows::core::Result<()> {
        let pd = pd.as_ref().ok_or(E_POINTER)?;
        if !fmt.is_null() && unsafe { *fmt } != GUID::zeroed() {
            return Err(E_INVALIDARG.into());
        }
        let q = self.queue()?;
        unsafe {
            let n = pd.GetStreamDescriptorCount()?;
            if n != 1 {
                return Err(E_INVALIDARG.into());
            }
            let mut selected = BOOL(0);
            let mut sd = None;
            pd.GetStreamDescriptorByIndex(0, &mut selected, &mut sd)?;
            let sd = sd.ok_or(E_FAIL)?;
            let s = stream_impl(&self.stream);
            let running = s.state() != MF_STREAM_STATE_STOPPED;
            log::line(&format!("source start: selected={} running={running}", selected.as_bool()));
            if selected.as_bool() && !running {
                self.descriptor.SelectStream(0)?;
                q.QueueEventParamUnk(MENewStream.0 as u32, &GUID::zeroed(), S_OK, &self.stream)?;
                let t = sd.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                s.start(Some(&t))?;
            } else if !selected.as_bool() && running {
                self.descriptor.DeselectStream(0)?;
                s.stop()?;
            }
            let t = propvariant_i64(MFGetSystemTime());
            q.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, &t)?;
        }
        Ok(())
    }
    fn Stop(&self) -> windows::core::Result<()> {
        let q = self.queue()?;
        let s = stream_impl(&self.stream);
        if s.state() != MF_STREAM_STATE_STOPPED {
            s.stop()?;
        }
        unsafe {
            self.descriptor.DeselectStream(0)?;
            let t = propvariant_i64(MFGetSystemTime());
            q.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, &t)
        }
    }
    fn Pause(&self) -> windows::core::Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }
    fn Shutdown(&self) -> windows::core::Result<()> {
        log::line("source shutdown");
        if let Some(q) = self.queue.lock().unwrap().take() {
            let _ = unsafe { q.Shutdown() };
        }
        stream_impl(&self.stream).shutdown();
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for MediaSource_Impl {
    fn GetSourceAttributes(&self) -> windows::core::Result<IMFAttributes> {
        Ok(self.attrs.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> windows::core::Result<IMFAttributes> {
        if id != 0 {
            return Err(E_INVALIDARG.into());
        }
        self.stream.cast()
    }
    fn SetD3DManager(&self, _m: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
        // Frames are produced on the CPU: keep the samples in system memory.
        Ok(())
    }
}

impl IMFGetService_Impl for MediaSource_Impl {
    fn GetService(&self, _: *const GUID, _: *const GUID, _: *mut *mut c_void) -> windows::core::Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IMFSampleAllocatorControl_Impl for MediaSource_Impl {
    fn SetDefaultAllocator(&self, id: u32, alloc: Ref<windows::core::IUnknown>) -> windows::core::Result<()> {
        if id != 0 {
            return Err(E_INVALIDARG.into());
        }
        let a = alloc.as_ref().ok_or(E_POINTER)?;
        stream_impl(&self.stream).set_allocator(a)
    }
    fn GetAllocatorUsage(&self, id: u32, input: *mut u32, usage: *mut MFSampleAllocatorUsage) -> windows::core::Result<()> {
        if input.is_null() || usage.is_null() {
            return Err(E_POINTER.into());
        }
        if id != 0 {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            *input = id;
            *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
        }
        Ok(())
    }
}

impl IKsControl_Impl for MediaSource_Impl {
    fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
    fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
    fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> windows::core::Result<()> {
        Err(ERROR_SET_NOT_FOUND.into())
    }
}

// --------------------------------------------------------------------------- //
//  Activator
// --------------------------------------------------------------------------- //

#[implement(IMFActivate, IMFAttributes)]
struct Activator {
    attrs: IMFAttributes,
    source: Mutex<Option<IMFMediaSourceEx>>,
}

delegate_attributes!(Activator_Impl);

impl IMFActivate_Impl for Activator_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        let mut src = self.source.lock().unwrap();
        if src.is_none() {
            *src = Some(MediaSource::create(&self.attrs).map_err(|e| {
                log::line(&format!("cannot create media source: {e}"));
                e
            })?);
        }
        unsafe { src.as_ref().unwrap().query(riid, ppv).ok() }
    }
    fn ShutdownObject(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn DetachObject(&self) -> windows::core::Result<()> {
        *self.source.lock().unwrap() = None;
        Ok(())
    }
}

// --------------------------------------------------------------------------- //
//  Class factory and DLL exports
// --------------------------------------------------------------------------- //

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let attrs = new_attributes()?;
        unsafe {
            attrs.SetUINT32(&MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1)?;
            attrs.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &CLSID_WCGO_VCAM)?;
        }
        let act: IMFActivate = Activator { attrs, source: Mutex::new(None) }.into();
        unsafe { act.query(riid, ppv).ok() }
    }
    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            LOCKS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || clsid.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if *clsid != CLSID_WCGO_VCAM {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let f: IClassFactory = Factory.into();
    f.query(riid, ppv)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    // the capture code keeps libusb state: never unload while the process lives
    S_FALSE
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    match register(true) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    match register(false) {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

fn module_path() -> windows::core::Result<String> {
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    let mut h = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(DllRegisterServer as *const u16),
            &mut h,
        )?;
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(Some(h), &mut buf) as usize;
        Ok(String::from_utf16_lossy(&buf[..n]))
    }
}

/// Registers the COM class in HKLM (a virtual camera source must be machine-wide,
/// because the Frame Server services load it).
fn register(add: bool) -> windows::core::Result<()> {
    use windows::Win32::System::Registry::*;
    let key = format!("Software\\Classes\\CLSID\\{{{CLSID_WCGO_VCAM:?}}}");
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    unsafe {
        if !add {
            let k = wide(&key);
            let r = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()));
            return if r.is_ok() || r.0 == 2 { Ok(()) } else { Err(r.to_hresult().into()) };
        }
        let path = module_path()?;
        for (sub, name, value) in [
            (key.clone(), None, "WebCam Go virtual camera".to_string()),
            (format!("{key}\\InprocServer32"), None, path),
            (format!("{key}\\InprocServer32"), Some("ThreadingModel"), "Both".to_string()),
        ] {
            let mut hk = HKEY::default();
            let s = wide(&sub);
            RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(s.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE,
                            KEY_WRITE, None, &mut hk, None).ok()?;
            let v = wide(&value);
            let n = name.map(wide);
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            let r = RegSetValueExW(hk, n.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null()), None, REG_SZ, Some(bytes));
            let _ = RegCloseKey(hk);
            r.ok()?;
        }
    }
    Ok(())
}
