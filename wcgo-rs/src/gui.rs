//! Graphical photo manager (egui).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use eframe::egui;
use egui::{Color32, Key, RichText};
use egui_extras::{Column, TableBuilder};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use serde::{Deserialize, Serialize};

use std::sync::Mutex;

use crate::camera::{not_found_help, Camera, MemoryInfo, Photo};
use crate::video::{Format, Webcam};

/// Latest webcam frame, shared between the worker and the UI.
struct LiveFrame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    /// the original JPEG (or `None` for uncompressed frames), used for snapshots
    jpeg: Option<Vec<u8>>,
    fps: f32,
    seq: u64,
}
type LiveSlot = Arc<Mutex<Option<LiveFrame>>>;

const WEBCAM_SIZES: [(u32, u32, &str); 4] = [
    (176, 144, "176 x 144 (uncompressed)"),
    (320, 240, "320 x 240"),
    (352, 288, "352 x 288"),
    (640, 480, "640 x 480"),
];
use crate::device::CamError;

const APP_TITLE: &str = "WebCam Go Photo Manager";

// --------------------------------------------------------------------------- //
//  Settings
// --------------------------------------------------------------------------- //
#[derive(Serialize, Deserialize, Default)]
struct Config {
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    delete_after: bool,
}

fn config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".wcgo.json"))
}

fn load_config() -> Config {
    config_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(c: &Config) {
    if let (Some(p), Ok(s)) = (config_path(), serde_json::to_string_pretty(c)) {
        let _ = std::fs::write(p, s);
    }
}

fn default_folder() -> PathBuf {
    dirs::picture_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("WebCam Go")
}

fn human(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB", n as f64 / 1024.0)
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = path.parent() {
            let _ = open::that(dir);
        }
    }
}

fn ask(title: &str, text: &str, level: MessageLevel) -> bool {
    MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_level(level)
        .set_buttons(MessageButtons::YesNo)
        .show()
        == MessageDialogResult::Yes
}

fn tell(text: &str, level: MessageLevel) {
    MessageDialog::new().set_title(APP_TITLE).set_description(text).set_level(level).show();
}

/// Decodes a photo for the preview. The camera writes baseline JPEGs with one
/// non-interleaved scan per component, which the `image` crate's default decoder
/// renders wrongly, so `jpeg-decoder` is used.
fn decode_jpeg(path: &Path) -> Option<image::DynamicImage> {
    let file = std::fs::File::open(path).ok()?;
    let mut dec = jpeg_decoder::Decoder::new(std::io::BufReader::new(file));
    let pixels = dec.decode().ok()?;
    let info = dec.info()?;
    let (w, h) = (info.width as u32, info.height as u32);
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(image::DynamicImage::ImageRgb8),
        jpeg_decoder::PixelFormat::L8 => image::GrayImage::from_raw(w, h, pixels).map(image::DynamicImage::ImageLuma8),
        _ => None,
    }
}

/// Virtual camera setup (Windows 11): the setup tool `wcgo-vcam-setup.exe` and the
/// media source `wcgo_vcam.dll` ship next to this program.
mod vcam {
    use std::path::PathBuf;

    const CLSID_KEY: &str = "HKLM\\Software\\Classes\\CLSID\\{A802CC47-7733-48D0-9D07-A1447AAEFE2A}";

    fn setup_exe() -> Option<PathBuf> {
        let p = std::env::current_exe().ok()?.parent()?.join("wcgo-vcam-setup.exe");
        p.exists().then_some(p)
    }

    pub fn supported() -> bool {
        cfg!(windows) && setup_exe().is_some()
    }

    pub fn installed() -> bool {
        cfg!(windows)
            && std::process::Command::new("reg")
                .args(["query", CLSID_KEY])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
    }

    /// Runs `wcgo-vcam-setup <cmd>` elevated and returns its report.
    pub fn run_elevated(cmd: &str) -> Result<String, String> {
        let exe = setup_exe().ok_or("wcgo-vcam-setup.exe not found next to the program")?;
        let report = PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("wcgo")
            .join("setup.txt");
        let _ = std::fs::remove_file(&report);
        let script = format!(
            "try {{ $p = Start-Process -FilePath '{}' -ArgumentList '{cmd}' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 1223 }}",
            exe.display().to_string().replace('\'', "''")
        );
        let mut c = std::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let status = c.status().map_err(|e| format!("cannot start the setup tool: {e}"))?;
        if status.code() == Some(1223) {
            return Err("Administrator permission was not granted.".into());
        }
        match std::fs::read_to_string(&report) {
            Ok(r) => {
                let mut lines = r.lines();
                let ok = lines.next() == Some("ok");
                let msg = lines.collect::<Vec<_>>().join("\n");
                if ok { Ok(msg) } else { Err(msg) }
            }
            Err(_) if status.success() => Ok("Done.".into()),
            Err(_) => Err(format!("The setup tool failed (exit code {:?}).", status.code())),
        }
    }
}

// --------------------------------------------------------------------------- //
//  Worker thread: the only owner of the camera
// --------------------------------------------------------------------------- //
enum Task {
    Connect,
    Download { photos: Vec<Photo>, dest: PathBuf, delete_after: bool },
    Delete(Vec<Photo>),
    Webcam { width: u32, height: u32 },
    Quit,
}

