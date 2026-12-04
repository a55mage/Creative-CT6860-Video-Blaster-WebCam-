# wcgo (Rust)

Native version of the WebCam Go photo manager: two self-contained executables, no
Python or DLLs needed (libusb is compiled in).

| Program | What it is |
|---|---|
| `wcgo-gui` | window: list, multi-select, sort, filter, preview, download, delete |
| `wcgo` | command line: `ls`, `get`, `getall`, `rm`, `status`, `info` |

The camera setup is the same as for the Python version (WinUSB driver on Windows,
udev rule on Linux): see the main [README](../README.md).

## Build

Requires the Rust toolchain and a C compiler (MSVC Build Tools on Windows, `gcc`/`clang`
elsewhere) for the bundled libusb.

```
cargo build --release
```

The executables end up in `target/release/`.

On Linux the GUI also needs the usual X11/Wayland development packages
(`libxkbcommon-dev`, `libwayland-dev`, `libgl1-mesa-dev` or equivalent).

## Layout

- `src/device.rs` — W9968CF bridge, I2C to the camera microcontroller, isochronous reads
- `src/camera.rs` — directory, download with integrity check, JPEG fix-up, delete
- `src/gui.rs` — egui interface (camera access runs on a worker thread)
- `src/bin/` — the two executables
