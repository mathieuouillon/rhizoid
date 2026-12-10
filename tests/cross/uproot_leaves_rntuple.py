"""Print every top-level field of the given RNTuples as flat scalar
leaves, per entry (the format of uproot_leaves.py).

Lines (tab-separated):
    NTUPLE  FIELD  counts  N0 N1 ...
    NTUPLE  FIELD  leaves  L0 L1 ...
or  NTUPLE  FIELD  error   MESSAGE

Usage: python uproot_leaves_rntuple.py FILE ENTRY_STOP [--part=J/P] NTUPLE...

With `--part=J/P`, only the fields in part J of P (uproot_leaves.py says
which).
"""

import json
import sys

import uproot


def leaves(x):
    if x is None:
        return
    if isinstance(x, dict):
        for v in x.values():
            yield from leaves(v)
    elif isinstance(x, (list, tuple)):
        for v in x:
            yield from leaves(v)
    elif isinstance(x, str):
        yield json.dumps(x, ensure_ascii=True)
    elif isinstance(x, bytes):
        yield json.dumps(x.decode("utf-8", "replace"), ensure_ascii=True)
    else:
        yield repr(x)


def in_part(part, tree, branch):
    """Whether branch `branch` of `tree` is in `part`, `(J, P)` from 1: the
    FNV-1a hash of `TREE\tBRANCH` is J - 1 modulo P, as
    crates/rhizoid-io/tests/support/shares.rs takes them."""
    index, of = part
    if of <= 1:
        return True
    h = 0xCBF29CE484222325
    for byte in f"{tree}\t{branch}".encode():
        h = ((h ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h % of == index - 1


def parse_part(args):
    """`--part=J/P`, first of `args` if there: `(J, P)` and the rest."""
    if args and args[0].startswith("--part="):
        index, of = args[0].removeprefix("--part=").split("/")
        return (int(index), int(of)), args[1:]
    return (1, 1), args


path, stop = sys.argv[1], int(sys.argv[2])
part, names = parse_part(sys.argv[3:])
with uproot.open(path) as f:
    for name in names:
        nt = f[name]
        for field in nt.fields:
            if not in_part(part, name, field.name):
                continue
            try:
                entries = field.array(library="ak", entry_stop=stop).to_list()
            except Exception as e:  # noqa: BLE001
                msg = f"{type(e).__name__}: {e}".replace("\t", " ").replace("\n", " ")
                print(name, field.name, "error", msg, sep="\t")
                continue
            per = [list(leaves(e)) for e in entries]
            print(name, field.name, "counts", " ".join(str(len(p)) for p in per), sep="\t")
            print(name, field.name, "leaves", "\t".join(x for p in per for x in p), sep="\t")
