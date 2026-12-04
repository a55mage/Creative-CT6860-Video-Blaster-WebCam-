"""List register / sensor writes with constant arguments inside a function of WbcgoVid.sys.

Usage: python -I regcalls.py <listing.s> <start_addr_hex> [end_addr_hex]
Prints, in order, calls to the known helpers with the pushed constants:
  14E83 reg_w(ctx, reg, val)   14E54 reg_r(ctx, reg, buf)
  1500B sensor_w(ctx, reg, val) 14EAC fsb_w   14EE2 i2c_byte(ctx, byte, flag)
and other calls (address only).
"""
import re
import sys

HELPERS = {"00014E83": "reg_w", "00014E54": "reg_r", "0001500B": "sensor_w",
           "00014EAC": "fsb_w", "00014EE2": "i2c_byte", "00017249": "delay_us"}

path, start = sys.argv[1], int(sys.argv[2], 16)
end = int(sys.argv[3], 16) if len(sys.argv) > 3 else None
pushes = []
for line in open(path, encoding="utf-8", errors="replace"):
    m = re.match(r"([0-9A-F]{8}): (\S+)\s*(.*)", line.strip())
    if not m:
        continue
    addr = int(m.group(1), 16)
    if addr < start:
        continue
    if end is not None and addr >= end:
        break
    op, arg = m.group(2), m.group(3)
    if end is None and op == "ret" and addr > start:
        print(f"{addr:08X} ret")
        break
    if op == "push":
        pushes.append(arg)
        continue
    if op == "call":
        target = arg.strip()
        name = HELPERS.get(target)
        args = list(reversed(pushes[-3:]))  # stdcall: last push = first argument
        if name in ("reg_w", "sensor_w") and len(args) >= 3:
            print(f"{addr:08X} {name}(reg={args[1]}, val={args[2]})")
        elif name == "reg_r" and len(args) >= 2:
            print(f"{addr:08X} reg_r(reg={args[1]})")
        elif name == "delay_us":
            print(f"{addr:08X} delay({pushes[-1] if pushes else '?'} us)")
        elif name:
            print(f"{addr:08X} {name}({', '.join(args[1:])})")
        else:
            print(f"{addr:08X} call {target}")
        pushes = []
