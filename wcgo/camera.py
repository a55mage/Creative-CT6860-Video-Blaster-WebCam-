"""API di alto livello: elenco, download e cancellazione delle foto in memoria.

La cancellazione è solo per singolo file (op 0x06, come il driver originale), con
verifica sull'elenco successivo. Il comando che probabilmente formatta la memoria
(0x0B/0x08) non è implementato di proposito.

Esempio:
    with Camera() as cam:
        for photo in cam.list_photos():
            cam.download(photo, "foto")
"""
from __future__ import annotations

import os
import struct
import sys
from dataclasses import dataclass
from typing import Callable

import usb1

from .device import CamError, CamNotFound, WebCamGo, log

CHUNK = 0xC000  # blocco massimo per op 0x03 (come il driver originale)

# progress(byte_letti, byte_totali)
Progress = Callable[[int, int], None]


@dataclass(frozen=True)
class Photo:
    name: str
    size: int
    index: int      # campo +0x16 della voce di directory (progressivo)
    tag: int        # campo +0x18, ripetuto nella coda CTID del file

    @property
    def is_jpeg(self) -> bool:
        return self.name.lower().endswith(".jpg")


@dataclass(frozen=True)
class DownloadResult:
    photo: Photo
    path: str
    ok: bool
    problem: str | None = None
    attempts: int = 1


