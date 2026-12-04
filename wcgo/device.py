"""Accesso a basso livello alla Creative Video Blaster WebCam Go (CT6860, USB 1046:9967).

Ponte USB Winbond W9968CF + microcontrollore Creative sul bus I2C interno.
Protocollo: vedi docs/protocollo.md.
"""
from __future__ import annotations

import logging
import struct
import time

import usb1

log = logging.getLogger("wcgo")

VID, PID = 0x1046, 0x9967
MCU_ADDR = 0xC2          # microcontrollore Creative sul bus I2C/SCCB
TIMEOUT_MS = 1000


class CamError(Exception):
    """Errore di comunicazione o di protocollo con la fotocamera."""


class CamNotFound(CamError):
    """Fotocamera non collegata o non accessibile (driver/permessi)."""


# --------------------------------------------------------------------------- #
#  Codifica di un byte I2C in 4 parole FSB (porting di WbcgoVid.sys:0x14EE2,
#  coincide con w9968cf_i2c_w del driver Linux gspca)
# --------------------------------------------------------------------------- #
_BITS = [  # (indice parola, maschera) da OR-are se il bit i (MSB first) vale 1
    [(0, 0x0015)],
    [(0, 0x0540)],
    [(0, 0x5000), (1, 0x0001)],
    [(1, 0x0054)],
    [(1, 0x1500)],
    [(1, 0x4000), (2, 0x0005)],
    [(2, 0x0150)],
    [(2, 0x5400)],
]

FLAG_DATA, FLAG_LAST, FLAG_START = 0, 1, 2


def encode_i2c_byte(byte: int, flag: int) -> list[int]:
    w = [0x8208, 0x0820, 0x2082, 0x001D]
    for i in range(8):
        if byte & (0x80 >> i):
            for idx, mask in _BITS[i]:
                w[idx] |= mask
    if flag == FLAG_LAST:
        w[3] = 0xFE1D
    if flag == FLAG_START:
        w3 = ((w[3] & 0xFF) << 8) | (w[2] >> 8)
        w2 = ((w[2] & 0xFF) << 8) | (w[1] >> 8)
        w1 = ((w[1] & 0xFF) << 8) | (w[0] >> 8)
        w0 = ((w[0] & 0xFF) << 8) | 0x2F
        w = [w0, w1, w2, w3]
    return w


