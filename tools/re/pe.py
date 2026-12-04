"""Minimal PE helper (no deps). python -I pe.py <file> str <va>... | dword <va> [count] | strings"""
import re
import struct
import sys


class PE:
    def __init__(self, path):
        self.b = open(path, "rb").read()
        pe = struct.unpack_from("<I", self.b, 0x3C)[0]
        nsec = struct.unpack_from("<H", self.b, pe + 6)[0]
        optsz = struct.unpack_from("<H", self.b, pe + 20)[0]
        self.base = struct.unpack_from("<I", self.b, pe + 24 + 28)[0]
        self.secs = []
        off = pe + 24 + optsz
        for i in range(nsec):
            name = self.b[off:off + 8].rstrip(b"\0").decode()
            vsz, va, rsz, raw = struct.unpack_from("<IIII", self.b, off + 8)
            self.secs.append((name, va, max(vsz, rsz), raw))
            off += 40

    def off(self, va):
        rva = va - self.base
        for name, sva, sz, raw in self.secs:
            if sva <= rva < sva + sz:
                return raw + rva - sva
        raise ValueError(hex(va))

    def cstr(self, va):
        o = self.off(va)
        if self.b[o + 1] == 0 and self.b[o] != 0:  # utf-16
            e = o
            while self.b[e:e + 2] != b"\0\0":
                e += 2
            return "L" + repr(self.b[o:e].decode("utf-16le"))
        e = self.b.index(b"\0", o)
        return repr(self.b[o:e].decode("latin-1"))

    def dwords(self, va, n):
        return struct.unpack_from(f"<{n}I", self.b, self.off(va))


if __name__ == "__main__":
    p = PE(sys.argv[1])
    cmd = sys.argv[2]
    if cmd == "str":
        for a in sys.argv[3:]:
            print(a, p.cstr(int(a, 16)))
    elif cmd == "dword":
        va, n = int(sys.argv[3], 16), int(sys.argv[4]) if len(sys.argv) > 4 else 1
        for i, d in enumerate(p.dwords(va, n)):
            print(f"{va + 4 * i:08X}: {d:08X}")
    elif cmd == "bytes":
        va, n = int(sys.argv[3], 16), int(sys.argv[4])
        o = p.off(va)
        print(p.b[o:o + n].hex(" "))