def parse_dir(buf: bytes) -> list[dict]:
    if len(buf) < 32:
        return []
    count = struct.unpack_from("<I", buf, 0x10)[0] >> 5
    out = []
    for i in range(min(count, len(buf) // 32)):
        e = buf[i * 32:(i + 1) * 32]
        c = e[0]
        if c in (0x00, 0xFF):
            break
        if c == 0xE5:  # voce cancellata
            continue
        if not (c == 0x2E or 0x41 <= c <= 0x7A or 0x30 <= c <= 0x39):
            continue
        name = e[:16].split(b"\0")[0].decode("latin-1")
        size, f14, f16, f18 = struct.unpack_from("<IHHH", e, 0x10)
        out.append({"nome": name, "dim": size, "f14": f14, "f16": f16, "f18": f18, "raw": e})
    return out


def check_jpeg(data: bytes) -> str | None:
    """Controllo strutturale del formato Creative: SOI ... EOI 'CTID' xx xx EOI.
    Restituisce None se il file è integro, altrimenti la descrizione del problema."""
    if not data.startswith(b"\xff\xd8"):
        return "manca l'inizio del JPEG"
    # Nei file di lunghezza dispari la fotocamera non trasmette l'ultimo byte (0xD9):
    # al suo posto arriva sempre lo stesso valore vecchio. fix_jpeg lo ripristina.
    last_ok = data[-1] == 0xD9 or len(data) % 2 == 1
    if len(data) < 10 or data[-10:-8] != b"\xff\xd9" or data[-8:-4] != b"CTID" \
            or data[-2] != 0xFF or not last_ok:
        return "fine del file mancante o spostata"
    scan_start = data.find(b"\xff\xda")
    for i in range(scan_start + 2, len(data) - 10):
        # 0xD9 (EOI) può comparire a metà: alcune foto hanno un EOI tra due scansioni
        # già nella memoria della fotocamera, e si decodificano lo stesso
        if data[i] == 0xFF and data[i + 1] not in (0x00, 0xDA, 0xD9) and not 0xD0 <= data[i + 1] <= 0xD7:
            return f"dati non validi alla posizione {i} (blocco perso?)"
    return None


def fix_jpeg(data: bytes) -> bytes:
    """Rende il JPEG Creative leggibile da qualsiasi programma: nelle intestazioni SOS
    il campo Se vale 0xFF invece di 63, e nei file dispari manca l'ultimo 0xD9."""
    out = bytearray(data)
    i = out.find(b"\xff\xda")
    while i >= 0:
        ln = struct.unpack_from(">H", out, i + 2)[0]
        se = i + 2 + ln - 2  # Ss, Se, AhAl sono gli ultimi 3 byte
        if out[se] == 0xFF:
            out[se] = 0x3F
        i = out.find(b"\xff\xda", i + 2)
    if len(out) >= 10 and out[-8:-4] == b"CTID" and out[-2] == 0xFF:
        out[-1] = 0xD9
    return bytes(out)


def not_found_help(lang: str = "it") -> str:
    """Spiegazione per l'utente quando la fotocamera non si apre."""
    if lang == "en":
        if sys.platform.startswith("win"):
            return ("Connect the camera (if Windows reports an error, use a USB 2.0 hub) and make "
                    "sure it uses the WinUSB driver: Device Manager → right-click the device "
                    "USB\\VID_1046&PID_9967 → Update driver → Browse my computer → Let me pick → "
                    "Universal Serial Bus devices → WinUsb Device.")
        if sys.platform == "darwin":
            return "Connect the camera and try again. Close any other app that may be using it."
        return ("Connect the camera. To use it without root, install the udev rule: "
                "sudo cp linux/60-creative-webcamgo.rules /etc/udev/rules.d/ && "
                "sudo udevadm control --reload && sudo udevadm trigger, then reconnect it.")
    if sys.platform.startswith("win"):
        return ("Collega la fotocamera (se dà errore, usa un hub USB 2.0) e verifica che sia "
                "associata al driver WinUSB: Gestione dispositivi → clic destro sul dispositivo "
                "USB\\VID_1046&PID_9967 → Aggiorna driver → Cerca nel computer → Scegli da un "
                "elenco → Dispositivi USB → WinUsb Device.")
    if sys.platform == "darwin":
        return "Collega la fotocamera e riprova. Se un'altra applicazione la sta usando, chiudila."
    return ("Collega la fotocamera. Per usarla senza root installa la regola udev: "
            "sudo cp linux/60-creative-webcamgo.rules /etc/udev/rules.d/ && "
            "sudo udevadm control --reload && sudo udevadm trigger, poi ricollegala.")


class Camera:
    """Sessione con la fotocamera. Tutti i metodi vanno chiamati dallo stesso thread."""

    def __init__(self):
        self._ctx: usb1.USBContext | None = None
        self._dev: WebCamGo | None = None

    # -- apertura / chiusura ------------------------------------------------
    def open(self):
        self._ctx = usb1.USBContext()
        self._ctx.open()
        try:
            self._dev = WebCamGo(self._ctx)
            self._dev.cam_init()
            self._dev.fs_open()
        except Exception:
            self.close()
            raise

    def close(self):
        if self._dev is not None:
            try:
                self._dev.fs_close()
            except (usb1.USBError, CamError):
                pass
            self._dev.close()
            self._dev = None
        if self._ctx is not None:
            self._ctx.close()
            self._ctx = None

    @property
    def is_open(self) -> bool:
        return self._dev is not None

    def __enter__(self):
        self.open()
        return self

    def __exit__(self, *exc):
        self.close()

    @property
    def dev(self) -> WebCamGo:
        if self._dev is None:
            raise CamError("fotocamera non aperta")
        return self._dev

    # -- comandi ------------------------------------------------------------
    def status_raw(self) -> bytes:
        """Risposta grezza dell'op 0x11 (significato dei campi non ancora noto)."""
        return self.dev.xact(bytes([0x11, 0, 0]), 0x200)

    def memory_info(self) -> dict:
        """Stato della memoria (op 0x11). Interpretazione ricavata dai test: unità da
        8 KB; w1 = blocchi totali, w2 = blocchi di sistema(?), w3 = blocchi liberi,
        w4 = numero di file. Verificata su una cancellazione (17 KB → +3 liberi, -1 file)."""
        w = struct.unpack_from("<8H", self.status_raw())
        block = 8192
        return {"total": w[1] * block, "free": w[3] * block, "files": w[4], "words": w}

    def list_raw(self, path: str = "/") -> list[dict]:
        self.dev.xact(bytes([0x0D, 0, 0]), 0)
        data = self.dev.xact(bytes([0x07, 0x01]) + path.encode("latin-1") + b"\0", 0x20000)
        return parse_dir(data)

    def list_photos(self) -> list[Photo]:
        return [Photo(e["nome"], e["dim"], e["f16"], e["f18"])
                for e in self.list_raw() if e["nome"] not in (".", "..")]

    def read(self, photo: Photo, progress: Progress | None = None) -> bytes:
        """Legge il contenuto grezzo di un file."""
        size = photo.size
        if size % 512 == 1:
            size -= 1  # stessa correzione del driver originale
        dev = self.dev
        dev.xact(bytes([0x01]) + photo.name.encode("latin-1") + b"\0", 0x200)
        out = bytearray()
        try:
            while len(out) < size:
                n = min(size - len(out), CHUNK)
                out += dev.xact(bytes([0x03, n & 0xFF, n >> 8]), n)
                if progress:
                    progress(len(out), size)
        finally:
            dev.xact(bytes([0x05, 0, 0]), 0)
        return bytes(out)

    def download(self, photo: Photo, dest_dir: str, progress: Progress | None = None,
                 keep_original: bool = False, tries: int = 3) -> DownloadResult:
        """Scarica una foto, la controlla (riprovando con attese più lunghe se è
        danneggiata) e la salva in dest_dir in formato JPEG standard."""
        dev = self.dev
        base_ms = dev.block_ms
        problem = None
        attempt = 0
        try:
            for attempt in range(1, tries + 1):
                data = self.read(photo, progress)
                problem = check_jpeg(data) if photo.is_jpeg else None
                if not problem:
                    break
                log.warning("%s: %s, nuovo tentativo (%d/%d)", photo.name, problem, attempt, tries)
                dev.block_ms = min(dev.block_ms * 2, 40)
        finally:
            dev.block_ms = base_ms
        os.makedirs(dest_dir, exist_ok=True)
        path = os.path.join(dest_dir, photo.name)
        tmp = path + ".part"
        with open(tmp, "wb") as f:
            f.write(fix_jpeg(data) if photo.is_jpeg else data)
        os.replace(tmp, path)
        if keep_original:
            with open(path + ".orig", "wb") as f:
                f.write(data)
        return DownloadResult(photo, path, problem is None, problem, attempt)

    def delete(self, photos: list[Photo]) -> list[Photo]:
        """Cancella le foto indicate dalla memoria della fotocamera.

        Sequenza del driver originale (Wbcgofsd.dll:0x1C30284C): op 0x0D, poi
        op 0x06 + nome, leggendo 0x4000 byte di risposta (contenuto non usato).
        Alla fine rilegge l'elenco e restituisce le foto che risultano ancora presenti.
        """
        current = {p.name for p in self.list_photos()}
        for p in photos:
            if p.name not in current or p.name in (".", "..") or not p.name.strip():
                continue
            log.info("cancello %s", p.name)
            self.dev.xact(bytes([0x0D, 0, 0]), 0)
            self.dev.xact(bytes([0x06]) + p.name.encode("latin-1") + b"\0", 0x4000)
        remaining = {p.name for p in self.list_photos()}
        return [p for p in photos if p.name in remaining]


__all__ = ["Camera", "Photo", "DownloadResult", "CamError", "CamNotFound",
           "check_jpeg", "fix_jpeg", "parse_dir", "not_found_help"]
