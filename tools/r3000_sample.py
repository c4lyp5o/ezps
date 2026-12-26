#!/usr/bin/env python3
"""Cut a sample of the SingleStepTests R3000 vectors for tests/data.

    tools/r3000_sample.py <the suite's v1 folder> tests/data/r3000_sample.bin
"""
import glob
import os
import struct
import sys

CASES = 20

out = b""
for path in sorted(glob.glob(os.path.join(sys.argv[1], "*.json.bin"))):
    data = open(path, "rb").read()
    at = 4
    for _ in range(CASES):
        # A name, two words, two states of 43 words, then the accesses.
        at += 51 + 8 + 2 * 43 * 4
        at += 4 + 24 * struct.unpack_from("<I", data, at)[0]
    block = struct.pack("<I", CASES) + data[4:at]
    name = os.path.basename(path).split(".")[0]
    out += name.ljust(8).encode() + struct.pack("<I", len(block)) + block
open(sys.argv[2], "wb").write(out)
print(len(out), "bytes")
