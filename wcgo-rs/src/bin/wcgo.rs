//! wcgo — command-line photo manager for the Creative Video Blaster WebCam Go (CT6860).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use wcgo::{not_found_help, CamError, Camera, Device, Photo};

#[derive(Parser)]
#[command(name = "wcgo", version, about = "Manage the photos on a Creative Video Blaster WebCam Go (CT6860)",
          after_help = "Photos are saved as standard JPEG files. Only `rm` modifies the camera memory.")]
struct Cli {
    /// Verbose protocol log
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the photos on the camera
    Ls {
        /// Show raw directory entries in hex
        #[arg(long)]
        raw: bool,
    },
    /// Download the given photos
    Get {
        #[arg(required = true)]
        names: Vec<String>,
        #[command(flatten)]
        opts: DlOpts,
    },
    /// Download all photos (skipping the ones already in the folder)
    Getall {
        #[command(flatten)]
        opts: DlOpts,
    },
    /// Delete photos from the camera (asks for confirmation)
    Rm {
        #[arg(required = true)]
        names: Vec<String>,
        /// Do not ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Memory status
    Status,
    /// USB descriptors and W9968CF bridge registers (diagnostics)
    Info,
    /// Webcam mode: grab frames from the live video and save them as PNG
    Snap {
        /// Output file (PNG); with --count N a number is appended
        #[arg(short, long, default_value = "snap.png")]
        output: PathBuf,
        /// Frame size, e.g. 176x144 or 160x120
        #[arg(long, default_value = "176x144")]
        size: String,
        /// Number of frames to save
        #[arg(long, default_value_t = 1)]
        count: usize,
        /// Frames to skip first (the sensor needs a moment to adjust exposure)
        #[arg(long, default_value_t = 15)]
        skip: usize,
    },
}

#[derive(clap::Args)]
struct DlOpts {
    /// Destination folder
    #[arg(short, long, default_value = ".")]
    dir: PathBuf,
    /// Also keep the original camera file (.orig)
    #[arg(long)]
    raw: bool,
    /// Download again photos that already exist in the folder
    #[arg(long)]
    overwrite: bool,
}

fn kb(n: u64) -> String {
    format!("{} KB", n / 1024)
}

fn pick(cam: &Camera, names: &[String]) -> Result<Vec<Photo>, CamError> {
    let photos = cam.list_photos()?;
    let missing: Vec<&String> = names.iter().filter(|n| !photos.iter().any(|p| &p.name == *n)).collect();
    if !missing.is_empty() {
        return Err(CamError::Protocol(format!(
            "not found: {}",
            missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
        )));
    }
    Ok(names.iter().map(|n| photos.iter().find(|p| &p.name == n).unwrap().clone()).collect())
}

fn download(cam: &mut Camera, photos: &[Photo], o: &DlOpts) -> Result<u8, CamError> {
    let mut bad = Vec::new();
    for p in photos {
        if !o.overwrite && o.dir.join(&p.name).exists() {
            println!("  {}: already present, skipped", p.name);
            continue;
        }
        let name = p.name.clone();
        let mut prog = |done: usize, total: usize| {
            print!("\r  {name}: {:3}%", done * 100 / total.max(1));
            let _ = std::io::stdout().flush();
            true
        };
        let r = cam.download(p, &o.dir, &mut prog, o.raw)?;
        match &r.problem {
            None => println!("\r  {}: ok   ", p.name),
            Some(e) => {
                println!("\r  {}: WARNING, {e}", p.name);
                bad.push(p.name.clone());
            }
        }
    }
    if !bad.is_empty() {
        println!("Saved but probably damaged: {}", bad.join(", "));
        return Ok(1);
    }
    println!("Done. Photos in {}", std::path::absolute(&o.dir).unwrap_or(o.dir.clone()).display());
    Ok(0)
}

fn run(cli: Cli) -> Result<u8, CamError> {
    if let Cmd::Info = cli.cmd {
        let dev = Device::open()?;
        let (bus, addr, speed) = dev.location();
        println!("Device 1046:9967  bus {bus} address {addr}  speed {speed}");
        println!("Isochronous IN endpoint: 0x{:02X}", dev.iso_ep);
        let alts: Vec<String> = dev.alt_maxpkt.iter().map(|(a, s)| format!("{a}:{s}")).collect();
        println!("Alternate setting -> bytes/packet: {}", alts.join(", "));
        println!("W9968CF registers (0x00-0x3F):");
        for row in (0..0x40u16).step_by(8) {
            let vals: Vec<String> = (row..row + 8)
                .map(|r| dev.reg_r(r).map(|v| format!("{v:04X}")).unwrap_or("----".into()))
                .collect();
            println!("  {row:02X}: {}", vals.join(" "));
        }
        return Ok(0);
    }
    if let Cmd::Snap { output, size, count, skip } = &cli.cmd {
        return snap(output, size, *count, *skip);
    }
    let mut cam = Camera::open()?;
    match cli.cmd {
        Cmd::Ls { raw } => {
            let entries: Vec<_> = cam.list_raw()?.into_iter().filter(|e| e.name != "." && e.name != "..").collect();
            println!("{} photos on the camera", entries.len());
            for e in entries {
                println!("  {:<16} {:>9} B", e.name, e.size);
                if raw {
                    let hex: Vec<String> = e.raw.iter().map(|b| format!("{b:02x}")).collect();
                    println!("    {}", hex.join(" "));
                }
            }
            Ok(0)
        }
        Cmd::Status => {
            let m = cam.memory_info()?;
            println!("Memory: {} total, {} free, {} files", kb(m.total), kb(m.free), m.files);
            let raw: Vec<String> = m.words.iter().map(|w| format!("{w:04X}")).collect();
            println!("Raw reply: {}", raw.join(" "));
            Ok(0)
        }
        Cmd::Get { names, opts } => {
            let photos = pick(&cam, &names)?;
            download(&mut cam, &photos, &opts)
        }
        Cmd::Getall { opts } => {
            let photos = cam.list_photos()?;
            println!("{} photos on the camera", photos.len());
            download(&mut cam, &photos, &opts)
        }
        Cmd::Rm { names, yes } => {
            let photos = pick(&cam, &names)?;
            if !yes {
                print!("Delete {} photo(s) from the camera? This cannot be undone. [y/N] ", photos.len());
                let _ = std::io::stdout().flush();
                let mut ans = String::new();
                let _ = std::io::stdin().read_line(&mut ans);
                if !matches!(ans.trim().to_lowercase().as_str(), "y" | "yes") {
                    println!("Cancelled.");
                    return Ok(1);
                }
            }
            let kept = cam.delete(&photos)?;
            println!("Deleted {} photo(s).", photos.len() - kept.len());
            if !kept.is_empty() {
                let k: Vec<&str> = kept.iter().map(|p| p.name.as_str()).collect();
                println!("Still present: {}", k.join(", "));
                return Ok(1);
            }
            Ok(0)
        }
        Cmd::Info | Cmd::Snap { .. } => unreachable!(),
    }
}

fn snap(output: &std::path::Path, size: &str, count: usize, skip: usize) -> Result<u8, CamError> {
    let (w, h) = size
        .split_once('x')
        .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
        .ok_or_else(|| CamError::Protocol(format!("invalid size '{size}'")))?;
    let mut cam = wcgo::video::Webcam::open()?;
    println!("Sensor: {:?}", cam.sensor);
    cam.start(w, h)?;
    let t0 = std::time::Instant::now();
    let (mut seen, mut saved) = (0usize, 0usize);
    let mut err = None;
    cam.stream(std::time::Duration::from_secs(5), |f| {
        seen += 1;
        if seen <= skip {
            return true;
        }
        let path = if count == 1 {
            output.to_path_buf()
        } else {
            let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or("snap");
            output.with_file_name(format!("{stem}_{saved:03}.png"))
        };
        if std::env::var("WCGO_RAW").is_ok() {
            let ext = if f.format == wcgo::video::Format::Jpeg { "jpg" } else { "uyvy" };
            let _ = std::fs::write(path.with_extension(ext), &f.data);
        }
        let Some(rgb) = f.to_rgb() else {
            log::warn!("corrupt frame skipped");
            return true;
        };
        match image::RgbImage::from_raw(f.width, f.height, rgb).map(|img| img.save(&path)) {
            Some(Ok(())) => println!("  saved {}", path.display()),
            Some(Err(e)) => err = Some(format!("cannot save {}: {e}", path.display())),
            None => err = Some("bad frame size".into()),
        }
        saved += 1;
        saved < count && err.is_none()
    })?;
    if let Some(e) = err {
        return Err(CamError::Protocol(e));
    }
    let secs = t0.elapsed().as_secs_f32();
    println!("{seen} frames in {secs:.1} s ({:.1} fps)", seen as f32 / secs);
    Ok(0)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    env_logger::Builder::new()
        .filter_level(if cli.verbose { log::LevelFilter::Debug } else { log::LevelFilter::Warn })
        .parse_env("WCGO_LOG")
        .format_timestamp(None)
        .init();
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(CamError::NotFound(e)) => {
            eprintln!("Error: {e}.\n{}", not_found_help());
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("\nError: {e}");
            ExitCode::from(1)
        }
    }
}
