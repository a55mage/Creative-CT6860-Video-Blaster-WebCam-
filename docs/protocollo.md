# Creative Video Blaster WebCam Go (CT6860) — protocollo USB

Ricostruito per analisi statica del driver originale `WebCamGoDrvsV1_22.EXE`
(Creative, 2001, Windows XP). Nessun file del driver è stato eseguito.
Gli indirizzi tra parentesi si riferiscono ai binari estratti in
`originale/estratto/file/` (disassemblati in `originale/estratto/dis/`).

> Stato (2026-12-03): **verificato sull'hardware** per stato memoria, elenco file e
> download delle foto con il pacchetto `wcgo`. Le parti ancora marcate *(ipotesi)*
> non sono state confermate. Vedi §8 per i dettagli emersi dai test.

## 1. Dispositivo

| Campo | Valore |
|---|---|
| VID:PID | `1046:9967` (Winbond), bcdDevice 0x0110 |
| Classe | vendor-specific (00/00/00) |
| Chip ponte USB | Winbond W9968CF (compatibile W9967CF) |
| Sensore | OmniVision OV7620 *(ipotesi; indirizzo I²C/SCCB 0x42)* |
| Microcontrollore Creative | sullo stesso bus I²C del sensore, **indirizzo 0xC2** — gestisce memoria interna, tasti e scatto da staccata |

## 2. Catena del driver originale

```
Wbcgofsd.dll  ("File Access Driver": filesystem, decoder JPEG IJG)
   │  CamHalDrvEntryProc(cmd 0x601..0x606, struct)
WbcgoHal.dll  → DeviceIoControl(\\.\PCAMFS, CTL_CODE(0x22, cmd, BUFFERED, ANY))
WbcgoHal.sys  (inoltra)
WbcgoVid.sys  (minidriver USBCAMD) → USBCAMD_ControlVendorCommand + flusso isocrono
```

Comandi FS lato kernel (tabella @ `WbcgoVid.sys:0x21670`):

| cmd | funzione |
|---|---|
| 0x601 | apri sessione FS (init registri, §4) |
| 0x602 | chiudi sessione FS (ripristina registri) |
| 0x603 | **transazione**: invia N byte al microcontrollore, attende, legge M byte |
| 0x605 / 0x606 | alloca / libera buffer (solo lato host) |

## 3. Primitive USB (W9968CF)

Tutti i comandi sono control transfer *vendor, device*:

| Primitiva | bmRequestType | bRequest | wValue | wIndex | dati |
|---|---|---|---|---|---|
| Scrivi registro | 0x40 | 0x00 | valore | registro | — |
| Leggi registro | 0xC0 | 0x01 | 0 | registro | 2 byte (LE) |
| Scrittura bus seriale (FSB) | 0x40 | 0x00 | parola 0 | 0x06 | 6 byte (parole 1..3) |

### 3.1 Byte I²C via FSB (`WbcgoVid.sys:0x14EE2`)

Ogni byte I²C viene codificato in 4 parole a 16 bit (8 bit SDA/SCL "bit-banged")
e inviato con una *Scrittura bus seriale*. Parole di partenza:

```
w0=0x8208  w1=0x0820  w2=0x2082  w3=0x001D
```

Per ogni bit del byte (dal più significativo, indice i=0..7), se il bit vale 1:

| i | modifica |
|---|---|
| 0 | w0 \|= 0x0015 |
| 1 | w0 \|= 0x0540 |
| 2 | w0 \|= 0x5000 ; w1 \|= 0x0001 |
| 3 | w1 \|= 0x0054 |
| 4 | w1 \|= 0x1500 |
| 5 | w1 \|= 0x4000 ; w2 \|= 0x0005 |
| 6 | w2 \|= 0x0150 |
| 7 | w2 \|= 0x5400 |

Modo `flag`:
- `0` = byte dati normale;
- `1` = w3 = 0xFE1D;
- `2` = byte d'indirizzo con condizione di START: ogni parola viene
  "spostata di un byte" (byte basso di w[k] = byte alto di w[k-1]..., vedi
  codice `0x14F69`), w0 = (byte basso originale di w0 << 8) | 0x2F.

Bus a riposo / STOP (`0x14FDC`): FSB con `0xAAAA, 0xFFFF, 0xFFFF, 0xFFFF`.
Bus inizializzato (apertura FS): FSB con quattro `0xFFFF`.

