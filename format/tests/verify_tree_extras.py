#!/usr/bin/env python3
"""Test 17: tree index, entry lists and chains (spec §7.6), decoded without ROOT.

  tree_extras_writer.C writes a TTree with a TTreeIndex (major run, minor event), three TEntryLists (sparse list
  blocks, dense bit blocks, several 64000-entry blocks) and a TChain. Every key must decode completely and
  re-encode byte-identically; the index lookups and the entry-list contents computed with the spec's rules must
  equal ROOT's GetEntryNumberWithIndex / TEntryList::GetEntry; the chain's file list must equal ROOT's.

    python3 format/tests/verify_tree_extras.py
"""

import bisect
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
BLOCK = 64000  # TEntryListBlock::kBlockSize (4000 UInt16) x 16 bits


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def index_lookup(idx, major, minor):
    """TTreeIndex: pairs (major, minor) sorted lexicographically; the entry is fIndex at the match, else -1."""
    pairs = list(zip(idx["fIndexValues"], idx["fIndexValuesMinor"]))
    pos = bisect.bisect_left(pairs, (major, minor))
    return idx["fIndex"][pos] if pos < len(pairs) and pairs[pos] == (major, minor) else -1


def block_entries(blk):
    """Entries of one TEntryListBlock, relative to its block start."""
    ind = blk["fIndices"]
    n_passed, typ, passing = blk["fNPassed"], blk["fType"], blk["fPassing"]
    if typ == 0:  # bits: entry 16*i + j is in the list if bit j of fIndices[i] is set
        out = [16 * i + j for i, w in enumerate(ind) for j in range(16) if w >> j & 1]
    elif passing:  # list of the entries in the list
        out = list(ind[:n_passed])
    else:  # list of the entries NOT in the list
        excluded = set(ind[:n_passed])
        out = [e for e in range(BLOCK) if e not in excluded][:n_passed]
    return out


def list_entries(el):
    out = []
    blocks = [b for b in el["fBlocks"]["items"]] if el["fBlocks"] else []
    for b in blocks:
        if isinstance(b, ro.Obj):
            # the block number is its index in fBlocks: blocks cover consecutive 64000-entry ranges
            pass
    for k, b in enumerate(blocks):
        if isinstance(b, ro.Obj):
            out += [k * BLOCK + e for e in block_entries(b)]
    return out


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "tree_extras.root")
    macro = os.path.join(HERE, "tree_extras_writer.C")
    subprocess.run(["root", "-l", "-b", "-q", f'{macro}("{src}")'], check=True, capture_output=True)
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f".L {macro}", "-e", f'tree_extras_dump("{src}")'],
                       capture_output=True, text=True)
    root_lines = [l for l in r.stdout.splitlines() if l.split(" ")[0] in ("INDEX", "LIST", "CHAIN")]
    data = open(src, "rb").read()
    hdr = rl.parse_file_header(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    codec = ro.Codec(ro.streamer_infos(si))
    top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    keys = []
    walk_dirs(data, rl, ref, top.seek_keys, "", keys, [])
    objs = {}
    print("== Decode completely, re-encode byte-identically")
    for name, k in keys:
        kh, kb = ref.read_key_buffer(data, k.seek_key)
        obj, notes = ro.read_key_object(codec, kb, kh.keylen, k.class_name)
        same = ro.write_key_object(codec, obj, kh.keylen) == kb[kh.keylen:]
        check(f"{name} ({k.class_name})", same and not notes, "; ".join(notes)[:200])
        objs[name] = obj

    print("\n== Index lookups, entry lists and chain equal ROOT's")
    mine = []
    idx = objs["indexed"]["fTreeIndex"]
    for run in range(4):
        for ev in (1000, 993, 986, 979, 300, 727):
            mine.append(f"INDEX {run} {ev} {index_lookup(idx, run, ev)}")
    for n in ("sparse", "dense", "multi"):
        el = objs[n]
        entries = list_entries(el)
        mine.append(f"LIST {n} {el['fN']}" + "".join(f" {e}" for e in entries))
    ch = objs["chain"]
    files = list(ch["fFiles"]["items"])
    mine.append(f"CHAIN {ch['TTree']['TNamed']['fName']} {len(files)}" +
                "".join(f" {f['TNamed']['fName']}|{f['TNamed']['fTitle']}" for f in files))
    for prefix in ("INDEX", "LIST", "CHAIN"):
        a = [l for l in root_lines if l.startswith(prefix)]
        b = [l for l in mine if l.startswith(prefix)]
        diff = next((f"{p[:120]}\n      vs {q[:120]}" for p, q in zip(a, b) if p != q), f"{len(a)} vs {len(b)}")
        check(f"{prefix}: {len(b)} lines equal ROOT's", a == b and a, "" if a == b else diff)
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