enum Event {
    Status(String),
    Listed(Vec<Photo>, Option<MemoryInfo>),
    Progress { text: String, frac: Option<f32>, name: Option<String> },
    FileDone { name: String, problem: Option<String> },
    DownloadFinished { ok: usize, bad: Vec<String>, cancelled: bool, deleted: usize, kept: Vec<String> },
    DeleteFinished { deleted: usize, kept: Vec<String> },
    Error { text: String, not_found: bool },
    WebcamStarted(String),
    WebcamStopped(Option<String>),
    /// result of installing / removing the virtual camera: (ok, message)
    VcamDone(bool, String),
}

struct Worker {
    rx: Receiver<Task>,
    tx: Sender<Event>,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
    cam: Option<Camera>,
    live: LiveSlot,
    webcam_stop: Arc<AtomicBool>,
}

impl Worker {
    fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        self.ctx.request_repaint();
    }

    fn run(mut self) {
        while let Ok(task) = self.rx.recv() {
            let res = match task {
                Task::Quit => break,
                Task::Connect => self.connect(),
                Task::Download { photos, dest, delete_after } => self.download(photos, dest, delete_after),
                Task::Delete(photos) => self.delete(photos),
                Task::Webcam { width, height } => {
                    self.webcam(width, height);
                    Ok(())
                }
            };
            if let Err(e) = res {
                self.cam = None;
                let not_found = matches!(e, CamError::NotFound(_));
                self.send(Event::Error { text: e.to_string(), not_found });
            }
        }
        self.cam = None; // closes the session and restores the bridge registers
    }

    fn cam(&mut self) -> Result<&mut Camera, CamError> {
        if self.cam.is_none() {
            self.cam = Some(Camera::open()?);
        }
        Ok(self.cam.as_mut().unwrap())
    }

    fn list(&mut self) -> Result<(), CamError> {
        self.send(Event::Status("Reading the photo list…".into()));
        let cam = self.cam()?;
        let mem = cam.memory_info().ok();
        let photos = cam.list_photos()?;
        self.send(Event::Listed(photos, mem));
        Ok(())
    }

    /// Streams live video until `webcam_stop` is set, then goes back to photo mode.
    fn webcam(&mut self, width: u32, height: u32) {
        self.cam = None; // leave the file-system session first
        self.webcam_stop.store(false, Ordering::SeqCst);
        let res = (|| -> Result<(), CamError> {
            let mut cam = Webcam::open()?;
            cam.start(width, height)?;
            self.send(Event::WebcamStarted(format!("{:?}", cam.sensor)));
            let (live, ctx, stop) = (self.live.clone(), self.ctx.clone(), self.webcam_stop.clone());
            let mut t_last = std::time::Instant::now();
            let mut fps = 0.0f32;
            let mut seq = 0u64;
            cam.stream(std::time::Duration::from_secs(5), |f| {
                if stop.load(Ordering::SeqCst) {
                    return false;
                }
                let dt = t_last.elapsed().as_secs_f32();
                t_last = std::time::Instant::now();
                if dt > 0.0 {
                    fps = if fps == 0.0 { 1.0 / dt } else { fps * 0.9 + 0.1 / dt };
                }
                if let Some(rgb) = f.to_rgb() {
                    seq += 1;
                    let jpeg = (f.format == Format::Jpeg).then(|| f.data.clone());
                    *live.lock().unwrap() = Some(LiveFrame { width: f.width, height: f.height, rgb, jpeg, fps, seq });
                    ctx.request_repaint();
                }
                true
            })?;
            Ok(())
        })();
        self.send(Event::WebcamStopped(res.err().map(|e| e.to_string())));
        // back to photo mode
        if let Err(e) = self.connect() {
            self.send(Event::Error { text: e.to_string(), not_found: matches!(e, CamError::NotFound(_)) });
        }
    }

    fn connect(&mut self) -> Result<(), CamError> {
        self.cam = None;
        self.send(Event::Status("Connecting to the camera…".into()));
        self.cam()?;
        self.list()
    }

    fn download(&mut self, photos: Vec<Photo>, dest: PathBuf, delete_after: bool) -> Result<(), CamError> {
        self.cancel.store(false, Ordering::SeqCst);
        let total: u64 = photos.iter().map(|p| p.size as u64).sum::<u64>().max(1);
        let mut done_before = 0u64;
        let (mut ok, mut bad) = (Vec::new(), Vec::new());
        let n = photos.len();
        for (i, p) in photos.iter().enumerate() {
            if self.cancel.load(Ordering::SeqCst) {
                break;
            }
            let tx = self.tx.clone();
            let ctx = self.ctx.clone();
            let cancel = self.cancel.clone();
            let name = p.name.clone();
            let base = done_before;
            let mut prog = move |d: usize, _t: usize| {
                let _ = tx.send(Event::Progress {
                    text: format!("Downloading {name} ({} of {n})", i + 1),
                    frac: Some((base + d as u64) as f32 / total as f32),
                    name: Some(name.clone()),
                });
                ctx.request_repaint();
                !cancel.load(Ordering::SeqCst)
            };
            let r = match self.cam()?.download(p, &dest, &mut prog, false) {
                Ok(r) => r,
                Err(_) if self.cancel.load(Ordering::SeqCst) => break,
                Err(e) => return Err(e),
            };
            done_before += p.size as u64;
            if r.ok() { ok.push(p.clone()) } else { bad.push(p.name.clone()) }
            self.send(Event::FileDone { name: p.name.clone(), problem: r.problem });
        }
        let cancelled = self.cancel.load(Ordering::SeqCst);
        let (mut deleted, mut kept) = (0, Vec::new());
        if delete_after && !ok.is_empty() && !cancelled {
            self.send(Event::Progress { text: "Deleting downloaded photos from the camera…".into(), frac: None, name: None });
            let k = self.cam()?.delete(&ok)?;
            deleted = ok.len() - k.len();
            kept = k.into_iter().map(|p| p.name).collect();
        }
        self.send(Event::DownloadFinished { ok: ok.len(), bad, cancelled, deleted, kept });
        if deleted > 0 {
            self.list()?;
        }
        Ok(())
    }

    fn delete(&mut self, photos: Vec<Photo>) -> Result<(), CamError> {
        self.send(Event::Progress {
            text: format!("Deleting {} from the camera…", plural(photos.len(), "photo")),
            frac: None,
            name: None,
        });
        let kept = self.cam()?.delete(&photos)?;
        self.send(Event::DeleteFinished {
            deleted: photos.len() - kept.len(),
            kept: kept.into_iter().map(|p| p.name).collect(),
        });
        self.list()
    }
}