## 4. Apertura sessione FS (`WbcgoVid.sys:0x17B6B`)

1. FSB `FFFF FFFF FFFF FFFF`
2. reg[0x01] = 0x0023
3. reg[0x00] = (reg[0x00] & 0xBFFF) | 0x0010
4. salva reg[0x20]; reg[0x20] = 0x1000; reg[0x21] = 0x0000
5. salva reg[0x39], reg[0x16]; reg[0x39] &= ~0x0002; reg[0x16] &= 0x7F7F
   *(ipotesi: il driver usa una copia "ombra" dei registri, qui approssimata con il valore letto)*

La chiusura (0x602) ripristina i valori salvati.

## 5. Transazione con il microcontrollore (cmd 0x603, `0x176EB`)

1. **Invio comando** (se N > 0): byte I²C `0xC2` con flag 2 (START+indirizzo),
   poi ciascun byte del comando con flag 0, poi STOP.
2. **Attesa risposta**: fino a 5 volte: attendi
   `((M >> 9) * k + 1)` ms *(k = parametro di latenza, ipotesi)*, leggi reg[0x02];
   se il bit `0x4000` è alto → scrivi reg[0x02] = valore & 0xBFFF e prosegui.
   Se non arriva mai → errore `0x2504` (timeout).
3. **Lettura dati** (se M > 0, M arrotondato a pari) — `0x17CF4`:
   1. salva reg[0x3C], reg[0x3D], reg[0x3E]
   2. reg[0x3C] = 0x0A05
   3. reg[0x00] |= 0x0002 ; attendi ~5 ms ; reg[0x00] &= ~0x0002 (reset FIFO)
   4. reg[0x3E] = (M >> 17) & 0x1F ; reg[0x3D] = (M >> 1) & 0xFFFF ;
      reg[0x3C] = 0x0A05 (0x8A05 in una variante)
   5. seleziona l'alternate setting in base a M:
      ≤0xBF→14, ≤0xFF→13, ≤0x13F→12, ≤0x17F→11, ≤0x1BF→10, ≤0x1FF→9, ≤0x23F→8, altrimenti 3
      (se fallisce prova 8, 12, 13, 14, 15, 16)
   6. ricevi M byte dall'**endpoint isocrono** di ingresso
   7. ripristina i registri salvati

## 6. Comandi del microcontrollore (da `Wbcgofsd.dll`)

Formato: primo byte = codice operazione, seguito da argomenti.

| Op | Byte inviati | Byte letti | Significato |
|---|---|---|---|
| 0x0D | `0D 00 00` | 0 | preparazione (inviato prima di elenco e cancellazione) |
| 0x07 | `07 01 <percorso>\0` | 0x20000 | **elenco directory** (percorso predefinito `/`) |
| 0x11 | `11 00 00` | 0x200 | **stato memoria**: parole @+2, +4, +6 (spazio = w[1]-w[2]; w[3] = ?) |
| 0x01 | `01 <nome>\0` | 0x200 | **apri file** |
| 0x03 | `03 <len lo> <len hi>` | len (≤ 0xC000) | **leggi blocco** del file aperto |
| 0x05 | `05 00 00` | 0 | chiudi file |
| 0x06 | `0D 00 00`, poi `06 <nome>\0` | 0x4000 | **cancella file** ⚠ (risposta non usata dal driver) |
| 0x0B, 0x08 | `0B 00 03` (legge 0x200), poi `08 00 00` | — | probabilmente **cancella tutto / formatta** ⚠ — non usare nei test |

Se la risposta è `0x2504`/`0x2525`/`0x2505` il driver ripete solo la lettura.

### 6.1 Voci di directory (32 byte)

| Offset | Tipo | Contenuto |
|---|---|---|
| 0x00 | char[16] | nome file |
| 0x10 | u32 | dimensione in byte |
| 0x14 | u16 | *(data/ora?)* |
| 0x16 | u16 | *(data/ora?)* |
| 0x18 | u16 | *(?)* |

- La prima voce indica il numero di voci: `dimensione / 32`.
- Primo byte del nome `0x00` o `0xFF` = fine; `0xE5` = voce cancellata (stile FAT);
  sono valide solo voci che iniziano con `.`, `A`–`z` o `0`–`9`.

