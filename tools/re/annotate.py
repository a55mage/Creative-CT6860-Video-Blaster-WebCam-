"""Annotate dumpbin /disasm output with import names and exported symbols.

Usage: python -I annotate.py <file.hdr.txt> <file.asm> <out.asm>
<file.hdr.txt> = dumpbin /headers /imports /exports output.
"""
import re
import sys

hdr_path, asm_path, out_path = sys.argv[1:4]
hdr = open(hdr_path, encoding="utf-8", errors="replace").read()

image_base = int(re.search(r"([0-9A-F]+) image base", hdr).group(1), 16)
names = {}

# Imports: "<DLL>\n  <IAT addr> Import Address Table ... then lines '  hint name'"
for m in re.finditer(r"\n\s{4}(\S+\.(?:dll|DLL|sys|SYS|exe|EXE))\s*\n\s+([0-9A-F]+) Import Address Table"
                     r".*?Index of first forwarder reference\s*\n\n(.*?)\n\n", hdr, re.S):
    dll, iat, body = m.group(1), int(m.group(2), 16), m.group(3)
    for i, line in enumerate(l for l in body.splitlines() if l.strip()):
        parts = line.split()
        sym = parts[-1] if len(parts) > 1 else parts[0]
        names[iat + 4 * i] = f"{dll.split('.')[0]}!{sym}"

# Exports
for m in re.finditer(r"^\s+\d+\s+[0-9A-F]+\s+([0-9A-F]{8})\s+(\S+)", hdr, re.M):
    names[image_base + int(m.group(1), 16)] = "EXPORT " + m.group(2)

def sub(m):
    addr = int(m.group(1), 16)
    return m.group(0) + (f"  ; {names[addr]}" if addr in names else "")

with open(asm_path, encoding="utf-8", errors="replace") as fi, open(out_path, "w", encoding="utf-8") as fo:
    for line in fi:
        line = line.rstrip("\n")
        hit = re.search(r"\[([0-9A-F]{8})h\]", line)
        if hit and int(hit.group(1), 16) in names:
            line += f"   ; {names[int(hit.group(1), 16)]}"
        lead = re.match(r"\s*([0-9A-F]{8}):", line)
        if lead and int(lead.group(1), 16) in names and names[int(lead.group(1), 16)].startswith("EXPORT"):
            fo.write(f"\n;==== {names[int(lead.group(1), 16)]} ====\n")
        fo.write(line + "\n")
print(f"{len(names)} symbols")
