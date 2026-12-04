# WebCam Go per sistemi moderni

**Scarica l'ultima versione:**
[Windows (x64)](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-windows-x64.zip) ·
[Linux (x64)](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-linux-x64.tar.gz) ·
[macOS](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases/latest/download/wcgo-macos.tar.gz) ·
[tutte le release](https://github.com/a55mage/Creative-CT6860-Video-Blaster-WebCam-/releases)

*[Read in English](../README.md)*

Software moderno e open source per la **Creative Video Blaster WebCam Go**
(modello **CT6860**, USB `1046:9967`), la webcam del 1999 che si stacca dal PC e
diventa una fotocamera con memoria interna. I driver Creative si fermano a Windows XP;
questo progetto la fa funzionare su **Windows 10/11**, con lo stesso codice per Linux e
macOS.

- **Foto in memoria**: elenco, download (con controllo di integrità e correzione dei JPEG
  non standard della fotocamera), cancellazione, stato della memoria.
- **Webcam dal vivo**: 640×480 (~13 fps), 352×288, 320×240 e 176×144, con istantanee.
- **Webcam virtuale per le altre app (Windows 11)**: compare come "WebCam Go" in Teams,
  Zoom, browser, OBS e nell'app Fotocamera.
- Una **finestra** per gestire le foto e uno **strumento da riga di comando**.

Tutto funziona in spazio utente con [libusb](https://libusb.info) e il driver WinUSB
firmato da Microsoft: nessun driver kernel da firmare o installare.

> Progetto non affiliato né approvato da Creative Technology.

## Configurazione

**Windows (una volta sola):** la fotocamera deve usare il driver generico **WinUSB**.
Collegala (se Windows segnala "Dispositivo USB sconosciuto", usa un hub USB 2.0), apri
**Gestione dispositivi**, clic destro su `USB\VID_1046&PID_9967` → **Aggiorna driver** →
**Cerca il software del driver nel computer** → **Scegli da un elenco** →
**Dispositivi USB (Universal Serial Bus)** → **WinUsb Device**.

**Linux:** per usarla senza root installa la regola udev inclusa nel pacchetto:
`sudo cp 60-creative-webcamgo.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger`.

**macOS:** nessuna configurazione.

## Uso

- **`wcgo-gui`**: elenco ordinabile e filtrabile, selezione multipla, download,
  cancellazione con conferma, anteprima, pulsante **Webcam** con istantanee, e
  *Camera → Install / Uninstall virtual camera…* su Windows 11.
- **`wcgo`**: `ls`, `get`, `getall -d Cartella`, `rm`, `status`, `snap`, `info`.
- **Webcam virtuale** da riga di comando (come amministratore):
  `wcgo-vcam-setup install` / `uninstall` / `status`. `wcgo-gui.exe`,
  `wcgo-vcam-setup.exe` e `wcgo_vcam.dll` devono stare nella stessa cartella.

Dettagli, compilazione dai sorgenti e struttura del codice nel [README inglese](../README.md);
il protocollo USB ricostruito è descritto in [protocollo.md](protocollo.md).

## Licenza

[GPL-2.0-or-later](../LICENSE). Le sequenze di registri della modalità webcam seguono il
driver gspca del kernel Linux (GPL-2.0).