class WebCamGo:
    """Dispositivo aperto. Da usare da un solo thread."""

    def __init__(self, ctx: usb1.USBContext):
        self.ctx = ctx
        try:
            self.h = ctx.openByVendorIDAndProductID(VID, PID, skip_on_error=False)
        except usb1.USBError as e:
            raise CamNotFound(f"impossibile aprire la fotocamera: {e}") from e
        if self.h is None:
            raise CamNotFound("fotocamera 1046:9967 non trovata")
        self.dev = self.h.getDevice()
        try:
            if self.h.kernelDriverActive(0):
                self.h.detachKernelDriver(0)
        except usb1.USBError:
            pass  # non supportato su Windows/macOS
        try:
            self.h.claimInterface(0)
            self.h.setInterfaceAltSetting(0, 0)
        except usb1.USBError as e:
            self.h.close()
            raise CamNotFound(f"interfaccia USB non disponibile: {e}") from e
        self.iso_ep, self.alt_maxpkt = self._find_iso()
        self.saved: dict[int, int] = {}
        self.block_ms = 10  # attesa iniziale per blocco da 512 byte (vedi xact)

    def close(self):
        try:
            self.h.setInterfaceAltSetting(0, 0)
            self.h.releaseInterface(0)
        except usb1.USBError:
            pass
        finally:
            self.h.close()

    # -- descrittori --------------------------------------------------------
    def _find_iso(self):
        ep_addr, sizes = None, {}
        for cfg in self.dev:
            for iface in cfg:
                for setting in iface:
                    for ep in setting:
                        if (ep.getAttributes() & 3) == 1 and ep.getAddress() & 0x80:
                            ep_addr = ep.getAddress()
                            mp = ep.getMaxPacketSize()
                            sizes[setting.getAlternateSetting()] = (mp & 0x7FF) * (1 + ((mp >> 11) & 3))
        return ep_addr, sizes

    # -- primitive W9968CF --------------------------------------------------
    def reg_r(self, reg: int) -> int:
        data = self.h.controlRead(0xC0, 0x01, 0, reg, 2, TIMEOUT_MS)
        if len(data) != 2:
            raise CamError(f"lettura reg 0x{reg:02X}: {len(data)} byte")
        return struct.unpack("<H", data)[0]

    def reg_w(self, reg: int, val: int):
        log.debug("reg[0x%02X] <- 0x%04X", reg, val)
        self.h.controlWrite(0x40, 0x00, val & 0xFFFF, reg, b"", TIMEOUT_MS)

    def fsb_w(self, words: list[int]):
        # con controller xHCI il ponte W9968CF non regge scritture troppo ravvicinate
        # (lo fa anche il driver Linux gspca, con 150 us)
        time.sleep(0.001)
        self.h.controlWrite(0x40, 0x00, words[0], 0x06, struct.pack("<3H", *words[1:]), TIMEOUT_MS)

    def i2c_write(self, addr: int, payload: bytes):
        self.fsb_w(encode_i2c_byte(addr, FLAG_START))
        for b in payload:
            self.fsb_w(encode_i2c_byte(b, FLAG_DATA))
        self.fsb_w([0xAAAA, 0xFFFF, 0xFFFF, 0xFFFF])  # STOP / bus a riposo

    # -- inizializzazione (CamInitialize, WbcgoVid.sys:0x107CD) -------------
    def cam_init(self):
        r0 = self.reg_r(0x00)
        self.reg_w(0x00, (r0 & 0xBFFF) | 0x0010)
        time.sleep(0.2)
        r1 = self.reg_r(0x01)
        self.reg_w(0x01, r1 | 0x0010)
        self.reg_w(0x01, r1 & 0xFFEF)

    # -- sessione FS (cmd 0x601 / 0x602) -----------------------------------
    def fs_open(self):
        self.fsb_w([0xFFFF] * 4)
        self.reg_w(0x01, 0x0023)
        r0 = self.reg_r(0x00)
        self.reg_w(0x00, (r0 & 0xBFFF) | 0x0010)
        for reg in (0x20, 0x21, 0x39, 0x16):
            self.saved[reg] = self.reg_r(reg)
        self.reg_w(0x20, 0x1000)
        self.reg_w(0x21, 0x0000)
        self.reg_w(0x39, self.saved[0x39] & ~0x0002)
        self.reg_w(0x16, self.saved[0x16] & 0x7F7F)

    def fs_close(self):
        for reg, val in self.saved.items():
            self.reg_w(reg, val)
        self.saved.clear()

    # -- transazione (cmd 0x603) -------------------------------------------
    def xact(self, cmd: bytes, readlen: int, poll_s: float | None = None) -> bytes:
        log.debug("cmd %s readlen %d", cmd.hex(" "), readlen)
        if cmd:
            # il bit "pronto" può essere rimasto alto da prima: azzeralo, altrimenti
            # scambieremmo il vecchio segnale per la risposta a questo comando
            r2 = self.reg_r(0x02)
            if r2 & 0x4000:
                self.reg_w(0x02, r2 & 0xBFFF)
            self.i2c_write(MCU_ADDR, cmd)
        # Attesa del bit 0x4000 di reg[0x02]. Il microcontrollore impiega tempo a
        # copiare i dati nella memoria del ponte: interrogare troppo spesso fa perdere
        # blocchi da 512 byte, quindi prima si aspetta in proporzione a readlen.
        if poll_s is None:
            poll_s = 1.0 + (readlen >> 9) * 0.15
        t0 = time.monotonic()
        deadline = t0 + poll_s
        time.sleep((readlen >> 9) * self.block_ms / 1000)
        while True:
            r2 = self.reg_r(0x02)
            if r2 & 0x4000:
                self.reg_w(0x02, r2 & 0xBFFF)
                log.debug("pronto dopo %.2f s", time.monotonic() - t0)
                break
            if time.monotonic() > deadline:
                # Come Wbcgofsd.dll: senza "pronto" (errore 0x2504) i comandi senza
                # dati (0x0D, 0x05) vanno bene comunque, per gli altri si legge lo stesso.
                log.debug("nessun segnale pronto (reg2=0x%04X), proseguo", r2)
                break
            time.sleep(0.05)
        if readlen <= 0:
            return b""
        return self._upload(readlen + (readlen & 1))[:readlen]

    def _upload(self, n: int) -> bytes:
        saved = {r: self.reg_r(r) for r in (0x3C, 0x3D, 0x3E)}
        try:
            self.reg_w(0x3C, 0x0A05)
            r0 = self.reg_r(0x00)
            self.reg_w(0x00, r0 | 0x0002)
            time.sleep(0.005)
            self.reg_w(0x00, r0 & ~0x0002)
            self.reg_w(0x3E, (n >> 17) & 0x1F)
            self.reg_w(0x3D, (n >> 1) & 0xFFFF)
            self.reg_w(0x3C, 0x8A05)  # bit 15 = avvio trasferimento
            return self._iso_read(self._pick_alt(n), n)
        finally:
            self.h.setInterfaceAltSetting(0, 0)
            for r in (0x3E, 0x3D, 0x3C):
                self.reg_w(r, saved[r])

    def _pick_alt(self, n: int) -> int:
        for limit, alt in ((0xBF, 14), (0xFF, 13), (0x13F, 12), (0x17F, 11),
                           (0x1BF, 10), (0x1FF, 9), (0x23F, 8)):
            if n <= limit:
                break
        else:
            alt = 3
        for a in [alt, 8, 12, 13, 14, 15, 16]:
            if self.alt_maxpkt.get(a):
                try:
                    self.h.setInterfaceAltSetting(0, a)
                    return a
                except usb1.USBError as e:
                    log.debug("alt %d rifiutato: %s", a, e)
        raise CamError("nessun alternate setting isocrono utilizzabile")

    def _iso_read(self, alt: int, n: int, timeout_s: float = 10.0) -> bytes:
        pkt = self.alt_maxpkt[alt]
        npk = 32
        chunks: list[bytes] = []
        got = 0
        pending = []
        done = False
        # Il ponte ripete ciclicamente il buffer: un pacchetto vuoto segna l'inizio del
        # "fotogramma". Si scarta tutto fino al primo pacchetto vuoto, poi si accumula
        # fino a n byte; un errore di pacchetto fa ripartire.
        synced = False

        def cb(t):
            nonlocal got, synced
            if t.getStatus() == usb1.TRANSFER_COMPLETED:
                for status, buf in t.iterISO():
                    if got >= n:
                        break
                    if status != usb1.TRANSFER_COMPLETED:
                        synced, got = False, 0
                        chunks.clear()
                    elif not buf:
                        if synced and got:
                            got = 0
                            chunks.clear()
                        synced = True
                    elif synced:
                        chunks.append(bytes(buf))
                        got += len(buf)
            if not done and got < n:
                try:
                    t.submit()
                except usb1.USBError:
                    pass

        for _ in range(4):
            t = self.h.getTransfer(iso_packets=npk)
            t.setIsochronous(self.iso_ep, pkt * npk, cb, timeout=2000)
            t.submit()
            pending.append(t)
        deadline = time.monotonic() + timeout_s
        try:
            while got < n and time.monotonic() < deadline:
                self.ctx.handleEventsTimeout(0.1)
        finally:
            done = True
            for t in pending:
                try:
                    t.cancel()
                except usb1.USBError:
                    pass
            end = time.monotonic() + 1
            while any(t.isSubmitted() for t in pending) and time.monotonic() < end:
                self.ctx.handleEventsTimeout(0.05)
        if got < n:
            raise CamError(f"lettura isocrona incompleta: {got}/{n} byte")
        return b"".join(chunks)