// --------------------------------------------------------------------------- //
//  Application
// --------------------------------------------------------------------------- //
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Size,
    Status,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    New,
    Downloaded,
}

struct App {
    tasks: Sender<Task>,
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,

    cfg: Config,
    folder: String,
    photos: Vec<Photo>,
    memory: Option<MemoryInfo>,
    problems: HashMap<String, String>,
    row_state: HashMap<String, String>, // transient status ("downloading…")
    selected: HashSet<String>,
    anchor: Option<String>,
    sort: SortKey,
    sort_rev: bool,
    filter: Filter,

    busy: bool,
    connected: bool,
    status: String,
    status_at: f64,
    progress: Option<f32>, // None = indeterminate while busy
    open_after: Option<String>,
    preview: Option<(PathBuf, Option<egui::TextureHandle>)>,
    /// keyboard modifiers held when the mouse button was pressed
    press_mods: egui::Modifiers,

    live: LiveSlot,
    webcam_stop: Arc<AtomicBool>,
    webcam_on: bool,
    webcam_size: usize,
    webcam_info: String,
    live_tex: Option<(u64, egui::TextureHandle)>,

    /// sender for events produced outside the worker (virtual camera setup)
    side_tx: Sender<Event>,
    vcam_installed: bool,
    vcam_busy: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (ttx, trx) = channel();
        let (etx, erx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let live: LiveSlot = Arc::new(Mutex::new(None));
        let webcam_stop = Arc::new(AtomicBool::new(false));
        let side_tx = etx.clone();
        let worker = Worker {
            rx: trx,
            tx: etx,
            cancel: cancel.clone(),
            ctx: cc.egui_ctx.clone(),
            cam: None,
            live: live.clone(),
            webcam_stop: webcam_stop.clone(),
        };
        let handle = thread::spawn(move || worker.run());
        // labels must not swallow clicks meant for the table rows
        cc.egui_ctx.all_styles_mut(|s| s.interaction.selectable_labels = false);
        let cfg = load_config();
        let folder = cfg.folder.clone().unwrap_or_else(|| default_folder().display().to_string());
        let mut app = App {
            tasks: ttx,
            events: erx,
            cancel,
            worker: Some(handle),
            cfg,
            folder,
            photos: Vec::new(),
            memory: None,
            problems: HashMap::new(),
            row_state: HashMap::new(),
            selected: HashSet::new(),
            anchor: None,
            sort: SortKey::Name,
            sort_rev: false,
            filter: Filter::All,
            busy: false,
            connected: false,
            status: String::new(),
            status_at: 0.0,
            progress: Some(0.0),
            open_after: None,
            preview: None,
            press_mods: egui::Modifiers::NONE,
            live,
            webcam_stop,
            webcam_on: false,
            webcam_size: 2,
            webcam_info: String::new(),
            live_tex: None,
            side_tx,
            vcam_installed: vcam::installed(),
            vcam_busy: false,
        };
        app.connect();
        app
    }

    // -- state helpers -------------------------------------------------------
    fn local(&self, name: &str) -> PathBuf {
        Path::new(&self.folder).join(name)
    }
    fn exists(&self, p: &Photo) -> bool {
        self.local(&p.name).exists()
    }
    fn status_text(&self, p: &Photo) -> String {
        if let Some(s) = self.row_state.get(&p.name) {
            return s.clone();
        }
        if let Some(pr) = self.problems.get(&p.name) {
            return format!("damaged: {pr}");
        }
        if self.exists(p) { "downloaded".into() } else { "new".into() }
    }
    fn selection(&self) -> Vec<Photo> {
        self.photos.iter().filter(|p| self.selected.contains(&p.name)).cloned().collect()
    }
    fn idle(&self) -> bool {
        self.connected && !self.busy
    }
    fn save_settings(&mut self) {
        self.cfg.folder = Some(self.folder.clone());
        save_config(&self.cfg);
    }

    fn visible(&self) -> Vec<Photo> {
        let mut v: Vec<Photo> = self
            .photos
            .iter()
            .filter(|p| match self.filter {
                Filter::All => true,
                Filter::New => !self.exists(p),
                Filter::Downloaded => self.exists(p),
            })
            .cloned()
            .collect();
        match self.sort {
            SortKey::Name => v.sort_by(|a, b| a.name.cmp(&b.name)),
            SortKey::Size => v.sort_by_key(|p| p.size),
            SortKey::Status => v.sort_by_key(|p| (self.status_text(p), p.name.clone())),
        }
        if self.sort_rev {
            v.reverse();
        }
        v
    }

