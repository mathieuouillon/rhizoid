#!/usr/bin/env python3
"""Test 19: a real file larger than 2 GB (spec §2.1, §2.2, §7.3), read without ROOT.

  large_file_writer.C writes ~2.2 GB: an uncompressed TTree, then a TObjString and a TH1F after it. The file is
  memory-mapped, never loaded, and deleted at the end (pass --keep to keep it).

  Checks: the header uses the large layout (fVersion >= 1 000 000, fUnits = 8, 8-byte fields); fEND > 2^31;
  the keys of objects written once the file is past 2 GB use version 1004 with 8-byte seeks and decode; the top directory
  record and keys list are read; baskets beyond 2^31 are located through 64-bit fBasketSeek and their entries
  have the written values.

    python3 format/tests/verify_large_file.py [--keep]
"""

import mmap
import os
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
import roottree as rt  # noqa: E402
from verify_corpus import walk_dirs  # noqa: E402

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def main():
    os.makedirs(BUILD, exist_ok=True)
    path = os.path.join(BUILD, "large_file.root")
    if not os.path.exists(path):
        r = subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "large_file_writer.C")}+("{path}")'],
                           capture_output=True, text=True, cwd=HERE)
        print("   " + next((l for l in r.stdout.splitlines() if l.startswith("END")), r.stderr[-300:]))
    size = os.path.getsize(path)
    with open(path, "rb") as fh:
        data = mmap.mmap(fh.fileno(), 0, access=mmap.ACCESS_READ)
        hdr = rl.parse_file_header(data)
        check(f"large header layout: fVersion {hdr.version}, fUnits {hdr.units}, fEND {hdr.end} = file size",
              hdr.large and hdr.version >= 1_000_000 and hdr.units == 8 and hdr.end == size and size > 2 ** 31)
        top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
        keys = []
        walk_dirs(data, rl, ref, top.seek_keys, "", keys, [])
        byname = {}
        for n, k in keys:  # the highest cycle of each name (the tree has auto-save cycles)
            if n not in byname or k.cycle > byname[n].cycle:
                byname[n] = k
        check(f"keys list at {top.seek_keys} (> 2^31: {top.seek_keys > 2 ** 31}) lists the tree and the late "
              f"objects", {"big", "late_string", "late_hist"} <= set(byname))
        sk, sb = ref.read_key_buffer(data, hdr.seek_info)
        si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
        codec = ro.Codec(ro.streamer_infos(si))
        for name in ("late_string", "late_hist"):
            k = byname[name]
            kh, kb = ref.read_key_buffer(data, k.seek_key)
            obj, notes = ro.read_key_object(codec, kb, kh.keylen, k.class_name)
            same = ro.write_key_object(codec, obj, kh.keylen) == kb[kh.keylen:]
            # TKey uses the 1000+ form when the file's END is past 2e9 at creation, wherever the key lands: ROOT
            # reuses free segments, so objects written last can sit far below 2 GB (spec §2.2, §2.6)
            check(f"{name}: written after 2 GB of data, placed at {k.seek_key} (a reused free segment: "
                  f"{k.seek_key < 2_000_000_000}), key version {kh.version}, decodes and re-encodes",
                  kh.version > 1000 and same and not notes)
        s = ro.read_key_object(codec, ref.read_key_buffer(data, byname["late_string"].seek_key)[1],
                               byname["late_string"].keylen, "TObjString")[0]
        check("the late TObjString's value", s["fString"] == "written after 2 GB", s["fString"])
        kh, kb = ref.read_key_buffer(data, byname["big"].seek_key)
        tree, _ = ro.read_key_object(codec, kb, kh.keylen, "TTree")
        R = rt.TreeReader(data, codec, tree)
        br = R.find("v")
        b = br.b
        far = [i for i in range(b["fWriteBasket"]) if b["fBasketSeek"][i] > 2 ** 31]
        check(f"{len(far)} of {b['fWriteBasket']} baskets of 'v' lie beyond 2^31", len(far) > 0)
        i = far[-1]
        key, bhdr, buf, offs = ref.read_basket(data, b["fBasketSeek"][i])
        first = b["fBasketEntry"][i]
        nev = bhdr["fNevBuf"]
        ok = True
        for j in (0, nev - 1):
            e = first + j
            vals = struct.unpack_from(">1000f", buf, key.keylen + j * 4000)
            ok &= all(vals[k] == 0.5 * k + e % 1000 for k in (0, 1, 999))
        check(f"entries {first} and {first + nev - 1} (basket at {b['fBasketSeek'][i]}) hold the written values",
              ok and key.version > 1000)
        check(f"tree entries: {tree['fEntries']}", tree["fEntries"] == 550000)
        data.close()
    if "--keep" not in sys.argv:
        os.remove(path)
        print("   (2.2 GB test file deleted)")
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
