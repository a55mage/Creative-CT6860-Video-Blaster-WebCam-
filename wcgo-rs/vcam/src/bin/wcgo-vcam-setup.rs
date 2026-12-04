//! wcgo-vcam-setup — installs or removes the "WebCam Go" virtual camera (Windows 11).
//!
//!   wcgo-vcam-setup install     copy to C:\Program Files\wcgo, register, create camera
//!   wcgo-vcam-setup uninstall   remove camera, unregister, delete files
//!   wcgo-vcam-setup status      prints "installed" or "not installed" (no admin needed)
//!   wcgo-vcam-setup run         camera visible only while this command runs
//!
//! install / uninstall need administrator rights. wcgo_vcam.dll must sit next to this
//! program. The Windows camera services cannot read files inside a user profile, so
//! the DLL is always copied to C:\Program Files\wcgo and registered from there.
//! The outcome of install / uninstall is also written to C:\ProgramData\wcgo\setup.txt,
//! so that the photo manager can show it after running this tool elevated.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use windows::core::{s, HSTRING, PCWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use wcgo_vcam::CLSID_WCGO_VCAM;

const NAME: &str = "WebCam Go";
const DLL: &str = "wcgo_vcam.dll";
const EXE: &str = "wcgo-vcam-setup.exe";

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into())).join("wcgo")
}

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into())).join("wcgo")
}

fn clsid_key() -> String {
    format!("HKLM\\Software\\Classes\\CLSID\\{{{CLSID_WCGO_VCAM:?}}}")
}

/// True if the media source is registered (the camera is created at the same time).
pub fn is_installed() -> bool {
    std::process::Command::new("reg")
        .args(["query", &clsid_key()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn create(lifetime: MFVirtualCameraLifetime, access: MFVirtualCameraAccess) -> windows::core::Result<IMFVirtualCamera> {
    let name = HSTRING::from(NAME);
    let clsid = HSTRING::from(format!("{{{CLSID_WCGO_VCAM:?}}}"));
    unsafe {
        MFCreateVirtualCamera(
            MFVirtualCameraType_SoftwareCameraSource,
            lifetime,
            access,
            PCWSTR(name.as_ptr()),
            PCWSTR(clsid.as_ptr()),
            None,
        )
    }
}

/// Calls DllRegisterServer / DllUnregisterServer of the given DLL.
fn call_register(dll: &Path, name: windows::core::PCSTR) -> Result<(), String> {
    unsafe {
        let h = LoadLibraryW(&HSTRING::from(dll.as_os_str())).map_err(|e| format!("cannot load {}: {e}", dll.display()))?;
        let f = GetProcAddress(h, name).ok_or("registration entry point missing")?;
        let f: extern "system" fn() -> windows::core::HRESULT = std::mem::transmute(f);
        f().ok().map_err(|e| format!("registration failed: {e}"))
    }
}

/// Copies a file, coping with a destination that is in use (a loaded DLL can be
/// renamed but not overwritten).
fn copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    if let (Ok(a), Ok(b)) = (std::fs::read(src), std::fs::read(dst)) {
        if a == b {
            return Ok(());
        }
    }
    if std::fs::copy(src, dst).is_ok() {
        return Ok(());
    }
    let old = dst.with_extension(format!("old{}", std::process::id()));
    std::fs::rename(dst, &old).map_err(|e| format!("cannot replace {}: {e}", dst.display()))?;
    delete_later(&old);
    std::fs::copy(src, dst).map(|_| ()).map_err(|e| format!("cannot copy to {}: {e}", dst.display()))
}

fn delete_later(p: &Path) {
    if std::fs::remove_file(p).is_err() {
        unsafe {
            let _ = MoveFileExW(&HSTRING::from(p.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
        }
    }
}

fn install() -> Result<String, String> {
    let here = std::env::current_exe().map_err(|e| e.to_string())?;
    let src_dir = here.parent().ok_or("no program folder")?.to_path_buf();
    if !src_dir.join(DLL).exists() {
        return Err(format!("{DLL} not found next to {EXE}"));
    }
    let dest = install_dir();
    std::fs::create_dir_all(&dest).map_err(|e| format!("cannot create {}: {e} (administrator rights needed)", dest.display()))?;
    if src_dir != dest {
        copy_file(&src_dir.join(DLL), &dest.join(DLL))?;
        copy_file(&here, &dest.join(EXE))?;
    }
    // diagnostics folder writable by the Frame Server service (LOCAL SERVICE)
    let data = data_dir();
    let _ = std::fs::create_dir_all(&data);
    let _ = std::process::Command::new("icacls")
        .arg(&data)
        .args(["/grant", "*S-1-5-19:(OI)(CI)M"])
        .stdout(std::process::Stdio::null())
        .status();
    call_register(&dest.join(DLL), s!("DllRegisterServer"))?;
    let cam = create(MFVirtualCameraLifetime_System, MFVirtualCameraAccess_AllUsers).map_err(|e| format!("cannot create the camera: {e}"))?;
    unsafe { cam.Start(None) }.map_err(|e| format!("cannot start the camera: {e}"))?;
    Ok(format!("Virtual camera \"{NAME}\" installed for all users."))
}

fn uninstall() -> Result<String, String> {
    let mut notes = Vec::new();
    match create(MFVirtualCameraLifetime_System, MFVirtualCameraAccess_AllUsers).and_then(|c| unsafe { c.Remove() }) {
        Ok(()) => {}
        Err(e) => notes.push(format!("camera: {e}")),
    }
    let dest = install_dir();
    let dll = dest.join(DLL);
    if dll.exists() {
        if let Err(e) = call_register(&dll, s!("DllUnregisterServer")) {
            notes.push(e);
        }
    }
    // also clear a registration made from another folder
    let _ = std::process::Command::new("reg")
        .args(["delete", &clsid_key(), "/f"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if let Ok(entries) = std::fs::read_dir(&dest) {
        for e in entries.flatten() {
            delete_later(&e.path());
        }
    }
    let _ = std::fs::remove_dir(&dest);
    if is_installed() {
        return Err(format!("still registered ({})", notes.join("; ")));
    }
    Ok(format!("Virtual camera \"{NAME}\" removed."))
}

fn report(r: &Result<String, String>) {
    let text = match r {
        Ok(m) => format!("ok\n{m}\n"),
        Err(e) => format!("error\n{e}\n"),
    };
    let data = data_dir();
    let _ = std::fs::create_dir_all(&data);
    let _ = std::fs::write(data.join("setup.txt"), text);
}

fn main() -> ExitCode {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    if cmd == "status" {
        println!("{}", if is_installed() { "installed" } else { "not installed" });
        return ExitCode::SUCCESS;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            eprintln!("Media Foundation not available: {e}");
            return ExitCode::FAILURE;
        }
    }
    let r = match cmd.as_str() {
        "install" => install(),
        "uninstall" | "remove" => uninstall(),
        "run" => (|| {
            let cam = create(MFVirtualCameraLifetime_Session, MFVirtualCameraAccess_CurrentUser).map_err(|e| e.to_string())?;
            unsafe { cam.Start(None) }.map_err(|e| e.to_string())?;
            println!("Virtual camera \"{NAME}\" is available to your apps. Press Enter to remove it.");
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
            unsafe { cam.Remove() }.map_err(|e| e.to_string())?;
            Ok("Removed.".to_string())
        })(),
        _ => {
            println!("usage: wcgo-vcam-setup install | uninstall | status | run");
            return ExitCode::SUCCESS;
        }
    };
    if cmd != "run" {
        report(&r);
    }
    match r {
        Ok(m) => {
            println!("{m}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}
