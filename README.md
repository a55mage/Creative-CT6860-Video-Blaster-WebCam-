# WebCam Go for modern systems

**Download the latest version:**
[Windows (x64)](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-windows-x64.zip) ·
[Linux (x64)](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-linux-x64.tar.gz) ·
[macOS](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-macos.tar.gz) ·
[all releases](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases)

*[Leggi in italiano](docs/README.it.md)*

Modern, open-source software for the **Creative Video Blaster WebCam Go**
(model **CT6860**, USB `1046:9967`) — a 1999 webcam that can also be detached and used
as a stand-alone camera with internal memory. Creative's drivers stopped at
Windows XP; this project brings the camera back on **Windows 10/11**, with Linux and
macOS support in the same code.

What it does:

- **Photos in the camera memory** — list, download (with integrity check and repair of
  the camera's non-standard JPEG files), delete, memory status.
- **Live webcam** — video at 640×480 (~13 fps), 352×288, 320×240 and 176×144, with
  snapshots.
- **Virtual camera for other apps (Windows 11)** — the camera shows up as
  "WebCam Go" in Teams, Zoom, browsers, OBS and the Windows Camera app.
- A **photo manager window** and a **command-line tool**.

Everything runs in user space on top of [libusb](https://libusb.info) and the
Microsoft-signed WinUSB driver: there is no kernel driver to sign or install.

> Not affiliated with or endorsed by Creative Technology. "Creative", "Video Blaster"
> and "WebCam Go" are trademarks of their respective owners.

## How it works

The original driver is long gone, so the USB protocol was reconstructed by studying it
and then verified on real hardware. The camera has a Winbond **W9968CF** USB bridge, an
OmniVision **OV7610** sensor and a Creative microcontroller that keeps the photos in a
small FAT-like filesystem. The full protocol description (in Italian) is in
[docs/protocollo.md](docs/protocollo.md).

## Download

Ready-made builds are attached to every
[release](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases):

| Package | Contents |
|---|---|
| [`wcgo-windows-x64.zip`](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-windows-x64.zip) | `wcgo-gui.exe` (window), `wcgo.exe` (command line), `wcgo-vcam-setup.exe` + `wcgo_vcam.dll` (virtual camera) |
| [`wcgo-linux-x64.tar.gz`](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-linux-x64.tar.gz) | `wcgo-gui`, `wcgo`, udev rule |
| [`wcgo-macos.tar.gz`](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-macos.tar.gz) | `wcgo-gui`, `wcgo` (Apple Silicon) |

The programs are not code-signed: Windows SmartScreen may warn on first start
(*More info → Run anyway*), and on macOS you may need to allow them in
*System Settings → Privacy & Security*.

## Setup

### Windows (once)

The camera has to use Microsoft's generic **WinUSB** driver, which ships with Windows:

1. Plug in the camera. If Windows reports "Unknown USB device (device descriptor request
   failed)", connect it through a USB 2.0 hub.
2. Open **Device Manager**, right-click `USB\VID_1046&PID_9967` → **Update driver**.
3. **Browse my computer** → **Let me pick from a list** → **Universal Serial Bus devices**
   → manufacturer **WinUsb Device**, model **WinUsb Device**.

To undo it, right-click the device → **Uninstall device**.

### Linux

To use the camera without root, install the udev rule:

```
sudo cp 60-creative-webcamgo.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

### macOS

Nothing to configure.

## Usage

### Photo manager (`wcgo-gui`)

- sortable list (name, size, status) with an *all / new / downloaded* filter;
- multi-selection (Ctrl/Shift+click, Ctrl+A, *Select* menu: new, downloaded, invert);
- *Download new*, *Download selected* (Enter), *Delete from camera…* (Del), right-click
  menu (open, show in folder, download, delete), double-click to open;
- optional *Delete from camera after a successful download* (only photos that passed the
  integrity check are deleted);
- preview of the selected photo, camera memory status;
- **Webcam** button: live video with resolution choice and **Snapshot**;
- *Camera → Install / Uninstall virtual camera…* (Windows 11).

Photos are saved as standard JPEG files (640×480). Deleting always asks for confirmation
and warns about photos that have not been downloaded yet. Formatting the camera memory is
deliberately not implemented.

### Command line (`wcgo`)

```
wcgo ls                       # list photos
wcgo getall -d Photos         # download every photo not yet in the folder
wcgo get 0004.jpg 0005.jpg    # download some photos
wcgo rm 0004.jpg              # delete from the camera (asks for confirmation)
wcgo status                   # memory: total / free / number of files
wcgo snap --size 640x480      # grab a webcam frame as PNG
wcgo info                     # USB and bridge registers (diagnostics)
```

### Virtual camera (Windows 11)

Install it from the window (*Camera → Install virtual camera…*) or from an
administrator prompt:

```
wcgo-vcam-setup install      # copies to C:\Program Files\wcgo, registers, creates the camera
wcgo-vcam-setup uninstall
wcgo-vcam-setup status
```

The camera is created for all users and survives restarts. `wcgo-gui.exe`,
`wcgo-vcam-setup.exe` and `wcgo_vcam.dll` must be in the same folder. While another app
uses the virtual camera the photo manager cannot access the camera, and vice versa.
Diagnostics go to `C:\ProgramData\wcgo\vcam.log`.

It is a Media Foundation custom media source exposed with `MFCreateVirtualCamera`; the
structure follows Microsoft's virtual camera model as shown by
[VCamSample](https://github.com/smourier/VCamSample).

## Building from source

Requirements: the [Rust toolchain](https://rustup.rs) and a C compiler for the bundled
libusb (MSVC Build Tools on Windows, gcc/clang elsewhere).

```
cd wcgo-rs
cargo build --release              # Windows: everything, virtual camera included
cargo build --release -p wcgo      # Linux / macOS: photo manager and command line
```

On Linux the window also needs the usual development packages, e.g. on Debian/Ubuntu:
`libudev-dev libgtk-3-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev`.

Releases are built by GitHub Actions ([.github/workflows](.github/workflows)) when a
tag like `v0.2.0` is pushed.

## Repository layout

| Path | What |
|---|---|
| `wcgo-rs/src/device.rs` | W9968CF bridge, I²C to the camera microcontroller, isochronous transfers |
| `wcgo-rs/src/camera.rs` | photo filesystem: list, download, integrity check, JPEG repair, delete |
| `wcgo-rs/src/video.rs` | webcam mode: sensor setup, frame buffers, JPEG/UYVY frames |
| `wcgo-rs/src/gui.rs`, `src/bin/` | photo manager window and command line |
| `wcgo-rs/vcam/` | Windows 11 virtual camera (media source DLL + setup tool) |
| `docs/protocollo.md` | USB protocol documentation (Italian) |
| `tools/re/` | small helpers used to study the original driver |
| `linux/` | udev rule |

## Status

| Feature | Windows 11 | Linux / macOS |
|---|---|---|
| Photos: list, download, delete | tested | same code, not yet tested |
| Live webcam in the app | tested | same code, not yet tested |
| Virtual camera for other apps | tested | — (on Linux the kernel `gspca_ov519` driver may serve as webcam) |

## License

[GPL-2.0-or-later](LICENSE). The sensor and bridge register sequences for webcam mode
follow the Linux kernel gspca driver (`w996Xcf.c`, `ov519.c`), which is GPL-2.0.
