#!/usr/bin/env python3
"""Test 7 / generator: the object catalogue of docs/root-file-format-spec.md, Appendix A.

1. ROOT (catalog_writer.C) writes build/catalog.root with representative objects of every common family and
   dumps every key and every TStreamerInfo (with TClass properties) to build/catalog.jsonl.
2. Without ROOT, the reference GenericDecoder decodes every top-level object of that file from the file's own
   TStreamerInfo plus the hand-written readers of spec §4.4/Appendix A, and must consume each key exactly.
3. Writes build/object_catalog.md (the tables pasted into Appendix A) and prints [PASS]/[FAIL] per object.

    python3 format/tests/gen_object_catalog.py
"""

import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402

FAILS = 0
TYPE_NAMES = {0: "base", 1: "char", 2: "short", 3: "int", 4: "long", 5: "float", 6: "counter", 7: "char*", 8: "double",
              9: "Double32", 11: "uchar", 12: "ushort", 13: "uint", 14: "ulong", 15: "bits", 16: "Long64",
              17: "ULong64", 18: "bool", 19: "Float16", 61: "object", 62: "any", 63: "object*->", 64: "object*",
              65: "TString", 66: "TObject", 67: "TNamed", 68: "any*->", 69: "any*", 70: "any*noVT", 71: "STL*",
              300: "STL", 365: "string", 500: "streamer", 501: "streamer-loop"}


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def tname(t):
    if 20 < t < 40:
        return TYPE_NAMES.get(t - 20, str(t - 20)) + "[N]"
    if 40 < t < 60:
        return TYPE_NAMES.get(t - 40, str(t - 40)) + "*[n]"
    if 80 < t < 100:
        return TYPE_NAMES.get(t - 20, str(t - 20)) + "[N]"
    return TYPE_NAMES.get(t, str(t))


