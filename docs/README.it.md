# wcgo — Creative WebCam Go (CT6860) su sistemi moderni

Programma per scaricare le foto dalla memoria interna della **Creative Video Blaster
WebCam Go** (codice CT6860, USB `1046:9967`) su Windows 10/11, Linux e macOS, senza i
vecchi driver Creative per Windows 98/XP.

Funziona interamente in spazio utente tramite [libusb](https://libusb.info): niente
driver in kernel da firmare. Il protocollo, ricostruito dal driver originale, è
descritto in [docs/protocollo.md](docs/protocollo.md).

Si possono scaricare le foto e, se richiesto esplicitamente, cancellarle dalla
fotocamera (sempre con conferma). La formattazione della memoria non è implementata.

## Versioni

- **Rust (consigliata)**: cartella [wcgo-rs](wcgo-rs/README.md). Due eseguibili autonomi,
  `wcgo-gui.exe` (finestra) e `wcgo.exe` (riga di comando), senza Python né DLL.
- **Python**: pacchetto `wcgo` qui sotto, usato come riferimento durante lo sviluppo.

La configurazione della fotocamera (WinUSB su Windows, regola udev su Linux) è la
stessa per entrambe.

## Installazione (versione Python)

Serve Python 3.9 o successivo.

```
pip install .
```

Installa i comandi `wcgo` (riga di comando) e `wcgo-gui` (finestra).
Senza installare: `python -m wcgo …` dalla cartella del progetto.

### Windows (una volta sola)

La fotocamera va associata al driver generico **WinUSB** di Microsoft, già incluso in
Windows:

1. Collega la fotocamera. Se Windows segnala "Dispositivo USB sconosciuto
   (richiesta descrittore non riuscita)", collegala tramite un hub USB 2.0.
2. Apri **Gestione dispositivi**, clic destro sul dispositivo `USB\VID_1046&PID_9967`
   → **Aggiorna driver**.
3. **Cerca il software del driver nel computer** → **Scegli da un elenco di driver
   disponibili nel computer** → **Dispositivi USB (Universal Serial Bus)** →
   produttore **WinUsb Device**, modello **WinUsb Device**.

Per tornare indietro: clic destro sul dispositivo → **Disinstalla dispositivo**.

### Linux

Per usarla senza `sudo`, installa la regola udev:

```
sudo cp linux/60-creative-webcamgo.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

### macOS

Non serve configurazione: libusb accede direttamente alla fotocamera.

## Uso

**Finestra** (in inglese): `wcgo-gui` (oppure `python -m wcgo gui`).
- elenco ordinabile per nome, dimensione o stato, con filtro *all / new / downloaded*;
- selezione multipla (Ctrl/Shift+clic, Ctrl+A, menu *Select*: nuove, scaricate, inverti);
- *Download new*, *Download selected* (Invio), *Delete from camera…* (Canc), menu col
  tasto destro (apri, mostra nella cartella, scarica, cancella);
- opzione *Delete from camera after a successful download*: cancella solo le foto
  scaricate e verificate;
- prima di cancellare chiede conferma e avvisa se qualche foto non è stata scaricata;
- anteprima della foto selezionata se è installato Pillow (`pip install pillow`).

**Riga di comando:**

```
wcgo ls                      # elenco delle foto
wcgo getall -d "Foto"        # scarica tutte le foto nuove nella cartella Foto
wcgo get 0004.jpg 0005.jpg   # scarica solo alcune foto
wcgo rm 0004.jpg             # cancella una foto dalla fotocamera (chiede conferma)
```

Le foto vengono salvate come JPEG standard (640×480). La fotocamera usa una variante
del formato che alcuni programmi rifiutano; `wcgo` la corregge al salvataggio (con
`--raw` conserva anche il file originale `.orig`). Ogni foto viene controllata e, se
risulta danneggiata durante il trasferimento, riscaricata.

## Stato

| Funzione | Stato |
|---|---|
| Elenco e download delle foto | funzionante (provato su Windows 11) |
| Cancellazione delle foto | funzionante (provata su Windows 11) |
| Linux / macOS | da provare (stesso codice, libusb) |
| Versione Rust (CLI e finestra) | funzionante (provata su Windows 11: download identici alla versione Python, cancellazione verificata) |
| Webcam: video dal vivo nella finestra e `wcgo snap` | funzionante: 352×288 a ~11 fps, 640×480 a ~4–5 fps |
| Webcam vista dalle altre app (Zoom, Teams…) | funzionante su Windows 11 tramite webcam virtuale |

## Webcam virtuale (Windows 11)

Per usare la WebCam Go in Teams, Zoom, nei browser o nell'app Fotocamera, la versione
Rust installa una **webcam virtuale** "WebCam Go" (Media Foundation, `MFCreateVirtualCamera`):
una DLL che Windows carica nel proprio servizio fotocamera e che legge la fotocamera
tramite WinUSB, come il resto del programma.

- **Dalla finestra**: menu *Camera → Install virtual camera…* (o *Uninstall…*).
  Windows chiede il permesso di amministratore.
- **Da riga di comando** (come amministratore): `wcgo-vcam-setup install` / `uninstall`
  (`status` non richiede permessi).

L'installazione copia `wcgo_vcam.dll` e `wcgo-vcam-setup.exe` in `C:\Program Files\wcgo`
(i servizi di Windows non leggono file nel profilo utente), registra la DLL e crea la
fotocamera per tutti gli utenti; resta dopo il riavvio. I tre file `wcgo-gui.exe`,
`wcgo-vcam-setup.exe` e `wcgo_vcam.dll` devono stare nella stessa cartella.

Mentre un'altra app usa la webcam virtuale, la finestra di wcgo non può accedere alla
fotocamera, e viceversa. Diagnostica: `C:\ProgramData\wcgocam.log`.
