"""Print every branch of the given trees as flat scalar leaves, per entry.

For each branch, by its path (its parents' names and its own, joined by
`/`, which tells apart branches of one name), two tab-separated lines:
    TREE  BRANCH  counts  N0 N1 ...      (leaves per entry)
    TREE  BRANCH  leaves  L0 L1 ...      (all leaves, entries back to back)
or  TREE  BRANCH  error   MESSAGE
Leaves are Python literals; strings are JSON (ASCII-escaped). Objects are
flattened field by field, lists item by item; None is skipped.

Usage: python uproot_leaves.py FILE ENTRY_STOP [--part=J/P] TREE...

With `--part=J/P`, only the branches in part J of P: those whose
`TREE\tBRANCH` has an FNV-1a hash of J - 1 modulo P, as the nightly's
shares split a file (crates/rhizoid-io/tests/support/shares.rs).

With `RHIZOID_ORACLE_MEMORY_MB` set (psutil needed), the branches are read
by a child process this one watches: one that takes it past that much
memory is abandoned, as a branch uproot cannot read, and the child starts
again after it. Some real files have branches uproot never finishes
(LHCb's `_Event_Rec_Summary.`: past 4 GB, for 200 entries).
"""

import json
import os
import subprocess
import sys
import threading
import time

import uproot

LIMIT_MB = int(os.environ.get("RHIZOID_ORACLE_MEMORY_MB", "0"))
# Set in the child: the index of the first branch it reads.
START = os.environ.get("RHIZOID_ORACLE_START")


def supervise():
    """Runs the child from each branch on, until it reads them all."""
    import psutil

    start = 0
    while True:
        env = dict(os.environ, RHIZOID_ORACLE_START=str(start))
        child = subprocess.Popen(
            [sys.executable, *sys.argv], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
        )
        current = [None]

        def follow():
            for line in child.stderr:
                if line.startswith("START\t"):
                    current[0] = line.rstrip("\n").split("\t")[1:]
                elif line.startswith("OPEN\t"):
                    # Between branches: a kill now is no branch's.
                    current[0] = None
                else:
                    sys.stderr.write(line)

        def copy():
            # Whole lines only: one a kill cut short is not passed on.
            for line in child.stdout:
                if line.endswith("\n"):
                    sys.stdout.write(line)

        threads = [threading.Thread(target=f, daemon=True) for f in (follow, copy)]
        for t in threads:
            t.start()
        process = psutil.Process(child.pid)
        killed = False
        while child.poll() is None:
            try:
                if process.memory_info().rss > LIMIT_MB << 20:
                    child.kill()
                    killed = True
            except psutil.NoSuchProcess:
                pass
            time.sleep(0.2)
        for t in threads:
            t.join()
        sys.stdout.flush()
        # Ended by a signal (the system's own out-of-memory kill): as ours.
        killed = killed or child.returncode < 0
        if not killed:
            sys.exit(child.returncode)
        if current[0] is None:
            print("uproot ran out of memory opening a tree, at no branch", file=sys.stderr)
            sys.exit(1)
        index, tname, bname = current[0]
        print(tname, bname, "error", f"MemoryLimit: more than {LIMIT_MB} MB", sep="\t", flush=True)
        start = int(index) + 1


if LIMIT_MB and START is None:
    supervise()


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
        # Bytes that are not UTF-8 come as lone surrogates (uproot decodes
        # with "surrogateescape"); a `Value::String` replaces each invalid
        # sequence with U+FFFD, as "replace" does (CMS 2010's binary
        # process ids). Other lone surrogates are kept as their bytes.
        try:
            x = x.encode("utf-8", "surrogateescape").decode("utf-8", "replace")
        except UnicodeEncodeError:
            x = x.encode("utf-8", "surrogatepass").decode("utf-8", "replace")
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
part, trees = parse_part(sys.argv[3:])
first = int(START or 0)
index = -1
with uproot.open(path) as f:
    for tname in trees:
        if START is not None:
            print("OPEN", tname, sep="\t", file=sys.stderr, flush=True)
        tree = f[tname]
        for bpath, b in tree.iteritems(recursive=True, full_paths=True):
            if not in_part(part, tname, bpath):
                continue
            index += 1
            if index < first:
                continue
            if START is not None:
                print("START", index, tname, bpath, sep="\t", file=sys.stderr, flush=True)
            try:
                entries = b.array(library="ak", entry_stop=stop).to_list()
            except Exception as e:  # noqa: BLE001
                print(tname, bpath, "error", f"{type(e).__name__}: {e}".replace("\t", " ").replace("\n", " "), sep="\t", flush=True)
                continue
            per = [list(leaves(e)) for e in entries]
            print(tname, bpath, "counts", " ".join(str(len(p)) for p in per), sep="\t")
            print(tname, bpath, "leaves", "\t".join(x for p in per for x in p), sep="\t", flush=True)
