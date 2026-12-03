"""Prints the values `tests/custom_streamers.rs` checks in KM3NeT's files,
read by uproot with the layouts of KM3NeT's own readers (km3io's
`online.py`, KM3io.jl's `online.jl`), independently of rhizoid. Usage:

    python uproot_km3net.py DIR

with DIR holding `uproot-issue407.root` and
`uproot-issue433-splitlevel2.root` (scikit-hep-testdata). What it prints is
`uproot_km3net.expected`, which CI compares it with.
"""

import os
import struct
import sys

import numpy as np
import uproot

DIR = sys.argv[1]
JAG = uproot.interpretation.jagged.AsJagged


def isum(a):
    return int(np.asarray(a).astype(np.int64).sum())


f = uproot.open(os.path.join(DIR, "uproot-issue407.root"))
t = f["KM3NET_EVENT"]
# A key hit: dom_id, channel, tdc (little-endian), tot; behind a header and
# a count of 10 bytes.
snap = t["snapshotHits"].array(
    JAG(
        uproot.AsDtype([("id", ">i4"), ("pmt", "u1"), ("tdc", "<u4"), ("tot", "u1")]),
        header_bytes=10,
    ),
    library="np",
)
trig = t["triggeredHits"].array(
    JAG(
        uproot.AsDtype(
            [
                ("id", ">i4"),
                ("pmt", "u1"),
                ("tdc", "<u4"),
                ("tot", "u1"),
                ("cnt", ">u4"),
                ("vers", ">u2"),
                ("trigger_mask", ">u8"),
            ]
        ),
        header_bytes=10,
    ),
    library="np",
)
for e, (s, g) in enumerate(zip(snap, trig)):
    print(
        f"event {e}: snapshot {len(s)} id {isum(s['id'])} tdc {isum(s['tdc'])} "
        f"tot {isum(s['tot'])} pmt {isum(s['pmt'])}; "
        f"triggered {len(g)} tdc {isum(g['tdc'])} mask {isum(g['trigger_mask'])}"
    )
pre = t["KM3NETDAQ::JDAQPreamble"].array(
    uproot.AsDtype([("length", ">i4"), ("type", ">i4")]), library="np"
)
print("preamble lengths", pre["length"].tolist(), "types", pre["type"].tolist())

frames = f["KM3NET_SUMMARYSLICE"]["vector<KM3NETDAQ::JDAQSummaryFrame>"].array(
    JAG(
        uproot.AsDtype(
            [("id", ">i4")]
            + [(n, ">i4") for n in ("daq", "status", "fifo", "status_3", "status_4")]
            + [(f"r{c}", "u1") for c in range(31)]
        ),
        header_bytes=10,
    ),
    library="np",
)
for e, x in enumerate(frames):
    rates = sum(isum(x[f"r{c}"]) for c in range(31))
    print(f"summary slice {e}: frames {len(x)} id {isum(x['id'])} rates {rates}")


def superframes(data):
    """Hits of a member-wise `vector<JDAQSuperFrame>` entry (KM3io.jl)."""
    p = 4
    (version,) = struct.unpack(">H", data[p : p + 2])
    assert version & 0x4000, "member-wise"
    p += 4
    (n,) = struct.unpack(">i", data[p : p + 4])
    p += 4 + 4 * n * 2 + 10 * n + 12 * n + 14 * n + 4 * n + 4 * n * 5
    hits = sum(struct.unpack(f">{n}i", data[p : p + 4 * n]))
    p += 4 * n + 6
    tdc = tot = 0
    for _ in range(hits):
        tdc += struct.unpack("<I", data[p + 1 : p + 5])[0]
        tot += data[p + 5]
        p += 6
    assert p == len(data)
    return hits, tdc, tot


def entries(branch):
    for i in range(branch.num_baskets):
        b = branch.basket(i)
        data, offsets = bytes(b.data), b.byte_offsets
        for e in range(len(offsets) - 1):
            yield data[offsets[e] : offsets[e + 1]]


for e, data in enumerate(entries(f["KM3NET_TIMESLICE"]["vector<KM3NETDAQ::JDAQSuperFrame>"])):
    print("timeslice %d: hits %d tdc %d tot %d" % ((e,) + superframes(data)))

# Split: the hits of all frames of an entry behind one header.
buffers = f["KM3NET_TIMESLICE_L1"]["vector<KM3NETDAQ::JDAQSuperFrame>.buffer"]
for e, data in enumerate(entries(buffers)):
    hits = data[6:]
    assert len(hits) % 6 == 0, "whole hits"
    tdc = sum(struct.unpack("<I", hits[i + 1 : i + 5])[0] for i in range(0, len(hits), 6))
    print(f"L1 timeslice {e}: hits {len(hits) // 6} tdc {tdc}")

# A base of the frames, split: its members, frame after frame.
for e, data in enumerate(
    entries(f["KM3NET_TIMESLICE_L1"]["vector<KM3NETDAQ::JDAQSuperFrame>.KM3NETDAQ::JDAQPreamble"])
):
    n = len(data) // 18  # length, type, and a TObject of 10 bytes
    lengths = struct.unpack(f">{n}i", data[: 4 * n])
    types = struct.unpack(f">{n}i", data[4 * n : 8 * n])
    print(f"L1 preambles {e}: frames {n} first lengths {list(lengths[:2])} types {set(types)}")
    break

g = uproot.open(os.path.join(DIR, "uproot-issue433-splitlevel2.root"))
for e, data in enumerate(entries(g["KM3NET_TIMESLICE_L0"]["vector<KM3NETDAQ::JDAQSuperFrame>"])):
    print("433 L0 timeslice %d: hits %d tdc %d tot %d" % ((e,) + superframes(data)))