### 6.2 Scaricare un file

```
01 <nome>\0          → leggi 0x200
ripeti: 03 <n lo> <n hi> → leggi n byte (n = min(rimanenti, 0xC000))
05 00 00
```
Nota: se `dimensione % 512 == 1` il driver legge un byte in meno.
Il contenuto è probabilmente JPEG (o JPEG senza tabelle, da completare) — da verificare.

## 7. Correzioni rispetto all'analisi statica

- §5.3: l'ultima scrittura di reg[0x3C] è **0x8A05** (bit 15 = avvio trasferimento):
  nella transazione 0x603 il driver passa flag=1 a `0x17CF4`. Con 0x0A05 arrivano
  solo pacchetti vuoti.
- La codifica I²C di §3.1 coincide con quella del driver Linux gspca (`w9968cf_i2c_w`).

## 8. Comportamento osservato sull'hardware

- **Endpoint isocrono 0x81**, alternate setting 1..16 con pacchetti da 1023 a 63 byte
  (passo 64). Con controller xHCI serve una piccola pausa tra le scritture FSB
  (gspca usa 150 µs, `wcgo` 1 ms).
- **Il ponte ripete ciclicamente il buffer**: dopo n byte ricomincia da capo. Un
  pacchetto di lunghezza 0 segna il confine: i dati validi sono quelli che seguono il
  primo pacchetto vuoto. Per letture ≤ 1 pacchetto si alternano pacchetto pieno e vuoto.
- **Segnale "pronto"** (reg[0x02] bit 0x4000): può essere già alto prima del comando
  (va azzerato prima di inviare). I comandi senza risposta dati (0x0D, 0x05) non lo
  alzano mai: è normale, il driver originale ignora quel timeout.
- **Blocchi persi**: se si interroga reg[0x02] troppo spesso mentre il microcontrollore
  copia i dati nella memoria del ponte, interi blocchi da 512 byte non vengono scritti
  (restano i dati del comando precedente). Rimedio: attendere ~10 ms per blocco da 512
  byte prima di controllare, poi ogni 50 ms. Anche il driver originale riscarica e
  confronta i file per accorgersene.
- **Stato memoria (op 0x11)**: parole a 16 bit, unità di **8 KB**. Prima/dopo aver
  cancellato un file da 17 KB: `2000 0200 0030 0012 0055` → `2000 0200 0030 0015 0054`.
  Quindi w1 = blocchi totali (512 = 4 MB), w3 = blocchi liberi, w4 = numero di file;
  seconda conferma con un file da 44 KB (6 blocchi): liberi 21 → 27, file 84 → 83;
  w2 (48) sembrano blocchi di sistema: 442 blocchi occupati dai file + 48 + 21 liberi + 1 = 512.
- **Cancellazione (op 0x06) verificata**: `0D`, poi `06 0008.jpg\0` con lettura di 0x4000
  byte; il file sparisce dall'elenco, gli altri restano intatti (riscaricati identici).
- **Directory**: 87 voci nella radice della fotocamera di prova (`.`, `..` e 85 JPEG, nomi
  tipo `0004.jpg`, `0038_000.jpg` per le raffiche). Campi: +0x14 = 0, +0x16 = indice
  progressivo (blocco iniziale?), +0x18 = stesso valore che compare nella coda `CTID`
  del file (checksum? non è somma né CRC comuni), +0x1A..0x1F = 0xFF.

## 9. Formato delle foto

JPEG baseline 640×480, YCbCr 4:2:0, con particolarità Creative:
- commento `FF FE` con `CTPOPC…`, tabelle di quantizzazione e Huffman standard, `FF DD` (DRI = 0);
- **tre scansioni non interlacciate** (una per componente, `Ns = 1`);
- nelle intestazioni SOS il campo **Se vale 0xFF invece di 0x3F**: molti decoder lo
  rifiutano. Sostituendolo con 0x3F il file diventa un JPEG standard;
- coda: `FF D9` + `"CTID"` + 2 byte (= campo +0x18 della voce di directory) + `FF D9`;
- **file di lunghezza dispari**: la fotocamera non trasmette l'ultimo byte (`D9`); al suo
  posto arriva sempre lo stesso valore vecchio. Va ripristinato a `D9`;