    // -- actions -------------------------------------------------------------
    fn connect(&mut self) {
        if self.busy {
            return;
        }
        self.connected = false;
        self.busy = true;
        self.progress = None;
        self.status = "Connecting to the camera…".into();
        let _ = self.tasks.send(Task::Connect);
    }

    fn start_download(&mut self, photos: Vec<Photo>, open_after: Option<String>) {
        if photos.is_empty() {
            tell("There is nothing to download.", MessageLevel::Info);
            return;
        }
        let delete_after = self.cfg.delete_after && open_after.is_none();
        if delete_after
            && !ask(
                APP_TITLE,
                &format!(
                    "After downloading, {} will be deleted from the camera (only the ones that download correctly).\n\nContinue?",
                    plural(photos.len(), "photo")
                ),
                MessageLevel::Warning,
            )
        {
            return;
        }
        self.save_settings();
        for p in &photos {
            self.problems.remove(&p.name);
            self.row_state.insert(p.name.clone(), "waiting…".into());
        }
        self.open_after = open_after;
        self.busy = true;
        self.progress = Some(0.0);
        self.status = format!("Downloading {}…", plural(photos.len(), "photo"));
        let _ = self.tasks.send(Task::Download { photos, dest: PathBuf::from(&self.folder), delete_after });
    }

    fn download_new(&mut self) {
        let v: Vec<Photo> = self.photos.iter().filter(|p| !self.exists(p)).cloned().collect();
        self.start_download(v, None);
    }

    fn download_selected(&mut self) {
        if self.idle() {
            let v = self.selection();
            self.start_download(v, None);
        }
    }

    fn open_photo(&mut self, p: &Photo) {
        if self.exists(p) {
            let _ = open::that(self.local(&p.name));
        } else if self.idle() {
            self.start_download(vec![p.clone()], Some(p.name.clone()));
        }
    }

    fn delete(&mut self, photos: Vec<Photo>) {
        if photos.is_empty() || !self.idle() {
            return;
        }
        let missing: Vec<&Photo> = photos.iter().filter(|p| !self.exists(p)).collect();
        let mut msg = format!(
            "Delete {} from the camera's memory?\n\nThis cannot be undone.",
            plural(photos.len(), "photo")
        );
        if !missing.is_empty() {
            let mut names: Vec<&str> = missing.iter().take(5).map(|p| p.name.as_str()).collect();
            if missing.len() > 5 {
                names.push("…");
            }
            msg += &format!(
                "\n\nWARNING: {} {} NOT been downloaded to the current folder and will be lost: {}",
                plural(missing.len(), "photo"),
                if missing.len() == 1 { "has" } else { "have" },
                names.join(", ")
            );
        }
        if !ask(APP_TITLE, &msg, MessageLevel::Warning) {
            return;
        }
        for p in &photos {
            self.row_state.insert(p.name.clone(), "deleting…".into());
        }
        self.busy = true;
        self.progress = None;
        let _ = self.tasks.send(Task::Delete(photos));
    }

    fn delete_selected(&mut self) {
        let v = self.selection();
        self.delete(v);
    }

    fn delete_downloaded(&mut self) {
        let v: Vec<Photo> = self
            .photos
            .iter()
            .filter(|p| self.exists(p) && !self.problems.contains_key(&p.name))
            .cloned()
            .collect();
        if v.is_empty() {
            tell("No photo on the camera has been downloaded to the current folder yet.", MessageLevel::Info);
            return;
        }
        self.delete(v);
    }

    /// Installs or removes the "WebCam Go" virtual camera by running the setup tool
    /// with administrator rights (Windows shows the UAC prompt).
    fn vcam_action(&mut self, install: bool) {
        let text = if install {
            "Install the \"WebCam Go\" virtual camera?\n\nIt lets Teams, Zoom, browsers and the Windows Camera app use \
             the camera. Windows will ask for administrator permission.\n\nWhile another app uses the virtual camera, \
             this window cannot access the camera (and vice versa)."
        } else {
            "Remove the \"WebCam Go\" virtual camera?\n\nWindows will ask for administrator permission."
        };
        if !ask(APP_TITLE, text, MessageLevel::Info) {
            return;
        }
        self.vcam_busy = true;
        let tx = self.side_tx.clone();
        thread::spawn(move || {
            let r = vcam::run_elevated(if install { "install" } else { "uninstall" });
            let _ = tx.send(match r {
                Ok(m) => Event::VcamDone(true, m),
                Err(e) => Event::VcamDone(false, e),
            });
        });
    }

    fn toggle_webcam(&mut self) {
        if self.webcam_on {
            self.webcam_stop.store(true, Ordering::SeqCst);
            self.status = "Stopping the webcam…".into();
            self.status_at = 0.0;
        } else if self.idle() || !self.busy {
            let (w, h, _) = WEBCAM_SIZES[self.webcam_size];
            self.webcam_on = true;
            self.busy = true;
            self.progress = None;
            self.status = "Starting the webcam…".into();
            self.status_at = 0.0;
            let _ = self.tasks.send(Task::Webcam { width: w, height: h });
        }
    }

