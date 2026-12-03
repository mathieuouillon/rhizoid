#!/usr/bin/env python3
"""Test 18: RNTuple pages, column encodings and field mappings (spec §8), decoded without ROOT.

  rntuple_writer.C (ACLiC) writes three RNTuples (zstd, uncompressed, many small pages) with every fundamental
  type, Real16 / Real32Trunc / Real32Quant columns, strings, nested vectors, arrays, bitset, optional,
  unique_ptr, set, map, variant, pair, atomic, a cardinality projection, three clusters and a field added
  after writing started (deferred columns). The corpus files of scikit-hep-testdata named *rntuple* are read
  too when a corpus directory is given.

  rntuple.py (written from spec §8) decodes every entry; each must equal ROOT's RNTupleReader::Show output.
  Floats are compared at the 6 significant digits ROOT prints; fields ROOT shows as "<unsupported type>" are
  skipped (counted).

    python3 format/tests/verify_rntuple.py [CORPUS_DIR] [--max-entries N]
"""

import json
import math
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
import rntuple as rn  # noqa: E402
from verify_corpus import walk_dirs  # noqa: E402

FAILS = 0
LIB = os.path.join(HERE, "rntuple_writer_C.so")


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def root_show(path, ntname, max_entries):
    code = (f'auto r = ROOT::RNTupleReader::Open("{ntname}", "{path}"); '
            f'for (ROOT::NTupleSize_t e = 0; e < std::min<ROOT::NTupleSize_t>(r->GetNEntries(), {max_entries}); '
            f'++e) {{ printf("ENTRY %llu\\n", (unsigned long long)e); fflush(stdout); r->Show(e); fflush(stdout); }}')
    args = ["root", "-l", "-b", "-q"]
    if os.path.exists(LIB):
        args += ["-e", f'gSystem->Load("{LIB}")']
    r = subprocess.run(args + ["-e", code], capture_output=True, text=True)
    entries, cur = [], None
    for line in r.stdout.splitlines():
        if line.startswith("ENTRY "):
            if cur is not None:
                entries.append(cur)
            cur = []
        elif cur is not None:
            cur.append(line)
    if cur is not None:
        entries.append(cur)
    out = []
    for lines in entries:
        text = "\n".join(lines)
        # ROOT prints a char unquoted ("c": a); quote it so the block is JSON
        text = re.sub(r'(:\s)([^\s"\[\{\-\d][^,\n\]\}]*?)(,?\n|\s*\})',
                      lambda m: m.group(1) + (m.group(2) if m.group(2) in ("true", "false", "null") or
                                              re.fullmatch(r"(nan|inf|-inf)", m.group(2))
                                              else json.dumps(m.group(2))) + m.group(3), text)
        text = re.sub(r"\b(nan|-?inf)\b", r'"\1"', text)
        try:
            out.append(json.loads(text))
        except json.JSONDecodeError as e:
            out.append({"_unparsed": f"{e}: {text[:200]}"})
    return out, r.stderr


def same(a, b, path, issues, skipped):
    """Compare ROOT's JSON value a with ours b."""
    if isinstance(a, str) and a.startswith("<unsupported type"):
        skipped[0] += 1
        return
    if isinstance(a, bool) or a is None:
        if a != b and not (a is None and b is None):
            issues.append(f"{path}: {a!r} vs {b!r}")
        return
    if isinstance(a, (int, float)) and not isinstance(a, bool):
        if not isinstance(b, (int, float)):
            issues.append(f"{path}: {a!r} vs {b!r}")
            return
        if isinstance(a, int) and isinstance(b, int):
            if a != b:
                issues.append(f"{path}: {a} vs {b}")
            return
        if not math.isclose(float(a), float(b), rel_tol=1e-5, abs_tol=1e-30) and float(f"{b:.6g}") != float(a):
            issues.append(f"{path}: {a!r} vs {b!r}")
        return
    if isinstance(a, str):
        if a in ("nan", "inf", "-inf"):
            if not (isinstance(b, float) and str(b) == a.replace("inf", "inf")):
                issues.append(f"{path}: {a} vs {b}")
            return
        if a != b:
            issues.append(f"{path}: {a!r} vs {b!r}")
        return
    if isinstance(a, list):
        if not isinstance(b, list) or len(a) != len(b):
            issues.append(f"{path}: length {len(a)} vs {len(b) if isinstance(b, list) else type(b).__name__}")
            return
        for k, (x, y) in enumerate(zip(a, b)):
            same(x, y, f"{path}[{k}]", issues, skipped)
        return
    if isinstance(a, dict):
        if not isinstance(b, dict):
            issues.append(f"{path}: object vs {type(b).__name__}")
            return
        for k in a:
            if k not in b:
                issues.append(f"{path}.{k}: missing")
                continue
            same(a[k], b[k], f"{path}.{k}", issues, skipped)