def main():
    os.makedirs(BUILD, exist_ok=True)
    root_file = os.path.join(BUILD, "catalog.root")
    jsonl = os.path.join(BUILD, "catalog.jsonl")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "catalog_writer.C")}("{root_file}","{jsonl}")'],
                   check=True, capture_output=True)
    rows = [json.loads(l) for l in open(jsonl)]
    keys = [r for r in rows if r["kind"] == "key"]
    root_infos = {r["class"]: r for r in rows if r["kind"] == "info"}

    data = open(root_file, "rb").read()
    hdr = rl.parse_file_header(data)
    k, buf = ref.read_key_buffer(data, hdr.seek_info)
    lst = ref.bootstrap_readers()["TList"](ref.Buffer(buf, k.keylen))
    infos = [o for o, _ in lst["items"] if o["_class"] == "TStreamerInfo"]
    check("StreamerInfo record of the catalogue file decodes completely", len(infos) == len(root_infos),
          f"{len(infos)} classes")

    results = {}
    ok_classes, mismatch, no_info = set(), set(), set()
    for key in keys:
        if key["cycle"] != max(kk["cycle"] for kk in keys if kk["name"] == key["name"]):
            continue
        cls = key["class"]
        if cls in ("TDirectoryFile", "ROOT::RNTuple"):
            continue  # directories are container records (§2.4); the RNTuple anchor is checked below
        gen = ref.GenericDecoder(infos)
        kh, kb = ref.read_key_buffer(data, key["seek"])
        b = ref.Buffer(kb, kh.keylen)
        try:
            gen.object(b, cls)
            ok = b.pos == len(kb)
            why = "" if ok else f"stopped at {b.pos} of {len(kb)}"
        except Exception as e:  # report, do not crash: this is what the catalogue documents
            ok, why = False, f"{type(e).__name__}: {e}"
        if getattr(b, "unresolved", 0):
            gen.skipped.append((cls, "*", f"{b.unresolved} back-reference(s) into skipped content left unresolved"))
        results[key["name"]] = (cls, ok, why, sorted(set(gen.skipped)), sorted(gen.used_classes))
        ok_classes.update(gen.ok_classes)
        for o, m, r in gen.skipped:
            if "does not match" in r:
                mismatch.add(o)
            elif "without TStreamerInfo" in r:
                no_info.add(o)
        note = f"; skipped via byte count: {gen.skipped}" if gen.skipped else ""
        check(f"generic decode of '{key['name']}' ({cls})", ok, (why or f"{len(kb) - kh.keylen} bytes") + note)

    # RNTuple anchor: big-endian fields after [count][version] (§8.1)
    ak = next(kk for kk in keys if kk["class"] == "ROOT::RNTuple")
    kh, kb = ref.read_key_buffer(data, ak["seek"])
    b = ref.Buffer(kb, kh.keylen)
    v, end = b.version()
    epoch, major, minor, patch = (b.u16() for _ in range(4))
    fields = [b.unpack("Q") for _ in range(7)]
    b.check_end(end, "ROOT::RNTuple")
    b.pos += 8  # XXH3 checksum after the object
    check("ROOT::RNTuple anchor decodes: version fields + 7 uint64 + 8-byte checksum",
          b.pos == len(kb) and epoch == 1, f"class v{v}, format {epoch}.{major}.{minor}.{patch}")

    # ---- markdown
    decoded_with = {}
    for name, (cls, ok, why, skipped, used) in results.items():
        for u in used:
            decoded_with.setdefault(u, set()).add(name)
    hand = set(ref.GenericDecoder([]).hand)

    def strategy(cls, info):
        if cls in hand:
            return "**hand-written** (A.2)"
        if cls in mismatch:
            return "**custom layout**: bytes do not follow the TStreamerInfo; hand-write or skip by byte count"
        if cls in ok_classes:
            return "generic (§6), verified" + ("; the custom Streamer is layout-compatible" if info["custom_streamer"] else "")
        if info["custom_streamer"]:
            return "custom Streamer, generic compatibility **not exercised**"
        return "generic (§6), not exercised on its own"
    md = ["| Class | On-file version | Checksum | Custom `Streamer` | `TObject` | Reader strategy (evidence) |",
          "|---|---|---|---|---|---|"]
    for cls, info in sorted(root_infos.items(), key=lambda x: x[0].lower()):
        md.append(f"| `{cls}` | {info['version']} | `0x{info['checksum']:08x}` | "
                  f"{'yes' if info['custom_streamer'] else 'no'} | {'yes' if info['tobject'] else 'no'} | "
                  f"{strategy(cls, info)} |")
    for cls in sorted(no_info):
        md.append(f"| `{cls}` | — | — | yes | — | **no TStreamerInfo written**: custom Streamer; hand-write or skip by byte count |")
    md2 = ["| Class | Members in on-file order (`name:kind`) |", "|---|---|"]
    for cls, info in sorted(root_infos.items(), key=lambda x: x[0].lower()):
        els = ", ".join(f"{e[0]}:{tname(e[1])}" for e in info["elements"])
        md2.append(f"| `{cls}` | {els} |")
    md3 = ["| Key | Class | Generic decode | Notes |", "|---|---|---|---|"]
    for name, (cls, ok, why, skipped, used) in results.items():
        notes = "; ".join(f"{o}.{m}: {r}" for o, m, r in skipped) or why or ""
        md3.append(f"| `{name}` | `{cls}` | {'exact' if ok else 'FAILED'} | {notes} |")
    with open(os.path.join(BUILD, "object_catalog.md"), "w") as fh:
        fh.write("\n".join(md) + "\n\n" + "\n".join(md2) + "\n\n" + "\n".join(md3) + "\n")
    print(f"wrote {os.path.join(BUILD, 'object_catalog.md')}: {len(root_infos)} classes, {len(results)} objects")
    if "--update-spec" in sys.argv:
        spec = os.path.join(HERE, "..", "..", "docs", "root-file-format-spec.md")
        text = open(spec).read()
        begin, end = "<!-- BEGIN GENERATED: gen_object_catalog.py -->", "<!-- END GENERATED -->"
        gen = ("\n#### A.6.1 Classes, versions and reader strategy\n\n" + "\n".join(md) +
               "\n\n#### A.6.2 Member layouts (on-file order)\n\n" + "\n".join(md2) +
               "\n\n#### A.6.3 Every object in the catalogue file, decoded without ROOT\n\n" + "\n".join(md3) + "\n")
        i, j = text.index(begin) + len(begin), text.index(end)
        open(spec, "w").write(text[:i] + "\n" + gen + text[j:])
        print(f"updated {os.path.normpath(spec)}")
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
