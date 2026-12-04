"""wcgo — scarica le foto dalla Creative Video Blaster WebCam Go (CT6860).

Uso:
  wcgo ls                       elenca le foto in memoria
  wcgo get NOME... [-d DIR]     scarica le foto indicate
  wcgo getall [-d DIR]          scarica tutte le foto (salta quelle già presenti)
  wcgo rm NOME... [-y]          cancella foto dalla fotocamera (chiede conferma)
  wcgo gui                      apre l'interfaccia grafica
Diagnostica:
  wcgo info                     descrittori USB e registri del ponte W9968CF
  wcgo status                   risposta grezza dello stato memoria
  wcgo ls --raw                 voci di directory in esadecimale

Le foto vengono salvate come JPEG standard; con --raw si conserva anche il file
originale della fotocamera (.orig). Solo `rm` modifica la memoria della fotocamera.
"""
from __future__ import annotations

import argparse
import logging
import os
import struct
import sys

import usb1

from .camera import Camera, CamError, CamNotFound, not_found_help
from .device import WebCamGo


def _progress(name):
    def cb(done, total):
        print(f"\r  {name}: {done * 100 // max(total, 1):3d}%", end="", flush=True)
    return cb


def cmd_ls(cam: Camera, args):
    entries = cam.list_raw()
    photos = [e for e in entries if e["nome"] not in (".", "..")]
    print(f"{len(photos)} foto in memoria")
    for e in photos:
        print(f"  {e['nome']:<16} {e['dim']:>9} B")
        if args.raw:
            print("   ", e["raw"].hex(" "))


def cmd_status(cam: Camera, args):
    m = cam.memory_info()
    print(f"Memoria: {m['total'] // 1024} KB totali, {m['free'] // 1024} KB liberi, {m['files']} file")
    print("Risposta grezza:", " ".join(f"{x:04X}" for x in m["words"]))


def _download(cam: Camera, photos, args) -> int:
    bad = []
    for p in photos:
        if not args.overwrite and os.path.exists(os.path.join(args.dir, p.name)):
            print(f"  {p.name}: già presente, salto")
            continue
        r = cam.download(p, args.dir, _progress(p.name), keep_original=args.raw)
        print(f"\r  {p.name}: " + ("ok   " if r.ok else f"ATTENZIONE, {r.problem}"))
        if not r.ok:
            bad.append(p.name)
    if bad:
        print(f"Salvate ma probabilmente danneggiate: {', '.join(bad)}")
        return 1
    print(f"Fatto. Foto in {os.path.abspath(args.dir)}")
    return 0


def cmd_get(cam: Camera, args):
    photos = {p.name: p for p in cam.list_photos()}
    missing = [n for n in args.names if n not in photos]
    if missing:
        raise CamError(f"non trovate: {', '.join(missing)}")
    return _download(cam, [photos[n] for n in args.names], args)


def cmd_getall(cam: Camera, args):
    photos = cam.list_photos()
    print(f"{len(photos)} foto in memoria")
    return _download(cam, photos, args)


def cmd_rm(cam: Camera, args):
    photos = {p.name: p for p in cam.list_photos()}
    missing = [n for n in args.names if n not in photos]
    if missing:
        raise CamError(f"non trovate: {', '.join(missing)}")
    targets = [photos[n] for n in args.names]
    if not args.yes:
        ans = input(f"Cancellare {len(targets)} foto dalla fotocamera? Non si può annullare. [s/N] ")
        if ans.strip().lower() not in ("s", "si", "sì", "y", "yes"):
            print("Annullato.")
            return 1
    kept = cam.delete(targets)
    print(f"Cancellate {len(targets) - len(kept)} foto.")
    if kept:
        print(f"Ancora presenti: {', '.join(p.name for p in kept)}")
        return 1
    return 0


def cmd_info(args):
    with usb1.USBContext() as ctx:
        dev = WebCamGo(ctx)
        try:
            d = dev.dev
            print(f"Dispositivo {d.getVendorID():04x}:{d.getProductID():04x}  bus {d.getBusNumber()} "
                  f"indirizzo {d.getDeviceAddress()}  velocità {d.getDeviceSpeed()}")
            print(f"Endpoint isocrono IN: 0x{dev.iso_ep:02X}" if dev.iso_ep else "Nessun endpoint isocrono!")
            print("Alternate setting -> byte/pacchetto:",
                  ", ".join(f"{a}:{s}" for a, s in sorted(dev.alt_maxpkt.items())))
            print("Registri W9968CF (0x00-0x3F):")
            for row in range(0, 0x40, 8):
                print(f"  {row:02X}: " + " ".join(f"{dev.reg_r(r):04X}" for r in range(row, row + 8)))
        finally:
            dev.close()


def main(argv=None):
    ap = argparse.ArgumentParser(prog="wcgo", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-v", "--verbose", action="store_true", help="log dettagliato del protocollo")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("info")
    sub.add_parser("status")
    sub.add_parser("gui")
    p = sub.add_parser("ls")
    p.add_argument("--raw", action="store_true")
    p = sub.add_parser("rm", help="cancella foto dalla fotocamera")
    p.add_argument("names", nargs="+", metavar="NOME")
    p.add_argument("-y", "--yes", action="store_true", help="non chiedere conferma")
    for name in ("get", "getall"):
        p = sub.add_parser(name)
        if name == "get":
            p.add_argument("names", nargs="+", metavar="NOME")
        p.add_argument("-d", "--dir", default=".", help="cartella di destinazione")
        p.add_argument("--raw", action="store_true", help="conserva anche il file originale (.orig)")
        p.add_argument("--overwrite", action="store_true", help="riscarica i file già presenti")
    args = ap.parse_args(argv)
    logging.basicConfig(level=logging.DEBUG if args.verbose else logging.WARNING,
                        format="  [%(levelname)s] %(message)s")

    if args.cmd == "gui":
        from .gui import main as gui_main
        return gui_main()
    try:
        if args.cmd == "info":
            cmd_info(args)
            return 0
        with Camera() as cam:
            return {"ls": cmd_ls, "status": cmd_status, "get": cmd_get, "rm": cmd_rm,
                    "getall": cmd_getall}[args.cmd](cam, args) or 0
    except CamNotFound as e:
        print(f"Errore: {e}.\n{not_found_help()}", file=sys.stderr)
        return 2
    except (CamError, usb1.USBError) as e:
        print(f"\nErrore: {e}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("\nInterrotto.", file=sys.stderr)
        return 130


if __name__ == "__main__":
    sys.exit(main())