- alcune foto hanno un `FF D9` anche a metà, tra due scansioni (es. `0050_001.jpg`): è
  già così nella memoria della fotocamera e i decoder lo tollerano.

Risultato sulla fotocamera di prova: 85 foto su 85 scaricate e decodificate (circa 3 s a foto).

## 10. Prossimi passi

1. Capire i campi dello stato memoria e della directory (data dello scatto?).
2. Libreria in C (libusb) per un programma multipiattaforma, oppure impacchettare `wcgo`.
3. Webcam: flusso video (vedi gspca `w996Xcf.c` + `ov519.c`), poi fotocamera virtuale.

## 11. Modalità webcam (video dal vivo)

Verificata il 2026-12-03 con `wcgo snap` e la finestra di `wcgo-gui` (versione Rust).

- **Sensore**: OmniVision **OV7610** (I²C 0x42; ID 0x7F/0xA2 nei registri 0x1C/0x1D,
  COM I (0x29) & 3 = 3). Si legge col bus seriale "bit-banged" su reg[0x01]
  (SDE=0x10, SDA=0x02, SCL=0x01; lettura SDA = bit 0x08), si scrive col bus veloce.
- **Riferimento**: sequenze del driver Linux gspca (`w996Xcf.c`, `ov519.c`), con tre
  correzioni necessarie su questa fotocamera:
  1. **reg[0x03] = 0x4A5D** (valore del driver Creative), non 0x405D: con 0x405D il ponte
     non riceve pixel (ogni fotogramma è grigio uniforme Y=16, anche con le barre di test).
  2. **Memoria di 512 K parole (1 MB)**: gli indirizzi dei buffer (reg 0x20–0x35, in
     parole da 16 bit) devono restare sotto 0x80000; la disposizione di gspca arriva a
     1,2 M parole, si sovrappone e il buffer JPEG sovrascrive i piani colore (bande
     colorate, immagini tagliate). Disposizione usata: due set di piani Y/U/V 4:2:0
     della dimensione effettiva (doppio buffer, reg 0x16 bit 0x0080), poi il buffer JPEG
     fino alla fine della memoria (124 KB a 640×480).
     **Il doppio buffer è indispensabile**: senza, la cattura del fotogramma successivo
     riscrive i piani colore mentre il codificatore li sta ancora leggendo, e parte
     dell'immagine resta senza colore (più veloce è il sensore, più righe perse).
  3. **Finestra di ritaglio**: inizio x = 148, y = 35. I pixel validi della riga vanno
     da circa 148 a 790: gspca usa 320 (un quarto destro di dati spazzatura); con 160 le
     ultime ~9 colonne a 640×480 erano righe verticali colorate.
  4. **Registro sensore 0x20 = 0x38** (valore Creative; gspca 0x1C): con 0x1C le colonne
     pari e dispari differiscono di ~15 livelli di luminanza, cioè sottili righe
     verticali a piena risoluzione.
- **Formati**: fino a 176×144 UYVY non compresso (pacchetto vuoto = fine fotogramma);
  sopra, JPEG del codificatore del ponte: SOI, SOF, DRI, poi **una scansione per
  componente** e Se=0xFF, cioè lo stesso formato delle foto in memoria. Mancano DQT e
  DHT: si aggiungono le stesse tabelle delle foto (che vengono anche caricate nel
  codificatore: reg 0x39=0x10, reg 0x40–0x5F luminanza, 0x60–0x7F crominanza, poi
  reg 0x39=0x13). Un fotogramma inizia con un pacchetto che comincia con FF D8.
- **Fotogrammi incompleti in UYVY** (176×144): alcuni arrivano con righe intere al
  livello di nero del ponte (luminanza esattamente 16): vengono scartati se contengono
  anche una sola riga così (dopo 8 di fila si consegnano comunque, per scene buie).
- **Fotogrammi vuoti**: in JPEG circa metà dei fotogrammi esce quasi vuota (~6 KB contro
  ~57 KB a 640×480, schema "vuoto, vuoto, buono, buono"): vengono scartati. Un fotogramma
  non può mai superare la dimensione non compressa: se succede è perché manca un SOI, e
  va scartato (all'avvio può arrivare un blocco di diversi MB). Risultato: circa
  10–12 fps a 320×240 e 352×288, 4–5 fps a 640×480.
- reg[0x01]: all'accensione vale 0x0300; i bit alti vengono conservati.
