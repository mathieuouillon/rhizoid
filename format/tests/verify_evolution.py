#!/usr/bin/env python3
"""Test 15: automatic schema evolution and stored I/O rules (spec §11.1), in two ROOT processes.

  Stage A (ACLiC) writes Evo v1 with a #pragma read rule in its dictionary. Stage B reads it as Evo v2, whose
  members changed type (numeric, array, collection kind, map -> vector<pair>, Double32_t, inline -> pointer),
  plus a removed, an added and a renamed member, and no rule of its own.

  Checks: every value stage B prints equals the conversion the spec states; the StreamerInfo record holds a
  'listOfRules' TList whose TObjString has the TSchemaRule::AsString form; ROOT does not apply that stored rule.

    python3 format/tests/verify_evolution.py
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

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def run_stage(stage, fname, workdir):
    # each stage in its own directory: the two Evo dictionaries must not see each other's libraries
    r = subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, stage)}.C+("{fname}")'], capture_output=True,
                       text=True, cwd=workdir)
    return r.stdout + r.stderr


def main():
    os.makedirs(BUILD, exist_ok=True)
    fname = os.path.join(BUILD, "evolution.root")
    out_a = run_stage("evolution_stage_a", fname, BUILD)
    check("stage A wrote Evo v1", "STAGE_A_DONE" in out_a, out_a[-300:])
    out_b = run_stage("evolution_stage_b", fname, BUILD)
    line = next((l for l in out_b.splitlines() if l.startswith("RESULT")), "")
    vals = dict(kv.split("=", 1) for kv in line.split()[1:]) if line else {}
    print("   " + line)
    expected = {
        "base_val": "7",                 # base class converted recursively
        "i2f": "3",                      # int -> float
        "d2i": "-2",                     # double -> int, truncation toward zero
        "s2l": "-12345",                 # short -> Long64_t
        "l2s": "4464",                   # Long64_t 70000 -> short, modulo 2^16
        "arr": "1.5,2.5,-0.25",          # float[3] -> double[3]
        "b2i": "1",                      # bool -> int
        "vec2list": "4,5,6,",            # vector<int> -> list<int>
        "map2vecpair": "1:0.5,2:1.5,",   # map<int,float> -> vector<pair<int,float>>
        "vd2vd32": "0.125,1e+10,",       # vector<double> -> vector<Double32_t>: same values
        "inline2ptr": "null",            # object -> owning pointer T*: NOT converted by ROOT 6.42
        "inline2arrow": "8/1.75",        # object -> pointer marked //-> : converted
        "added": "-1",                   # absent on file: default kept
        "renamed_new": "-1",             # no rule in the reading dictionary: not filled
        "renamed_old": "41",             # same name: copied; the stored rule (x2) is NOT applied
    }
    for k, v in expected.items():
        check(f"{k}: ROOT reads {v!r}", vals.get(k) == v, f"got {vals.get(k)!r}")

    print("\n== The stored rule")
    data = open(fname, "rb").read()
    hdr = rl.parse_file_header(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    rules = [o for o, _ in si["items"] if isinstance(o, ro.Obj) and o.cls == "TList" and o["fName"] == "listOfRules"]
    check("the StreamerInfo TList holds a TList named listOfRules", len(rules) == 1)
    texts = [o["fString"] if "fString" in o.fields else str(o.fields) for o, _ in rules[0]["items"]] if rules else []
    print("   " + " | ".join(texts))
    t = texts[0] if texts else ""
    check("the rule is a TObjString in the TSchemaRule::AsString form",
          t.startswith("type=read ") and 'sourceClass="Evo"' in t and 'targetClass="Evo"' in t and
          'version="[1]"' in t and 'source="int renamed_old; "' in t and 'code="{' in t)
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
