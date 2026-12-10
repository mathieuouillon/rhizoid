"""The parts of a file's branches (or fields) that uproot_leaves.py and
uproot_leaves_rntuple.py read with `--part=J/P`: a branch is in part J of
P when the FNV-1a hash of `TREE\tBRANCH` is J - 1 modulo P, as
crates/rhizoid-io/tests/support/shares.rs takes them.
"""


def fnv1a(text):
    """The 64-bit FNV-1a hash of `text`'s UTF-8 bytes."""
    h = 0xCBF29CE484222325
    for byte in text.encode():
        h = ((h ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def in_part(part, tree, branch):
    """Whether branch `branch` of `tree` is in `part`, `(J, P)` from 1."""
    index, of = part
    if of <= 1:
        return True
    return fnv1a(f"{tree}\t{branch}") % of == index - 1


def parse_part(args):
    """`--part=J/P`, first of `args` if there: `(J, P)` and the rest."""
    if args and args[0].startswith("--part="):
        index, of = args[0].removeprefix("--part=").split("/")
        return (int(index), int(of)), args[1:]
    return (1, 1), args


# The value shares.rs's test pins: the two must split a file alike.
if fnv1a("t\tEvents.obj") != 0x225FCD87132DF444:
    raise SystemExit("uproot_leaves_parts.py: fnv1a differs from shares.rs's")
