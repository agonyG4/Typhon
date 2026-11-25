#!/usr/bin/env python3
"""Copy a perf.data that `perf record` is still writing into a readable file.

perf only finalises the header (data.size, feature sections) when it exits.
For a session recorded by typhon-perf-wrap.sh that is the end of the whole
compositor session, so the bench reads a copy instead: data.size is set to
everything written so far and the feature bitmap is cleared (the feature
sections do not exist yet). perf report then reads the samples normally;
the copy only loses header metadata such as the build-id and CPU topology.

    perf_live_snapshot.py <live.perf.data> <snapshot.perf.data>
"""
import os
import shutil
import struct
import sys

HEADER_DATA_SIZE = 48   # magic, size, attr_size, attrs{off,size}, data.offset
HEADER_DATA_OFFSET = 40
HEADER_FEATURES = 72    # after attrs, data, event_types sections
FEATURE_BYTES = 32


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    src, dst = sys.argv[1], sys.argv[2]
    shutil.copyfile(src, dst)
    size = os.path.getsize(dst)
    with open(dst, "r+b") as f:
        if f.read(8) != b"PERFILE2":
            print(f"{src}: not a perf.data v2 file", file=sys.stderr)
            return 1
        f.seek(HEADER_DATA_OFFSET)
        (data_offset,) = struct.unpack("<Q", f.read(8))
        f.seek(HEADER_DATA_SIZE)
        f.write(struct.pack("<Q", size - data_offset))
        f.seek(HEADER_FEATURES)
        f.write(bytes(FEATURE_BYTES))
    return 0


if __name__ == "__main__":
    sys.exit(main())
