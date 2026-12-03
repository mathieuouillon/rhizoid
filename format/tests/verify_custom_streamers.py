#!/usr/bin/env python3
"""Test 14: classes with hand-written Streamers and TStreamerLoop members (spec §6.4, A.2).

  A. ROOT writes TMatrixTSym<double/float> (small and heap-allocated), a TCanvas with sub-pads, TSpline3/5,
     TH2Poly and TPie. Every key must decode completely (no opaque part) and re-encode byte-identically.
  B. The decoded symmetric matrices equal ROOT's values (upper triangle mirrored).
  C. The re-encoded objects, written into a new file, are read by ROOT with the same contents.

    python3 format/tests/verify_custom_streamers.py
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
from verify_corpus import walk_dirs  # noqa: E402

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def dump(path):
    macro = os.path.join(HERE, "custom_streamers_writer.C")
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'.L {macro}', "-e", f'custom_streamers_dump("{path}")'],
                       capture_output=True, text=True)
    lines = [l for l in r.stdout.splitlines() if l.split(" ")[0] in ("MATRIX", "CANVAS", "PAD1", "SPLINE3", "POLY",
                                                                        "PIE")]
    noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
    return lines, noise


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "custom_streamers.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "custom_streamers_writer.C")}("{src}")'],
                   check=True, capture_output=True)
    data = open(src, "rb").read()
    hdr = rl.parse_file_header(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    codec = ro.Codec(ro.streamer_infos(si))
    top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    keys = []
    walk_dirs(data, rl, ref, top.seek_keys, "", keys, [])

    print("== A. Decode completely, re-encode byte-identically")
    decoded = {}
    for name, k in keys:
        kh, kb = ref.read_key_buffer(data, k.seek_key)
        obj, notes = ro.read_key_object(codec, kb, kh.keylen, k.class_name)
        same = ro.write_key_object(codec, obj, kh.keylen) == kb[kh.keylen:]
        check(f"{name} ({k.class_name}): no opaque part, byte-identical", same and not notes, "; ".join(notes)[:200])
        decoded[name] = (k, obj)

    print("\n== B. Symmetric matrices equal ROOT's values")
    root_lines, noise = dump(src)
    for name in ("msym_d", "msym_f", "msym_big"):
        k, m = decoded[name]
        n = m["TMatrixTBase"]["fNrows"]
        full = [[0.0] * n for _ in range(n)]
        for i, row in enumerate(m["upper"]):
            for dj, v in enumerate(row):
                full[i][i + dj] = full[i + dj][i] = v
        mine = f"MATRIX {name} {n}" + "".join(f" {v:g}" for r in full for v in r)
        theirs = next((l for l in root_lines if l.startswith(f"MATRIX {name} ")), "")
        check(f"{name}: {n}x{n} values equal ROOT's", mine == theirs, f"{mine[:80]} vs {theirs[:80]}")

    print("\n== C. Re-encoded objects read by ROOT")
    out = os.path.join(BUILD, "custom_streamers_rewritten.root")
    fb = ref.FileBuilder(out, compress=101)
    for name, (k, obj) in decoded.items():
        keylen = fb.keylen_for(k.class_name, name, k.title)
        fb.add_key(k.class_name, name, k.title, ro.write_key_object(codec, obj, keylen))
    fb.close(sb[sk.keylen:])
    again, noise2 = dump(out)
    check("ROOT reads the rewritten file with the same contents and no warnings",
          again == root_lines and not noise2 and len(root_lines) == 8,
          f"{len(again)} vs {len(root_lines)} lines; {' '.join(noise2)[:200]}")
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
