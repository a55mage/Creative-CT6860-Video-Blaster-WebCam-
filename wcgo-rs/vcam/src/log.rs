//! Minimal diagnostics log: the DLL runs inside Windows services, so write to
//! %ProgramData%\wcgo\vcam.log (only if that folder exists).

use std::io::Write;

pub fn line(msg: &str) {
    let dir = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()) + "\\wcgo";
    if !std::path::Path::new(&dir).is_dir() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{dir}\\vcam.log")) {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let _ = writeln!(f, "{t:.3} [{} {exe}] {msg}", std::process::id());
    }
}