def normalise(nt, value, fid):
    """Our values in ROOT's Show conventions: bitset as an MSB-first string of 0/1."""
    f = nt.fields[fid]
    if f["type"].startswith("std::bitset"):
        return "".join("1" if x else "0" for x in reversed(value))
    if isinstance(value, dict):
        kids = {nt.fields[k]["name"]: k for k in nt.children[fid]}
        return {k: normalise(nt, v, kids[k]) if k in kids else v for k, v in value.items()}
    if isinstance(value, list) and nt.children[fid] and f["role"] in (0, 1):
        return [normalise(nt, v, nt.children[fid][0]) for v in value]
    return value


def check_file(path, max_entries, label):
    data = open(path, "rb").read()
    hdr = rl.parse_file_header(data)
    codec = ro.Codec()
    if hdr.seek_info > hdr.begin:
        sk, sb = ref.read_key_buffer(data, hdr.seek_info)
        si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
        codec = ro.Codec(ro.streamer_infos(si))
    top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    keys = []
    walk_dirs(data, rl, ref, top.seek_keys, "", keys, [])
    for name, k in keys:
        if k.class_name != "ROOT::RNTuple":
            continue
        kh, kb = ref.read_key_buffer(data, k.seek_key)
        anchor, _ = ro.read_key_object(codec, kb, kh.keylen, k.class_name)
        try:
            nt = rn.RNTuple(data, anchor)
            fr = rn.FieldReader(nt, codec)
            tops = {nt.fields[t]["name"]: t for t in (f["id"] for f in nt.fields if f["parent"] == f["id"])}
            mine = []
            for e, v in fr.entries():
                if e >= max_entries:
                    break
                mine.append({n: normalise(nt, x, tops[n]) for n, x in v.items()})
        except Exception as ex:  # noqa: BLE001
            check(f"{label}:{name}: decode", False, f"{type(ex).__name__}: {ex}"[:300])
            continue
        theirs, err = root_show(path, name, max_entries)
        if not theirs or any("_unparsed" in t for t in theirs) and ("Fatal" in err or "segmentation" in err):
            print(f"[SKIP] {label}:{name}: decoded {len(mine)} entries x {len(tops)} fields, but ROOT itself "
                  f"cannot display this RNTuple without the writer's dictionaries (it aborts), so there is no oracle")
            continue
        issues, skipped = [], [0]
        if len(theirs) != len(mine):
            issues.append(f"{len(theirs)} ROOT entries vs {len(mine)}")
        for e, (a, b) in enumerate(zip(theirs, mine)):
            same(a, b, f"entry {e}", issues, skipped)
        cols = sorted({rn.COLUMN_TYPES.get(c["type"], ("?",))[0] for c in nt.schema["columns"]})
        check(f"{label}:{name}: {len(mine)} entries x {len(tops)} fields equal ROOT's "
              f"({len(nt.clusters)} clusters; columns {','.join(cols)}; {skipped[0]} values ROOT cannot show)",
              not issues, "; ".join(issues[:3])[:400])


def main():
    max_entries = int(sys.argv[sys.argv.index("--max-entries") + 1]) if "--max-entries" in sys.argv else 200
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "rntuple_types.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "rntuple_writer.C")}+("{src}")'], check=True,
                   capture_output=True, cwd=HERE)
    print("== RNTuples written by ROOT 6.42 for this test")
    check_file(src, max_entries, "types")
    corpus = next((a for a in sys.argv[1:] if os.path.isdir(a)), None)
    if corpus:
        print("\n== RNTuples of the corpus")
        for f in sorted(os.listdir(corpus)):
            if "rntuple" in f.lower() and f.endswith(".root"):
                check_file(os.path.join(corpus, f), max_entries, f.replace(".root", ""))
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
