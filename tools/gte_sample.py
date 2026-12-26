#!/usr/bin/env python3
"""Turn the gte-fuzz log of ps1-tests (MIT), made on a console, into a fixture.

    tools/gte_sample.py gte_valid_0xc0ffee_50.log tests/data/gte_console.bin

Each case is 129 words: the 64 registers before, the command, and after. A command
of 0 means that nothing ran.
"""
import re
import struct
import sys

out = b""
before, after, op = [], [], None
for line in open(sys.argv[1]):
    if m := re.match(r"([<>]) r\[\d+\] = 0x([0-9a-f]+)", line):
        (before if m[1] == ">" else after).append(int(m[2], 16))
    elif m := re.match(r"GTE 0x(\w+) \S+ \(sf=(\d), lm=(\d), tx=(\d), vx=(\d), mx=(\d)\)", line):
        sf, lm, tx, vx, mx = (int(m[i]) for i in range(2, 7))
        op = 0x4A000000 | sf << 19 | mx << 17 | vx << 15 | tx << 13 | lm << 10 | int(m[1], 16)
    elif "GTE 0x40 ---" in line:
        op = 0  # The last group writes the registers and runs nothing.
    if len(after) == 64:
        assert len(before) == 64
        out += struct.pack("<129I", *before, op, *after)
        before, after = [], []
open(sys.argv[2], "wb").write(out)
print(len(out) // 516, "cases")