    fn snapshot(&mut self) {
        let guard = self.live.lock().unwrap();
        let Some(f) = guard.as_ref() else { return };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = std::fs::create_dir_all(&self.folder);
        let res = match &f.jpeg {
            Some(j) => {
                let p = Path::new(&self.folder).join(format!("webcam_{stamp}.jpg"));
                std::fs::write(&p, j).map(|_| p).map_err(|e| e.to_string())
            }
            None => {
                let p = Path::new(&self.folder).join(format!("webcam_{stamp}.png"));
                image::RgbImage::from_raw(f.width, f.height, f.rgb.clone())
                    .ok_or_else(|| "bad frame".to_string())
                    .and_then(|img| img.save(&p).map(|_| p).map_err(|e| e.to_string()))
            }
        };
        drop(guard);
        match res {
            Ok(p) => {
                self.status = format!("Snapshot saved: {}", p.display());
                self.status_at = -1.0;
            }
            Err(e) => tell(&format!("Cannot save the snapshot: {e}"), MessageLevel::Error),
        }
    }

    fn webcam_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Stop webcam").clicked() {
                self.toggle_webcam();
            }
            if ui.add_enabled(self.live.lock().unwrap().is_some(), egui::Button::new("Snapshot")).clicked() {
                self.snapshot();
            }
            ui.label(RichText::new(&self.webcam_info).weak());
        });
        ui.separator();
        let frame = {
            let g = self.live.lock().unwrap();
            g.as_ref().map(|f| (f.seq, f.width, f.height, f.fps, if self.live_tex.as_ref().map(|t| t.0) == Some(f.seq) { None } else { Some(f.rgb.clone()) }))
        };
        match frame {
            None => {
                ui.centered_and_justified(|ui| ui.label("Waiting for video…"));
            }
            Some((seq, w, h, fps, rgb)) => {
                if let Some(rgb) = rgb {
                    let img = egui::ColorImage::from_rgb([w as usize, h as usize], &rgb);
                    match &mut self.live_tex {
                        Some((s, tex)) => {
                            tex.set(img, egui::TextureOptions::LINEAR);
                            *s = seq;
                        }
                        None => {
                            let tex = ui.ctx().load_texture("webcam", img, egui::TextureOptions::LINEAR);
                            self.live_tex = Some((seq, tex));
                        }
                    }
                }
                if let Some((_, tex)) = &self.live_tex {
                    let avail = ui.available_size() - egui::vec2(0.0, 24.0);
                    let ts = egui::vec2(w as f32, h as f32);
                    let scale = (avail.x / ts.x).min(avail.y / ts.y).max(0.1);
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Image::from_texture((tex.id(), ts * scale)));
                        ui.label(format!("{w} x {h} · {fps:.1} fps"));
                    });
                }
            }
        }
    }

    fn browse(&mut self) {
        if let Some(d) = rfd::FileDialog::new().set_directory(&self.folder).pick_folder() {
            self.folder = d.display().to_string();
            self.save_settings();
        }
    }

    fn select_where(&mut self, f: impl Fn(&App, &Photo) -> bool) {
        let names: HashSet<String> = self.visible().iter().filter(|p| f(self, p)).map(|p| p.name.clone()).collect();
        self.selected = names;
    }

    // -- events from the worker ---------------------------------------------
    fn handle_events(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                Event::Status(s) => self.status = s,
                Event::Listed(photos, mem) => {
                    self.selected.retain(|n| photos.iter().any(|p| &p.name == n));
                    self.problems.retain(|n, _| photos.iter().any(|p| &p.name == n));
                    self.row_state.clear();
                    self.photos = photos;
                    self.memory = mem;
                    self.connected = true;
                    self.busy = false;
                    self.progress = Some(0.0);
                    self.status.clear();
                }
                Event::Progress { text, frac, name } => {
                    self.status = text;
                    self.progress = frac;
                    if let Some(n) = name {
                        self.row_state.insert(n, "downloading…".into());
                    }
                }
                Event::FileDone { name, problem } => {
                    self.row_state.remove(&name);
                    if let Some(p) = problem {
                        self.problems.insert(name, p);
                    }
                }
                Event::DownloadFinished { ok, bad, cancelled, deleted, kept } => {
                    self.busy = false;
                    self.row_state.clear();
                    self.progress = Some(if cancelled { 0.0 } else { 1.0 });
                    let mut parts = vec![format!("{} downloaded", plural(ok, "photo"))];
                    if deleted > 0 {
                        parts.push(format!("{deleted} deleted from the camera"));
                    }
                    if cancelled {
                        parts.push("cancelled".into());
                    }
                    self.status = parts.join(" · ");
                    self.status_at = -1.0;
                    if !bad.is_empty() {
                        tell(
                            &format!("These photos were saved but look damaged (they were not deleted from the camera):\n{}", bad.join(", ")),
                            MessageLevel::Warning,
                        );
                    }
                    if !kept.is_empty() {
                        tell(&format!("These photos could not be deleted from the camera:\n{}", kept.join(", ")), MessageLevel::Warning);
                    }
                    if let Some(t) = self.open_after.take() {
                        let p = self.local(&t);
                        if ok > 0 && p.exists() {
                            let _ = open::that(p);
                        }
                    }
                }
                Event::DeleteFinished { deleted, kept } => {
                    self.status = format!("{} deleted from the camera", plural(deleted, "photo"));
                    self.status_at = -1.0;
                    if !kept.is_empty() {
                        tell(&format!("These photos are still on the camera (deletion failed):\n{}", kept.join(", ")), MessageLevel::Warning);
                    }
                }
                Event::VcamDone(ok, msg) => {
                    self.vcam_busy = false;
                    self.vcam_installed = vcam::installed();
                    tell(&msg, if ok { MessageLevel::Info } else { MessageLevel::Error });
                }
                Event::WebcamStarted(sensor) => {
                    self.webcam_info = format!("sensor {sensor}");
                    self.status = "Webcam running".into();
                    self.status_at = 0.0;
                }
                Event::WebcamStopped(err) => {
                    self.webcam_on = false;
                    self.live_tex = None;
                    *self.live.lock().unwrap() = None;
                    if let Some(e) = err {
                        tell(&format!("Webcam stopped: {e}"), MessageLevel::Error);
                    }
                }
                Event::Error { text, not_found } => {
                    self.busy = false;
                    self.connected = false;
                    self.photos.clear();
                    self.selected.clear();
                    self.row_state.clear();
                    self.progress = Some(0.0);
                    self.status.clear();
                    let detail = if not_found {
                        format!("{text}.\n\n{}", not_found_help())
                    } else {
                        format!("{text}.\n\nDisconnect and reconnect the camera, then press Refresh.")
                    };
                    tell(&detail, MessageLevel::Error);
                }
            }
        }
    }

    fn summary(&mut self, now: f64) -> String {
        // messages about a finished operation give way to the summary after 6 s
        if !self.busy && !self.status.is_empty() && self.status_at > 0.0 && now - self.status_at > 6.0 {
            self.status.clear();
        }
        if !self.status.is_empty() {
            return self.status.clone();
        }
        if !self.connected {
            return "Camera not connected — press Refresh (F5) after connecting it.".into();
        }
        let total: u64 = self.photos.iter().map(|p| p.size as u64).sum();
        let new = self.photos.iter().filter(|p| !self.exists(p)).count();
        let mut s = format!("{} on the camera ({}) · {new} new", plural(self.photos.len(), "photo"), human(total));
        if let Some(m) = &self.memory {
            if m.total > 0 {
                s += &format!(" · memory: {} free of {}", human(m.free), human(m.total));
            }
        }
        let sel = self.selection();
        if !sel.is_empty() {
            s += &format!(" · {} selected ({})", sel.len(), human(sel.iter().map(|p| p.size as u64).sum()));
        }
        s
    }

    // -- preview -------------------------------------------------------------
    fn preview_texture(&mut self, ctx: &egui::Context, path: &Path) -> Option<egui::TextureHandle> {
        if let Some((p, t)) = &self.preview {
            if p == path {
                return t.clone();
            }
        }
        let tex = decode_jpeg(path).map(|img| {
            let img = img.thumbnail(640, 480).to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            let ci = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            ctx.load_texture(path.display().to_string(), ci, egui::TextureOptions::LINEAR)
        });
        self.preview = Some((path.to_path_buf(), tex.clone()));
        tex
    }

    // -- UI ------------------------------------------------------------------
    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let idle = self.idle();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Choose download folder…").clicked() {
                    self.browse();
                }
                if ui.button("Open download folder").clicked() {
                    let _ = std::fs::create_dir_all(&self.folder);
                    let _ = open::that(&self.folder);
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Select", |ui| {
                if ui.button("Select all   (Ctrl+A)").clicked() {
                    self.select_where(|_, _| true);
                }
                if ui.button("Select none").clicked() {
                    self.selected.clear();
                }
                if ui.button("Select new").clicked() {
                    self.select_where(|a, p| !a.exists(p));
                }
                if ui.button("Select downloaded").clicked() {
                    self.select_where(|a, p| a.exists(p));
                }
                if ui.button("Invert selection").clicked() {
                    let cur = self.selected.clone();
                    self.select_where(move |_, p| !cur.contains(&p.name));
                }
            });
            ui.menu_button("Camera", |ui| {
                if ui.add_enabled(!self.busy, egui::Button::new("Refresh   (F5)")).clicked() {
                    self.connect();
                }
                ui.separator();
                if ui.add_enabled(idle, egui::Button::new("Download selected   (Enter)")).clicked() {
                    self.download_selected();
                }
                if ui.add_enabled(idle, egui::Button::new("Download all new")).clicked() {
                    self.download_new();
                }
                ui.separator();
                if ui.add_enabled(idle, egui::Button::new("Delete selected from camera…   (Del)")).clicked() {
                    self.delete_selected();
                }
                if ui.add_enabled(idle, egui::Button::new("Delete downloaded photos from camera…")).clicked() {
                    self.delete_downloaded();
                }
                if vcam::supported() {
                    ui.separator();
                    ui.label(RichText::new(if self.vcam_installed {
                        "Virtual camera: installed"
                    } else {
                        "Virtual camera: not installed"
                    }).weak());
                    let label = if self.vcam_installed { "Uninstall virtual camera…" } else { "Install virtual camera…" };
                    if ui.add_enabled(!self.vcam_busy, egui::Button::new(label)).clicked() {
                        self.vcam_action(!self.vcam_installed);
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("Connection help").clicked() {
                    tell(not_found_help(), MessageLevel::Info);
                }
                if ui.button("About").clicked() {
                    tell(
                        &format!(
                            "{APP_TITLE} {}\n\nCreative Video Blaster WebCam Go (CT6860, USB 1046:9967)\nUser-space driver based on libusb.",
                            env!("CARGO_PKG_VERSION")
                        ),
                        MessageLevel::Info,
                    );
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let idle = self.idle();
        let has_sel = !self.selected.is_empty();
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.busy, egui::Button::new("Refresh")).clicked() {
                self.connect();
            }
            if ui.add_enabled(idle, egui::Button::new("Download new")).clicked() {
                self.download_new();
            }
            if ui.add_enabled(idle && has_sel, egui::Button::new("Download selected")).clicked() {
                self.download_selected();
            }
            if ui.add_enabled(idle && has_sel, egui::Button::new("Delete from camera…")).clicked() {
                self.delete_selected();
            }
            if ui.add_enabled(self.busy && self.connected && !self.webcam_on, egui::Button::new("Cancel")).clicked() {
                self.cancel.store(true, Ordering::SeqCst);
            }
            ui.separator();
            let label = if self.webcam_on { "Stop webcam" } else { "Webcam" };
            if ui.add_enabled(self.webcam_on || !self.busy, egui::Button::new(label)).clicked() {
                self.toggle_webcam();
            }
            ui.add_enabled_ui(!self.webcam_on, |ui| {
                egui::ComboBox::from_id_salt("wsize")
                    .selected_text(WEBCAM_SIZES[self.webcam_size].2)
                    .show_ui(ui, |ui| {
                        for (i, s) in WEBCAM_SIZES.iter().enumerate() {
                            ui.selectable_value(&mut self.webcam_size, i, s.2);
                        }
                    });
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::ComboBox::from_id_salt("filter")
                    .selected_text(match self.filter {
                        Filter::All => "all",
                        Filter::New => "new",
                        Filter::Downloaded => "downloaded",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.filter, Filter::All, "all");
                        ui.selectable_value(&mut self.filter, Filter::New, "new");
                        ui.selectable_value(&mut self.filter, Filter::Downloaded, "downloaded");
                    });
                ui.label("Filter:");
            });
        });
    }

    fn bottom(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Download to:");
            let w = ui.available_width() - 130.0;
            let r = ui.add(egui::TextEdit::singleline(&mut self.folder).desired_width(w.max(100.0)));
            if r.lost_focus() {
                self.save_settings();
            }
            if ui.button("Browse…").clicked() {
                self.browse();
            }
            if ui.button("Open").clicked() {
                let _ = std::fs::create_dir_all(&self.folder);
                let _ = open::that(&self.folder);
            }
        });
        if ui
            .checkbox(&mut self.cfg.delete_after, "Delete from camera after a successful download")
            .changed()
        {
            self.save_settings();
        }
        ui.add_space(4.0);
        let bar = match (self.busy, self.progress) {
            (true, None) => Some(egui::ProgressBar::new(0.0).animate(true)),
            (true, Some(f)) => Some(egui::ProgressBar::new(f)),
            (false, Some(f)) if f > 0.0 => Some(egui::ProgressBar::new(f)),
            _ => None,
        };
        match bar {
            Some(b) => {
                ui.add(b.desired_height(8.0));
            }
            None => {
                ui.add_space(8.0 + ui.spacing().item_spacing.y);
            }
        }
        let now = ui.input(|i| i.time);
        if self.status_at < 0.0 {
            self.status_at = now; // stamp a message set by an event handler
        }
        let text = self.summary(now);
        if !self.status.is_empty() && !self.busy {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        ui.label(text);
        ui.add_space(2.0);
    }

    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        let sel = self.selection();
        if sel.len() != 1 {
            ui.centered_and_justified(|ui| {
                ui.label(if sel.is_empty() { "Select a photo".to_string() } else { plural(sel.len(), "photo") + " selected" });
            });
            return;
        }
        let p = &sel[0];
        let path = self.local(&p.name);
        let info = format!("{}\n{} · {}", p.name, human(p.size as u64), self.status_text(p));
        let avail = ui.available_size() - egui::vec2(0.0, 60.0);
        if self.exists(p) {
            if let Some(tex) = self.preview_texture(ui.ctx(), &path) {
                let ts = tex.resolution_vec2();
                let scale = (avail.x / ts.x).min(avail.y / ts.y).min(2.0).max(0.05);
                ui.vertical_centered(|ui| {
                    let r = ui.add(egui::Image::from_texture((tex.id(), ts * scale)).sense(egui::Sense::click()));
                    if r.double_clicked() {
                        let _ = open::that(&path);
                    }
                    r.on_hover_text("Double-click to open");
                });
            } else {
                ui.label("Cannot show a preview of this file.");
            }
        } else {
            ui.add_space(avail.y / 3.0);
            ui.vertical_centered(|ui| ui.label("Not downloaded yet.\nDouble-click it in the list to download and open it."));
        }
        ui.separator();
        ui.label(info);
        if self.exists(p) {
            ui.label(RichText::new(path.display().to_string()).small().weak());
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        let rows = self.visible();
        let order: Vec<String> = rows.iter().map(|p| p.name.clone()).collect();
        let mut clicked: Option<(String, egui::Modifiers)> = None;
        let mut double: Option<Photo> = None;
        let mut ctx_action: Option<(&'static str, Photo)> = None;
        let mut sort_click: Option<SortKey> = None;
        let idle = self.idle();
        let arrow = |k: SortKey, s: &App| if s.sort == k { if s.sort_rev { " v" } else { " ^" } } else { "" };
        let header = |t: &str, k: SortKey, s: &App| format!("{t}{}", arrow(k, s));
        let (hn, hs, ht) = (header("Name", SortKey::Name, self), header("Size", SortKey::Size, self), header("Status", SortKey::Status, self));
        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;

        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(160.0).at_least(80.0))
            .column(Column::initial(80.0).at_least(50.0))
            .column(Column::remainder().at_least(80.0))
            .header(row_h, |mut h| {
                for (title, key) in [(&hn, SortKey::Name), (&hs, SortKey::Size), (&ht, SortKey::Status)] {
                    h.col(|ui| {
                        if ui.add(egui::Button::new(RichText::new(title.as_str()).strong()).frame(false)).clicked() {
                            sort_click = Some(key);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(row_h, rows.len(), |mut row| {
                    let p = &rows[row.index()];
                    row.set_selected(self.selected.contains(&p.name));
                    let status = self.status_text(p);
                    // new photos stand out, downloaded ones are dimmed
                    let busy = self.row_state.contains_key(&p.name);
                    let damaged = self.problems.contains_key(&p.name);
                    let have = self.exists(p);
                    let txt = |s: String| {
                        let t = RichText::new(s);
                        if busy {
                            t.color(Color32::from_rgb(0x40, 0x90, 0xF0))
                        } else if damaged {
                            t.color(Color32::from_rgb(0xE8, 0x50, 0x50))
                        } else if have {
                            t.weak()
                        } else {
                            t.strong()
                        }
                    };
                    row.col(|ui| {
                        ui.label(txt(p.name.clone()));
                    });
                    row.col(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(txt(human(p.size as u64)));
                        });
                    });
                    row.col(|ui| {
                        ui.label(txt(status));
                    });
                    let resp = row.response();
                    if resp.double_clicked() {
                        double = Some(p.clone());
                    } else if resp.clicked() {
                        let now = resp.ctx.input(|i| i.modifiers);
                        let pm = self.press_mods;
                        let m = egui::Modifiers { shift: now.shift || pm.shift, ctrl: now.ctrl || pm.ctrl,
                                                  command: now.command || pm.command, mac_cmd: now.mac_cmd || pm.mac_cmd,
                                                  alt: now.alt || pm.alt };
                        clicked = Some((p.name.clone(), m));
                    }
                    if resp.secondary_clicked() && !self.selected.contains(&p.name) {
                        clicked = Some((p.name.clone(), egui::Modifiers::NONE));
                    }
                    let n_sel = self.selected.len().max(1);
                    let downloaded = self.exists(p);
                    resp.context_menu(|ui| {
                        if downloaded && n_sel == 1 {
                            if ui.button("Open").clicked() {
                                ctx_action = Some(("open", p.clone()));
                            }
                            if ui.button("Show in folder").clicked() {
                                ctx_action = Some(("reveal", p.clone()));
                            }
                            ui.separator();
                        }
                        if ui.add_enabled(idle, egui::Button::new(format!("Download {}", plural(n_sel, "photo")))).clicked() {
                            ctx_action = Some(("download", p.clone()));
                        }
                        if ui.add_enabled(idle, egui::Button::new(format!("Delete {} from camera…", plural(n_sel, "photo")))).clicked() {
                            ctx_action = Some(("delete", p.clone()));
                        }
                    });
                });
            });

        if let Some(k) = sort_click {
            self.sort_rev = if self.sort == k { !self.sort_rev } else { false };
            self.sort = k;
        }
        if let Some((name, m)) = clicked {
            if m.shift {
                if let (Some(a), Some(b)) = (
                    self.anchor.as_ref().and_then(|a| order.iter().position(|x| x == a)),
                    order.iter().position(|x| x == &name),
                ) {
                    let (lo, hi) = (a.min(b), a.max(b));
                    if !m.command {
                        self.selected.clear();
                    }
                    self.selected.extend(order[lo..=hi].iter().cloned());
                }
            } else if m.command {
                if !self.selected.remove(&name) {
                    self.selected.insert(name.clone());
                }
                self.anchor = Some(name);
            } else {
                self.selected = HashSet::from([name.clone()]);
                self.anchor = Some(name);
            }
        }
        if let Some(p) = double {
            self.selected = HashSet::from([p.name.clone()]);
            self.open_photo(&p);
        }
        if let Some((what, p)) = ctx_action {
            match what {
                "open" => self.open_photo(&p),
                "reveal" => reveal(&self.local(&p.name)),
                "download" => self.download_selected(),
                "delete" => self.delete_selected(),
                _ => {}
            }
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.memory(|m| m.focused().is_some()) {
            return; // typing in the folder field
        }
        let (all, del, enter, f5) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(Key::A),
                i.key_pressed(Key::Delete),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::F5),
            )
        });
        if all {
            self.select_where(|_, _| true);
        }
        if del {
            self.delete_selected();
        }
        if enter {
            self.download_selected();
        }
        if f5 {
            self.connect();
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::PointerButton { pressed: true, modifiers, .. } = e {
                    self.press_mods = *modifiers;
                }
            }
        });
        self.shortcuts(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && self.busy {
            if ask(APP_TITLE, "An operation is in progress. Stop it and quit?", MessageLevel::Warning) {
                self.cancel.store(true, Ordering::SeqCst);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("bottom").show(ui, |ui| self.bottom(ui));
        egui::Panel::right("preview")
            .resizable(true)
            .default_size(340.0)
            .min_size(180.0)
            .show(ui, |ui| self.preview_panel(ui));
        if self.webcam_on {
            egui::CentralPanel::default().show(ui, |ui| self.webcam_view(ui));
        } else {
            egui::CentralPanel::default().show(ui, |ui| self.table(ui));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_settings();
        let _ = self.tasks.send(Task::Quit);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

/// Starts the graphical interface.
pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_TITLE)
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([700.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(APP_TITLE, options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
