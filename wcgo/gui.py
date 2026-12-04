"""Graphical interface (tkinter) to manage the photos on the WebCam Go."""
from __future__ import annotations

import json
import logging
import os
import queue
import subprocess
import sys
import threading
import tkinter as tk
from pathlib import Path
from tkinter import filedialog, messagebox, ttk

import usb1

from . import __version__
from .camera import Camera, CamError, CamNotFound, Photo, not_found_help

try:  # optional: photo preview
    from PIL import Image, ImageTk
except ImportError:  # pragma: no cover
    Image = ImageTk = None

CONFIG = Path.home() / ".wcgo.json"
APP_TITLE = "WebCam Go Photo Manager"
PREVIEW_SIZE = (320, 240)


# --------------------------------------------------------------------------- #
#  Helpers
# --------------------------------------------------------------------------- #
def default_folder() -> str:
    for name in ("Pictures", "Immagini"):
        pics = Path.home() / name
        if pics.is_dir():
            return str(pics / "WebCam Go")
    return str(Path.home() / "WebCam Go")


def load_config() -> dict:
    try:
        return json.loads(CONFIG.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def save_config(cfg: dict):
    try:
        CONFIG.write_text(json.dumps(cfg, indent=2), encoding="utf-8")
    except OSError:
        pass


def open_path(path: str):
    if sys.platform.startswith("win"):
        os.startfile(path)  # noqa: S606
    elif sys.platform == "darwin":
        subprocess.Popen(["open", path])
    else:
        subprocess.Popen(["xdg-open", path])


def reveal(path: str):
    """Show a file in the system file manager."""
    if sys.platform.startswith("win"):
        subprocess.Popen(["explorer", "/select,", os.path.normpath(path)])
    elif sys.platform == "darwin":
        subprocess.Popen(["open", "-R", path])
    else:
        subprocess.Popen(["xdg-open", os.path.dirname(path)])


def human(n: int) -> str:
    if n >= 1024 * 1024:
        return f"{n / 1024 / 1024:.1f} MB"
    return f"{n / 1024:.0f} KB"


def plural(n: int, word: str) -> str:
    return f"{n} {word}" + ("" if n == 1 else "s")


class Cancelled(Exception):
    pass


# --------------------------------------------------------------------------- #
#  Worker thread: the only owner of the camera
# --------------------------------------------------------------------------- #
class Worker(threading.Thread):
    def __init__(self, events: queue.Queue):
        super().__init__(daemon=True)
        self.tasks: queue.Queue = queue.Queue()
        self.events = events
        self.cancel = threading.Event()
        self.cam = Camera()

    def run(self):
        while True:
            task = self.tasks.get()
            if task is None:
                break
            kind, *args = task
            try:
                getattr(self, "_" + kind)(*args)
            except CamNotFound as e:
                self.cam.close()
                self.events.put(("error", str(e), True))
            except (CamError, usb1.USBError, OSError) as e:
                self.cam.close()
                self.events.put(("error", str(e), False))
        self.cam.close()

    def _ensure_open(self):
        if not self.cam.is_open:
            self.cam.open()

    def _list(self):
        self.events.put(("status", "Reading the photo list…"))
        try:
            mem = self.cam.memory_info()
        except (CamError, usb1.USBError):
            mem = None
        self.events.put(("listed", self.cam.list_photos(), mem))

    def _connect(self):
        self.cam.close()
        self.events.put(("status", "Connecting to the camera…"))
        self.cam.open()
        self._list()

    def _download(self, photos: list[Photo], dest: str, delete_after: bool):
        self._ensure_open()
        self.cancel.clear()
        total = sum(p.size for p in photos) or 1
        done_before = 0
        ok_photos, bad = [], []
        for i, p in enumerate(photos):
            if self.cancel.is_set():
                break

            def prog(done, size, p=p, i=i, base=done_before):
                if self.cancel.is_set():
                    raise Cancelled
                self.events.put(("progress", f"Downloading {p.name} ({i + 1} of {len(photos)})",
                                 (base + done) / total, p.name))

            try:
                r = self.cam.download(p, dest, prog)
            except Cancelled:
                break
            done_before += p.size
            (ok_photos if r.ok else bad).append(p)
            self.events.put(("file_done", p.name, r.ok, r.problem))
        cancelled = self.cancel.is_set()
        deleted, kept = [], []
        if delete_after and ok_photos and not cancelled:
            self.events.put(("progress", "Deleting downloaded photos from the camera…", 1.0, None))
            kept = self.cam.delete(ok_photos)
            deleted = [p for p in ok_photos if p not in kept]
        self.events.put(("download_finished", len(ok_photos), [p.name for p in bad], cancelled,
                         len(deleted), [p.name for p in kept]))
        if deleted:
            self._list()

    def _delete(self, photos: list[Photo]):
        self._ensure_open()
        self.events.put(("progress", f"Deleting {plural(len(photos), 'photo')} from the camera…",
                         None, None))
        kept = self.cam.delete(photos)
        self.events.put(("delete_finished", len(photos) - len(kept), [p.name for p in kept]))
        self._list()


# --------------------------------------------------------------------------- #
#  Main window
# --------------------------------------------------------------------------- #
class App(ttk.Frame):
    COLS = ("name", "size", "status")

    def __init__(self, root: tk.Tk):
        super().__init__(root, padding=(8, 4, 8, 4))
        self.root = root
        self.cfg = load_config()
        self.photos: dict[str, Photo] = {}
        self.memory: dict | None = None
        self.problems: dict[str, str] = {}
        self.busy = False
        self.connected = False
        self.sort_key, self.sort_rev = "name", False
        self.preview_img = None
        self.events: queue.Queue = queue.Queue()
        self.worker = Worker(self.events)
        self.worker.start()

        root.title(APP_TITLE)
        # con la scalatura DPI attiva le misure in pixel vanno adattate allo schermo
        self.scale = max(1.0, root.winfo_fpixels("1i") / 96)
        sc = self.scale
        root.geometry(self.cfg.get("geometry", f"{int(900 * sc)}x{int(560 * sc)}"))
        root.minsize(int(700 * sc), int(420 * sc))
        style = ttk.Style(root)
        style.configure("Treeview", rowheight=int(20 * sc))
        self.grid(sticky="nsew")
        root.columnconfigure(0, weight=1)
        root.rowconfigure(0, weight=1)
        self._build_menu()
        self._build()
        root.protocol("WM_DELETE_WINDOW", self.on_close)
        self.after(100, self.poll)
        self.connect()

    # -- layout -------------------------------------------------------------
    def _build_menu(self):
        m = tk.Menu(self.root)
        self.root.config(menu=m)
        acc = "Cmd" if sys.platform == "darwin" else "Ctrl"

        f = tk.Menu(m, tearoff=False)
        f.add_command(label="Choose download folder…", command=self.browse)
        f.add_command(label="Open download folder", command=self.open_folder)
        f.add_separator()
        f.add_command(label="Exit", command=self.on_close)
        m.add_cascade(label="File", menu=f)

        s = tk.Menu(m, tearoff=False)
        s.add_command(label="Select all", accelerator=f"{acc}+A", command=self.select_all)
        s.add_command(label="Select none", command=lambda: self.select(lambda p: False))
        s.add_command(label="Select new", command=lambda: self.select(lambda p: not self.exists(p)))
        s.add_command(label="Select downloaded", command=lambda: self.select(self.exists))
        s.add_command(label="Invert selection", command=self.invert_selection)
        m.add_cascade(label="Select", menu=s)

        c = tk.Menu(m, tearoff=False)
        c.add_command(label="Refresh", accelerator="F5", command=self.connect)
        c.add_separator()
        c.add_command(label="Download selected", accelerator="Enter", command=self.download_selected)
        c.add_command(label="Download all new", command=self.download_new)
        c.add_separator()
        c.add_command(label="Delete selected from camera…", accelerator="Del",
                      command=self.delete_selected)
        c.add_command(label="Delete downloaded photos from camera…", command=self.delete_downloaded)
        self.camera_menu = c
        m.add_cascade(label="Camera", menu=c)

        h = tk.Menu(m, tearoff=False)
        h.add_command(label="Connection help", command=lambda: messagebox.showinfo(
            APP_TITLE, not_found_help("en")))
        h.add_command(label="About", command=self.about)
        m.add_cascade(label="Help", menu=h)

    def _build(self):
        self.columnconfigure(0, weight=1)
        self.rowconfigure(1, weight=1)

        # toolbar
        bar = ttk.Frame(self)
        bar.grid(row=0, column=0, sticky="ew", pady=(0, 6))
        self.btn_refresh = ttk.Button(bar, text="⟳ Refresh", command=self.connect)
        self.btn_new = ttk.Button(bar, text="Download new", command=self.download_new)
        self.btn_sel = ttk.Button(bar, text="Download selected", command=self.download_selected)
        self.btn_del = ttk.Button(bar, text="Delete from camera…", command=self.delete_selected)
        self.btn_cancel = ttk.Button(bar, text="Cancel", command=self.worker.cancel.set)
        for i, b in enumerate((self.btn_refresh, self.btn_new, self.btn_sel, self.btn_del, self.btn_cancel)):
            b.grid(row=0, column=i, padx=(0 if i == 0 else 6, 0))
        ttk.Label(bar, text="Filter:").grid(row=0, column=10, padx=(18, 4))
        self.filter = tk.StringVar(value="all")
        flt = ttk.Combobox(bar, textvariable=self.filter, state="readonly", width=12,
                           values=("all", "new", "downloaded"))
        flt.grid(row=0, column=11)
        flt.bind("<<ComboboxSelected>>", lambda e: self.populate())
        bar.columnconfigure(9, weight=1)

        # list + preview
        body = ttk.PanedWindow(self, orient="horizontal")
        body.grid(row=1, column=0, sticky="nsew")

        left = ttk.Frame(body)
        left.columnconfigure(0, weight=1)
        left.rowconfigure(0, weight=1)
        self.tree = ttk.Treeview(left, columns=self.COLS, show="headings", selectmode="extended")
        for col, title, width, anchor in (("name", "Name", 180, "w"), ("size", "Size", 90, "e"),
                                          ("status", "Status", 220, "w")):
            self.tree.heading(col, text=title, command=lambda c=col: self.sort_by(c))
            self.tree.column(col, width=int(width * self.scale), anchor=anchor, stretch=(col == "status"))
        self.tree.grid(row=0, column=0, sticky="nsew")
        sb = ttk.Scrollbar(left, orient="vertical", command=self.tree.yview)
        sb.grid(row=0, column=1, sticky="ns")
        self.tree.configure(yscrollcommand=sb.set)
        self.tree.tag_configure("have", foreground="#6b6b6b")
        self.tree.tag_configure("bad", foreground="#c00000")
        self.tree.tag_configure("busy", foreground="#0050a0")
        self.tree.bind("<<TreeviewSelect>>", lambda e: self.on_select())
        self.tree.bind("<Double-1>", lambda e: self.open_selected())
        self.tree.bind("<Return>", lambda e: self.download_selected())
        self.tree.bind("<Delete>", lambda e: self.delete_selected())
        self.tree.bind("<Button-3>", self.context_menu)
        if sys.platform == "darwin":
            self.tree.bind("<Button-2>", self.context_menu)
        self.root.bind_all("<Control-a>", lambda e: self.select_all())
        self.root.bind_all("<Command-a>" if sys.platform == "darwin" else "<Control-A>",
                           lambda e: self.select_all())
        self.root.bind_all("<F5>", lambda e: self.connect())
        body.add(left, weight=3)

        right = ttk.Frame(body, padding=(10, 0, 0, 0))
        right.columnconfigure(0, weight=1)
        self.preview = ttk.Label(right, anchor="center", justify="center",
                                 text="Select a photo", relief="groove")
        self.preview.grid(row=0, column=0, sticky="nsew", ipadx=4, ipady=4)
        right.rowconfigure(0, weight=1)
        self.info = tk.StringVar()
        info = ttk.Label(right, textvariable=self.info, justify="left")
        info.grid(row=1, column=0, sticky="ew", pady=(6, 0))
        right.bind("<Configure>", lambda e: info.configure(wraplength=max(100, e.width - 20)))
        body.add(right, weight=2)
        # ridisegna l'anteprima quando il pannello cambia dimensione (con un piccolo ritardo)
        self._resize_job = None

        def on_resize(_e):
            if self._resize_job:
                self.after_cancel(self._resize_job)
            self._resize_job = self.after(150, self.on_select)
        self.preview.bind("<Configure>", on_resize)
        # divisione iniziale: 60% elenco, 40% anteprima
        def split():
            w = body.winfo_width()
            if w < 200:  # finestra non ancora disegnata
                self.after(50, split)
            else:
                body.sashpos(0, int(w * 0.6))
        self.after(50, split)

        # destination
        dest = ttk.Frame(self)
        dest.grid(row=2, column=0, sticky="ew", pady=(8, 0))
        dest.columnconfigure(1, weight=1)
        ttk.Label(dest, text="Download to:").grid(row=0, column=0, padx=(0, 6))
        self.folder = tk.StringVar(value=self.cfg.get("folder") or default_folder())
        self.folder.trace_add("write", lambda *_: self.after_idle(self.populate))
        ttk.Entry(dest, textvariable=self.folder).grid(row=0, column=1, sticky="ew")
        ttk.Button(dest, text="Browse…", command=self.browse).grid(row=0, column=2, padx=(6, 0))
        ttk.Button(dest, text="Open", command=self.open_folder).grid(row=0, column=3, padx=(6, 0))
        self.delete_after = tk.BooleanVar(value=bool(self.cfg.get("delete_after", False)))
        ttk.Checkbutton(dest, text="Delete from camera after a successful download",
                        variable=self.delete_after,
                        command=self.save_settings).grid(row=1, column=1, sticky="w", pady=(4, 0))

        # progress + status bar
        self.bar = ttk.Progressbar(self, mode="determinate", maximum=1.0)
        self.bar.grid(row=3, column=0, sticky="ew", pady=(8, 2))
        self.status = tk.StringVar()
        ttk.Label(self, textvariable=self.status, anchor="w").grid(row=4, column=0, sticky="ew")
        self.update_controls()

    # -- state --------------------------------------------------------------
    def exists(self, p: Photo) -> bool:
        return os.path.exists(os.path.join(self.folder.get(), p.name))

    def local_path(self, name: str) -> str:
        return os.path.join(self.folder.get(), name)

    def selected(self) -> list[Photo]:
        return [self.photos[i] for i in self.tree.selection() if i in self.photos]

    def status_text(self, p: Photo) -> str:
        if p.name in self.problems:
            return f"damaged: {self.problems[p.name]}"
        return "downloaded" if self.exists(p) else "new"

    def update_controls(self):
        idle = self.connected and not self.busy
        sel = bool(self.tree.selection())
        for b, cond in ((self.btn_new, idle), (self.btn_sel, idle and sel),
                        (self.btn_del, idle and sel), (self.btn_refresh, not self.busy),
                        (self.btn_cancel, self.busy and self.connected)):
            b.state(["!disabled"] if cond else ["disabled"])
        for label in ("Download selected", "Download all new", "Delete selected from camera…",
                      "Delete downloaded photos from camera…"):
            self.camera_menu.entryconfigure(label, state="normal" if idle else "disabled")
        self.update_summary()

    def update_summary(self):
        if self.busy:
            return
        if not self.connected:
            self.status.set("Camera not connected — press Refresh (F5) after connecting it.")
            return
        photos = list(self.photos.values())
        new = sum(1 for p in photos if not self.exists(p))
        sel = self.selected()
        text = (f"{plural(len(photos), 'photo')} on the camera ({human(sum(p.size for p in photos))})"
                f" · {new} new")
        if self.memory and self.memory["total"]:
            text += f" · memory: {human(self.memory['free'])} free of {human(self.memory['total'])}"
        if sel:
            text += f" · {len(sel)} selected ({human(sum(p.size for p in sel))})"
        self.status.set(text)

    def populate(self):
        keep = set(self.tree.selection())
        self.tree.delete(*self.tree.get_children())
        f = self.filter.get()
        photos = list(self.photos.values())
        key = {"name": lambda p: p.name, "size": lambda p: p.size,
               "status": lambda p: (self.status_text(p), p.name)}[self.sort_key]
        photos.sort(key=key, reverse=self.sort_rev)
        for p in photos:
            have = self.exists(p)
            if (f == "new" and have) or (f == "downloaded" and not have):
                continue
            tag = "bad" if p.name in self.problems else ("have" if have else "")
            self.tree.insert("", "end", iid=p.name, values=(p.name, human(p.size), self.status_text(p)),
                             tags=(tag,))
        sel = [i for i in keep if self.tree.exists(i)]
        if sel:
            self.tree.selection_set(sel)
        for col, title in (("name", "Name"), ("size", "Size"), ("status", "Status")):
            arrow = (" ▼" if self.sort_rev else " ▲") if col == self.sort_key else ""
            self.tree.heading(col, text=title + arrow)
        self.on_select()

    def set_row(self, name: str, status: str, tag: str = ""):
        if self.tree.exists(name):
            self.tree.item(name, values=(name, self.tree.set(name, "size"), status), tags=(tag,))

    # -- selection ----------------------------------------------------------
    def select(self, pred):
        self.tree.selection_set([i for i in self.tree.get_children() if pred(self.photos[i])])

    def select_all(self):
        self.tree.selection_set(self.tree.get_children())
        return "break"

    def invert_selection(self):
        cur = set(self.tree.selection())
        self.tree.selection_set([i for i in self.tree.get_children() if i not in cur])

    def sort_by(self, col):
        self.sort_rev = not self.sort_rev if self.sort_key == col else False
        self.sort_key = col
        self.populate()

    def on_select(self):
        self.update_controls()
        sel = self.selected()
        if len(sel) != 1:
            self.preview.configure(image="", text=f"{len(sel)} photos selected" if sel else "Select a photo")
            self.preview_img = None
            self.info.set("")
            return
        p = sel[0]
        path = self.local_path(p.name)
        self.info.set(f"{p.name}\n{human(p.size)} · {self.status_text(p)}"
                      + (f"\n{path}" if self.exists(p) else ""))
        if not self.exists(p):
            self.preview.configure(image="", text="Not downloaded yet.\nDouble-click to download and open it.")
            self.preview_img = None
        elif Image is None:
            self.preview.configure(image="", text="Preview needs Pillow:\npip install pillow\n\n"
                                                  "Double-click to open the photo.")
        else:
            try:
                im = Image.open(path)
                # adatta l'anteprima allo spazio disponibile nel pannello
                w = max(120, self.preview.winfo_width() - 16)
                h = max(90, self.preview.winfo_height() - 16)
                im.thumbnail((min(w, int(PREVIEW_SIZE[0] * self.scale * 2)), h))
                self.preview_img = ImageTk.PhotoImage(im)
                self.preview.configure(image=self.preview_img, text="")
            except (OSError, ValueError) as e:
                self.preview.configure(image="", text=f"Cannot show preview:\n{e}")

    def context_menu(self, event):
        row = self.tree.identify_row(event.y)
        if row and row not in self.tree.selection():
            self.tree.selection_set(row)
        sel = self.selected()
        if not sel:
            return
        idle = self.connected and not self.busy
        st = "normal" if idle else "disabled"
        m = tk.Menu(self.root, tearoff=False)
        if len(sel) == 1 and self.exists(sel[0]):
            m.add_command(label="Open", command=self.open_selected)
            m.add_command(label="Show in folder", command=lambda: reveal(self.local_path(sel[0].name)))
            m.add_separator()
        m.add_command(label=f"Download {plural(len(sel), 'photo')}", state=st,
                      command=self.download_selected)
        m.add_command(label=f"Delete {plural(len(sel), 'photo')} from camera…", state=st,
                      command=self.delete_selected)
        m.tk_popup(event.x_root, event.y_root)

    # -- actions ------------------------------------------------------------
    def save_settings(self):
        self.cfg["folder"] = self.folder.get().strip()
        self.cfg["delete_after"] = bool(self.delete_after.get())
        save_config(self.cfg)

    def connect(self):
        if self.busy:
            return
        self.connected = False
        self.set_busy(True, "Connecting to the camera…")
        self.worker.tasks.put(("connect",))

    def set_busy(self, busy: bool, text: str | None = None):
        self.busy = busy
        if busy:
            self.bar.configure(value=0)
            if text:
                self.status.set(text)
        self.update_controls()

    def browse(self):
        d = filedialog.askdirectory(initialdir=self.folder.get(), mustexist=False)
        if d:
            self.folder.set(d)
            self.save_settings()

    def open_folder(self):
        os.makedirs(self.folder.get(), exist_ok=True)
        open_path(self.folder.get())

    def start_download(self, photos: list[Photo], open_after: str | None = None):
        if not photos:
            messagebox.showinfo(APP_TITLE, "There is nothing to download.")
            return
        dest = self.folder.get().strip()
        if not dest:
            messagebox.showwarning(APP_TITLE, "Choose a download folder first.")
            return
        delete_after = bool(self.delete_after.get()) and open_after is None
        if delete_after and not messagebox.askyesno(
                APP_TITLE, f"After downloading, {plural(len(photos), 'photo')} will be deleted from "
                           "the camera (only the ones that download correctly).\n\nContinue?"):
            return
        self.save_settings()
        self.open_after = open_after
        for p in photos:
            self.problems.pop(p.name, None)
            self.set_row(p.name, "waiting…", "busy")
        self.set_busy(True, f"Downloading {plural(len(photos), 'photo')}…")
        self.worker.tasks.put(("download", photos, dest, delete_after))

    def download_new(self):
        self.start_download([p for p in self.photos.values() if not self.exists(p)])

    def download_selected(self):
        if self.connected and not self.busy:
            self.start_download(self.selected())

    def open_selected(self):
        sel = self.selected()
        if len(sel) != 1:
            return
        p = sel[0]
        if self.exists(p):
            open_path(self.local_path(p.name))
        elif self.connected and not self.busy:
            self.start_download([p], open_after=p.name)

    def confirm_delete(self, photos: list[Photo]) -> bool:
        missing = [p for p in photos if not self.exists(p)]
        msg = (f"Delete {plural(len(photos), 'photo')} from the camera's memory?\n\n"
               "This cannot be undone.")
        if missing:
            names = ", ".join(p.name for p in missing[:5]) + ("…" if len(missing) > 5 else "")
            msg += (f"\n\nWARNING: {plural(len(missing), 'photo')} "
                    f"{'has' if len(missing) == 1 else 'have'} NOT been downloaded to "
                    f"the current folder and will be lost: {names}")
        return messagebox.askyesno(APP_TITLE, msg, icon="warning",
                                   default="no" if missing else "yes")

    def delete(self, photos: list[Photo]):
        if not photos or not self.connected or self.busy:
            return
        if not self.confirm_delete(photos):
            return
        for p in photos:
            self.set_row(p.name, "deleting…", "busy")
        self.set_busy(True, f"Deleting {plural(len(photos), 'photo')}…")
        self.worker.tasks.put(("delete", photos))

    def delete_selected(self):
        self.delete(self.selected())

    def delete_downloaded(self):
        photos = [p for p in self.photos.values() if self.exists(p) and p.name not in self.problems]
        if not photos:
            messagebox.showinfo(APP_TITLE, "No photo on the camera has been downloaded to the "
                                           "current folder yet.")
            return
        self.delete(photos)

    def about(self):
        messagebox.showinfo(APP_TITLE, f"{APP_TITLE} {__version__}\n\n"
                            "Creative Video Blaster WebCam Go (CT6860, USB 1046:9967)\n"
                            "User-space driver based on libusb.")

    def on_close(self):
        if self.busy and not messagebox.askyesno(
                APP_TITLE, "An operation is in progress. Stop it and quit?"):
            return
        self.cfg["geometry"] = self.root.geometry()
        self.save_settings()
        self.worker.cancel.set()
        self.worker.tasks.put(None)
        self.worker.join(timeout=5)
        self.root.destroy()

    # -- events from the worker --------------------------------------------
    def poll(self):
        try:
            while True:
                self.handle(self.events.get_nowait())
        except queue.Empty:
            pass
        self.after(100, self.poll)

    def handle(self, ev):
        kind, *a = ev
        if kind == "status":
            self.status.set(a[0])
        elif kind == "listed":
            self.photos = {p.name: p for p in a[0]}
            self.memory = a[1]
            self.problems = {k: v for k, v in self.problems.items() if k in self.photos}
            self.connected = True
            if self.busy and self.worker.tasks.empty():
                self.busy = False
            self.populate()
        elif kind == "progress":
            text, frac, name = a
            self.status.set(text)
            if frac is None:
                self.bar.configure(mode="indeterminate")
                self.bar.start(15)
            else:
                self.bar.stop()
                self.bar.configure(mode="determinate", value=frac)
            if name:
                self.set_row(name, "downloading…", "busy")
                self.tree.see(name)
        elif kind == "file_done":
            name, ok, problem = a
            if not ok:
                self.problems[name] = problem
            self.set_row(name, "downloaded" if ok else f"damaged: {problem}", "have" if ok else "bad")
        elif kind == "download_finished":
            ok, bad, cancelled, deleted, kept = a
            self.bar.stop()
            self.bar.configure(mode="determinate", value=0 if cancelled else 1.0)
            self.busy = False
            self.populate()
            parts = [f"{plural(ok, 'photo')} downloaded"]
            if deleted:
                parts.append(f"{deleted} deleted from the camera")
            if cancelled:
                parts.append("cancelled")
            self.update_controls()
            self.status.set(" · ".join(parts))
            if bad:
                messagebox.showwarning(APP_TITLE, "These photos were saved but look damaged "
                                       f"(they were not deleted from the camera):\n{', '.join(bad)}")
            if kept:
                messagebox.showwarning(APP_TITLE, "These photos could not be deleted from the "
                                       f"camera:\n{', '.join(kept)}")
            target = getattr(self, "open_after", None)
            self.open_after = None
            if target and ok and os.path.exists(self.local_path(target)):
                open_path(self.local_path(target))
        elif kind == "delete_finished":
            deleted, kept = a
            self.bar.stop()
            self.bar.configure(mode="determinate", value=1.0)
            self.busy = False
            self.update_controls()
            self.status.set(f"{plural(deleted, 'photo')} deleted from the camera")
            if kept:
                messagebox.showwarning(APP_TITLE, "These photos are still on the camera "
                                       f"(deletion failed):\n{', '.join(kept)}")
        elif kind == "error":
            text, not_found = a
            self.bar.stop()
            self.bar.configure(mode="determinate", value=0)
            self.busy = False
            self.connected = False
            self.photos = {}
            self.populate()
            self.update_controls()
            detail = f"{text}.\n\n{not_found_help('en')}" if not_found else \
                f"{text}.\n\nDisconnect and reconnect the camera, then press Refresh."
            messagebox.showerror(APP_TITLE, detail)


def main():
    logging.basicConfig(level=logging.WARNING)
    if sys.platform.startswith("win"):
        try:  # sharp text on high-DPI screens
            import ctypes
            ctypes.windll.shcore.SetProcessDpiAwareness(1)
        except (AttributeError, OSError):
            pass
    root = tk.Tk()
    try:
        ttk.Style(root).theme_use("vista" if sys.platform.startswith("win") else "clam")
    except tk.TclError:
        pass
    App(root)
    root.mainloop()
    return 0


if __name__ == "__main__":
    sys.exit(main())
