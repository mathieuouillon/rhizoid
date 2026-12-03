#!/usr/bin/env python3
"""Test 16: TTree corner cases (spec §7.3-§7.6), read without ROOT and compared with ROOT's own reading.

  tree_corners_writer.C (ACLiC) writes:
    offsetmap  experimental kGenerateOffsetMap: no offset array for x[n]/F (regenerated), entry SIZES for vector
    maps       split std::map<int,CHit> and std::map<string,float> members, and a top-level split map
    refs       TRef between two branches, resolved through TBranchRef / TRefTable
    main+side  a friend tree (TFriendElement in fFriends)
    old        an old-style TBranchObject (BranchOld)
  Every entry decoded here must equal ROOT's dump line for line.

    python3 format/tests/verify_tree_corners.py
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
import roottree as rt  # noqa: E402
from verify_corpus import walk_dirs  # noqa: E402

FAILS = 0
LIB = os.path.join(HERE, "tree_corners_writer_C.so")


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def g(x):
    """printf %g"""
    return f"{x:g}"


def items(x):
    return x.items if isinstance(x, ro.Stl) else x


def branch(R, path):
    """Find a branch by its path of names from a top-level branch (names are not unique across branches)."""
    names = path.split("/")
    cur = next(b for b in R.branches if b.name == names[0])
    for n in names[1:]:
        cur = next(c for c in cur.walk() if c.name == n and c is not cur)
    return cur


def vals(R, br):
    return R.values(br)


def resolve_refs(R, tree):
    """TRef resolution through TBranchRef (spec §7.6): per entry, the TRefTable maps uid -> parent branch number+1;
    parent numbers follow the depth-first order of TBranchElements with -1 <= fType < 10; the parent is the
    branch that streamed the referenced object's fBits."""
    bref = tree["fBranchRef"]
    order = []
    for top in R.branches:
        for b in top.walk():
            if b.element and -1 <= b.obj["fType"] < 10:
                order.append(b)
    holder = rt.Branch(bref, None)
    tables = []
    for data, s, e in R.raw_entries(holder):
        r = ro.Reader(data, s)
        first = r.unpack("i")
        npid = -first
        table = []
        for _ in range(npid):
            n = r.unpack("i")
            table.append([r.unpack("i") for _ in range(n)])
        tables.append(table)
    return order, tables


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "tree_corners.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "tree_corners_writer.C")}+("{src}")'],
                   check=True, capture_output=True, cwd=HERE)
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{LIB}")', "-e",
                        f'tree_corners_dump("{src}")'], capture_output=True, text=True)
    root_lines = [l for l in r.stdout.splitlines()
                  if l.split(" ")[0] in ("OFFSETMAP", "MAPS", "REFS", "FRIENDS", "FRIENDROW", "OLD")]
    root_lines = [l.split("*")[0].rstrip() if l.startswith("FRIENDS") else l for l in root_lines]
    data = open(src, "rb").read()
    hdr = rl.parse_file_header(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    codec = ro.Codec(ro.streamer_infos(si))
    top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    keys = []
    walk_dirs(data, rl, ref, top.seek_keys, "", keys, [])
    trees = {}
    for name, k in keys:
        if k.class_name == "TTree":
            kh, kb = ref.read_key_buffer(data, k.seek_key)
            trees[name] = ro.read_key_object(codec, kb, kh.keylen, "TTree")[0]
    mine = []

    # offsetmap
    R = rt.TreeReader(data, codec, trees["offsetmap"])
    n, arr, vf = R.values("n"), R.values("arr"), R.values("vf")
    for e in range(len(n)):
        mine.append(f"OFFSETMAP {e} n={n[e]['n']} arr=" + "".join(g(x) + "," for x in arr[e]["arr"]) +
                    " vf=" + "".join(g(x) + "," for x in items(vf[e])))

    # maps
    R = rt.TreeReader(data, codec, trees["maps"])
    ev = branch(R, "ev")
    run = vals(R, next(b for b in ev.walk() if b.name == "run"))
    hk = vals(R, next(b for b in ev.walk() if b.name == "hits.first"))
    hl = vals(R, next(b for b in ev.walk() if b.name == "hits.second.layer"))
    he = vals(R, next(b for b in ev.walk() if b.name == "hits.second.e"))
    tk = vals(R, next(b for b in ev.walk() if b.name == "tags.first"))
    tv = vals(R, next(b for b in ev.walk() if b.name == "tags.second"))
    tm = branch(R, "topmap")
    mk = vals(R, next(b for b in tm.walk() if b.name == "topmap.first"))
    ml = vals(R, next(b for b in tm.walk() if b.name == "topmap.second.layer"))
    me = vals(R, next(b for b in tm.walk() if b.name == "topmap.second.e"))
    for e in range(len(run)):
        mine.append(f"MAPS {e} run={run[e]} hits=" +
                    "".join(f"{a}:{b}/{g(c)}," for a, b, c in zip(hk[e], hl[e], he[e])) + " tags=" +
                    "".join(f"{a}:{g(b)}," for a, b in zip(items(tk[e]), tv[e])) + " top=" +
                    "".join(f"{a}:{b}/{g(c)}," for a, b, c in zip(mk[e], ml[e], me[e])))

    # refs
    R = rt.TreeReader(data, codec, trees["refs"])
    tgt, hol = branch(R, "target"), branch(R, "holder")
    t_uid = vals(R, next(b for b in tgt.walk() if b.name == "fUniqueID"))
    t_title = vals(R, next(b for b in tgt.walk() if b.name == "fTitle"))
    h_id = vals(R, next(b for b in hol.walk() if b.name == "id"))
    h_ref = vals(R, next(b for b in hol.walk() if b.name == "ref"))
    order, tables = resolve_refs(R, trees["refs"])
    for e in range(len(h_id)):
        uid = h_ref[e]["TObject"]["fUniqueID"] & 0xFFFFFF
        pidx = tables[e][0][uid] - 1 if uid < len(tables[e][0]) else -1
        parent = order[pidx] if 0 <= pidx < len(order) else None
        # the parent is the branch that streamed the referenced object's fBits; the object is the one that branch
        # belongs to: for a split object, its top-level branch
        while parent is not None and parent.parent is not None:
            parent = parent.parent
        title = t_title[e] if parent is tgt and (t_uid[e] & 0xFFFFFF) == uid else "null"
        mine.append(f"REFS {e} id={h_id[e]} target={t_title[e]} ref={title} uid={h_ref[e]['TObject']['fUniqueID']}")

    # friends
    friends = trees["main"]["fFriends"]
    fr = [o for o, _ in friends["items"]] if friends else []
    mine.append(f"FRIENDS {len(fr)}")
    alias = fr[0]["TNamed"]["fName"] if fr else ""
    fe = fr[0] if fr else None
    side = trees[fe["fTreeName"]] if fe else None
    x = rt.TreeReader(data, codec, trees["main"]).values("x")
    y = rt.TreeReader(data, codec, side).values("y")
    for e in range(len(x)):
        mine.append(f"FRIENDROW {e} x={x[e]['x']} y={y[e]['y']}")
    check(f"friend element: alias '{alias}', tree name '{fe['fTreeName'] if fe else ''}'",
          alias == "sidealias" and fe and fe["fTreeName"] == "side")

    # old-style TBranchObject
    R = rt.TreeReader(data, codec, trees["old"])
    for e, o in enumerate(R.values("named")):
        mine.append(f"OLD {e} named={o['fName']}/{o['fTitle']}")

    for prefix in ("OFFSETMAP", "MAPS", "REFS", "FRIENDS", "FRIENDROW", "OLD"):
        a = [l for l in root_lines if l.split(" ")[0] == prefix]
        b = [l for l in mine if l.split(" ")[0] == prefix]
        diff = next((f"{p}\n      vs {q}" for p, q in zip(a, b) if p != q), f"{len(a)} vs {len(b)} lines")
        check(f"{prefix}: {len(b)} lines equal ROOT's", a == b and len(a) > 0, "" if a == b else diff[:300])
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
