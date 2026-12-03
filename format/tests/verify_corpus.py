#!/usr/bin/env python3
"""Test 13: the spec against a corpus of real-world files (scikit-hep-testdata), without ROOT for decoding.

For every file, each conformance level is attempted and every failure is recorded with its first error:
  C0  header, directory tree, linear record walk (gaps, both seek widths), every record decompressed
  C1  the StreamerInfo record
  C2  every listed key decoded through the general codec, consumed byte-for-byte, re-encoded byte-identically
  C3  every branch of every TTree: every entry decoded and consumed exactly (all entries of small files,
      the first baskets of large ones)
  C4  RNTuple anchors: anchor checksum, header/footer envelopes and their checksums

Each file runs in its own subprocess under an RSS watchdog (one at a time; the machine has 24 GB).

    python3 format/tests/verify_corpus.py CORPUS_DIR [--only SUBSTRING] [--json OUT]
"""

import json
import os
import struct
import subprocess
import sys
import time
import tempfile
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

RSS_LIMIT_MB = 4000
TIMEOUT_S = 600
MAX_ENTRY_BYTES = 2_000_000  # per tree (fZipBytes); beyond this only the first 2 baskets are decoded
MAX_ENTRIES = 20_000


def _err(e):
    return f"{type(e).__name__}: {e}"[:300]


def walk_dirs(data, rl, ref, seek_keys, prefix, out, errs):
    _, keys = ref.read_keys_list(data, seek_keys)
    for k in keys:
        name = prefix + k.name
        if k.class_name in ("TDirectory", "TDirectoryFile"):
            try:  # the record's own key header gives its KeyLen (the keys-list copy may be wrong, spec §2.5)
                sub = rl.parse_directory_record(data, k.seek_key + rl.parse_key(data, k.seek_key).keylen)
                walk_dirs(data, rl, ref, sub.seek_keys, name + "/", out, errs)
            except Exception as e:  # noqa: BLE001
                errs.append(("C0 directory", name, _err(e)))
        else:
            out.append((name, k))


def check_file(path):
    import rootfile_layout as rl
    import rootspec_reference as ref
    import rootobject as ro
    import roottree as rt

    res = {"file": os.path.basename(path), "size": os.path.getsize(path), "levels": {}, "errors": [],
           "classes": {}, "branches": {"ok": 0, "fail": 0}, "keys": {"ok": 0, "opaque": 0, "fail": 0}}
    errs = res["errors"]
    data = open(path, "rb").read()

    def level(name, ok):
        res["levels"][name] = res["levels"].get(name, True) and ok

    # ---------------------------------------------------------------- C0
    try:
        hdr = rl.parse_file_header(data)
        res["version"] = hdr.version
        res["compress"] = getattr(hdr, "compress", None)
        top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
        keys = []
        walk_dirs(data, rl, ref, top.seek_keys, "", keys, errs)
        level("C0", not errs)
    except Exception as e:  # noqa: BLE001
        errs.append(("C0 header/keys", "", _err(e)))
        level("C0", False)
        return res
    nrec = 0
    keys_lists = {top.seek_keys} | {rl.parse_directory_record(data, k.seek_key + k.keylen).seek_keys
                                    for _, k in [(n, k) for n, k in keys] if False}
    try:
        for rec in rl.walk_records(data, hdr):
            if rec.gap:
                continue
            if rec.key.seek_key not in (rec.offset, 0) or rec.key.keylen <= 0:
                # not a key: data no key covers (observed after RNTuple RBlobs written by ROOT 6.34, where
                # ROOT's own TFile::Map fails too). A linear walk cannot continue (spec §2.7).
                errs.append(("C0 note", f"record@{rec.offset}", "implausible record: linear walk stopped"))
                break
            if rec.key.class_name == "RBlob":  # located by RNTuple locators; ObjLen is informational (spec §8.1)
                nrec += 1
                continue
            if rec.offset in keys_lists:  # never compressed; Nbytes may be inconsistent (spec §2.5)
                nrec += 1
                continue
            nrec += 1
            try:
                ref.read_key_buffer(data, rec.offset)
            except Exception as e:  # noqa: BLE001
                errs.append(("C0 decompress", f"record@{rec.offset}", _err(e)))
                level("C0", False)
    except ValueError as e:
        if "zero-length record" in str(e):  # Nbytes == 0: corrupt region; stop the walk (spec §2.7)
            errs.append(("C0 note", "", f"{e}: linear walk stopped"))
        else:
            errs.append(("C0 record walk", "", _err(e)))
            level("C0", False)
    except Exception as e:  # noqa: BLE001
        errs.append(("C0 record walk", "", _err(e)))
        level("C0", False)
    res["records"] = nrec

    # ---------------------------------------------------------------- C1
    codec = ro.Codec()
    snapshot = load_snapshot(ref, ro)
    try:
        if hdr.seek_info > hdr.begin:
            sk, sb = ref.read_key_buffer(data, hdr.seek_info)
            si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
            infos = ro.streamer_infos(si)
            have = {i["fName"] for i in infos}
            # Files from other writers may omit the TStreamerInfo of ROOT's own classes: fall back to a snapshot
            # of ROOT 6.42's layouts (spec A.5), as readers are advised to (spec §5)
            missing = [i for i in snapshot if i["fName"] not in have]
            codec = ro.Codec(infos + missing)
            if ro.write_key_object(ro.Codec(), si, sk.keylen) != sb[sk.keylen:]:
                errs.append(("C1 round trip", "StreamerInfo", "re-encoded record differs"))
                level("C1", False)
        level("C1", True)
    except Exception as e:  # noqa: BLE001
        errs.append(("C1 StreamerInfo", "", _err(e)))
        level("C1", False)

    # ---------------------------------------------------------------- C2 (+ C3, C4 per key)
    objects = []
    for name, k in keys:
        cls = k.class_name
        res["classes"][cls] = res["classes"].get(cls, 0) + 1
        try:
            kh, kb = ref.read_key_buffer(data, k.seek_key)
            obj, notes = ro.read_key_object(codec, kb, kh.keylen, cls)
            again = ro.write_key_object(codec, obj, kh.keylen)
            if again != kb[kh.keylen:]:
                errs.append(("C2 round trip", f"{name} ({cls})", "re-encoded payload differs"))
                res["keys"]["fail"] += 1
                level("C2", False)
                continue
            if notes:
                res["keys"]["opaque"] += 1
                errs.append(("C2 opaque parts", f"{name} ({cls})", "; ".join(sorted(set(map(str, notes))))[:300]))
            else:
                res["keys"]["ok"] += 1
            objects.append((name, cls, obj))
        except Exception as e:  # noqa: BLE001
            res["keys"]["fail"] += 1
            errs.append(("C2 decode", f"{name} ({cls})", _err(e)))
            level("C2", False)
    level("C2", True)

    for name, cls, obj in objects:
        if isinstance(obj, ro.Obj) and "fBranches" in _all_field_names(obj) and cls in ("TTree", "TNtuple",
                                                                                         "TNtupleD"):
            check_tree(data, codec, obj, name, res, rt, ro)
        if cls == "ROOT::RNTuple":
            check_anchor(data, obj, name, res)
    return res


_SNAPSHOT = None


def load_snapshot(ref, ro):
    """TStreamerInfo of ROOT 6.42's standard classes, taken from files ROOT wrote for the other tests."""
    global _SNAPSHOT
    if _SNAPSHOT is None:
        _SNAPSHOT, seen = [], set()
        for f in ("catalog.root", "tree_corners.root", "tree_extras.root", "custom_streamers.root"):
            path = os.path.join(HERE, "build", f)
            if not os.path.exists(path):
                continue
            import rootfile_layout as rl
            d = open(path, "rb").read()
            h = rl.parse_file_header(d)
            sk, sb = ref.read_key_buffer(d, h.seek_info)
            si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
            for i in ro.streamer_infos(si):
                if i["fName"] not in seen:
                    seen.add(i["fName"])
                    _SNAPSHOT.append(i)
    return _SNAPSHOT


def _all_field_names(obj):
    names = set(obj.fields)
    for v in obj.fields.values():
        if hasattr(v, "fields") and getattr(v, "cls", "") in ("TTree",):
            names |= set(v.fields)
    return names


def check_tree(data, codec, tree, name, res, rt, ro):
    t = tree["TTree"] if "TTree" in tree.fields and tree.cls != "TTree" else tree
    try:
        reader = rt.TreeReader(data, codec, t)
    except Exception as e:  # noqa: BLE001
        res["errors"].append(("C3 tree", name, _err(e)))
        res["levels"]["C3"] = False
        return
    ok = True
    allbr = [br for top in reader.branches for br in top.walk()]
    if t["fZipBytes"] > MAX_ENTRY_BYTES or t["fEntries"] > MAX_ENTRIES:  # large tree: the entries covered by every branch's first 2 baskets
        ends = [br.b["fBasketEntry"][min(2, br.b["fWriteBasket"])] for br in allbr if br.b["fWriteBasket"]]
        reader.limit_entries = max(1, min(ends)) if ends else None
        res["errors"].append(("C3 note", name, f"large tree: first {reader.limit_entries} entries only"))
    for top in reader.branches:
        for br in top.walk():
            try:
                reader.values(br.name)
                res["branches"]["ok"] += 1
            except Exception as e:  # noqa: BLE001
                ok = False
                res["branches"]["fail"] += 1
                o = br.obj
                kind = (f"{o.cls} fType={o['fType']} fStreamerType={o['fStreamerType']} class={o['fClassName']}"
                        if br.element else f"{o.cls} leaves=" + ",".join(l.cls for l in br.b["fLeaves"]["items"]))
                res["errors"].append(("C3 branch", f"{name}:{br.name} [{kind}]", _err(e)))
    res["levels"]["C3"] = res["levels"].get("C3", True) and ok


def check_anchor(data, anchor, name, res):
    import rootspec_reference as ref
    import xxhash_py
    ok = True
    try:
        a = anchor
        for which in ("Header", "Footer"):
            seek, nbytes, ln = a[f"fSeek{which}"], a[f"fNBytes{which}"], a[f"fLen{which}"]
            raw = data[seek:seek + nbytes]
            env = raw if nbytes == ln else ref.unzip_payload(raw, ln)
            pre = struct.unpack_from("<Q", env, 0)[0]
            if (pre >> 16) != ln:
                raise ValueError(f"{which} envelope length {pre >> 16} != anchor {ln}")
            if xxhash_py.xxh3_64(env[:-8]) != struct.unpack_from("<Q", env, ln - 8)[0]:
                raise ValueError(f"{which} envelope checksum mismatch")
    except Exception as e:  # noqa: BLE001
        ok = False
        res["errors"].append(("C4 anchor/envelopes", name, _err(e)))
    res["levels"]["C4"] = res["levels"].get("C4", True) and ok


# ==================================================================================== driver

def run_one(path, out=None):
    try:
        res = check_file(path)
    except Exception as e:  # noqa: BLE001
        res = {"file": os.path.basename(path), "crash": _err(e), "trace": traceback.format_exc()[-1500:]}
    errs = res.get("errors", [])
    if len(errs) > 300:  # keep results small: the first 300 errors and a count
        res["errors"] = errs[:300] + [("note", "", f"{len(errs) - 300} more errors")]
    text = "RESULT " + json.dumps(res)
    if out:
        with open(out, "w") as fh:
            fh.write(text)
    else:
        print(text)


def rss_mb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return int(out) / 1024 if out else 0


def main():
    if len(sys.argv) > 2 and sys.argv[1] == "--one":
        run_one(sys.argv[2], sys.argv[3] if len(sys.argv) > 3 else None)
        return 0
    corpus = sys.argv[1]
    only = sys.argv[sys.argv.index("--only") + 1] if "--only" in sys.argv else ""
    out_json = sys.argv[sys.argv.index("--json") + 1] if "--json" in sys.argv else None
    files = sorted(f for f in os.listdir(corpus) if f.endswith(".root") and only in f)
    jobs = int(sys.argv[sys.argv.index("-j") + 1]) if "-j" in sys.argv else 1
    results, running, todo, done = [], [], list(enumerate(files)), 0
    while todo or running:
        while todo and len(running) < jobs:
            i, f = todo.pop(0)
            res_path = os.path.join(tempfile.gettempdir(), f"verify_corpus_{os.getpid()}_{i}.json")
            p = subprocess.Popen([sys.executable, __file__, "--one", os.path.join(corpus, f), res_path],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
            running.append((i, f, p, time.time(), res_path))
        time.sleep(0.5)
        for item in list(running):
            i, f, p, t0, res_path = item
            killed = None
            if p.poll() is None:
                if rss_mb(p.pid) > RSS_LIMIT_MB:
                    killed = f"killed: RSS above {RSS_LIMIT_MB} MB"
                elif time.time() - t0 > TIMEOUT_S:
                    killed = f"killed: over {TIMEOUT_S} s"
                if not killed:
                    continue
                p.kill()
            _, err = p.communicate()
            running.remove(item)
            line = open(res_path).read() if os.path.exists(res_path) else None
            if line:
                os.remove(res_path)
            r = json.loads(line[7:]) if line else {"file": f, "crash": killed or err[-500:]}
            results.append(r)
            done += 1
            lv = r.get("levels", {})
            status = "CRASH" if "crash" in r else " ".join(f"{k}:{'ok' if v else 'FAIL'}"
                                                           for k, v in sorted(lv.items()))
            print(f"[{done}/{len(files)}] {f}: {status} ({time.time() - t0:.0f} s)", flush=True)
    if out_json:
        json.dump(results, open(out_json, "w"), indent=1)
    summarize(results)
    return 0


def summarize(results):
    from collections import Counter
    lv = Counter()
    tot = Counter()
    for r in results:
        for k, v in r.get("levels", {}).items():
            tot[k] += 1
            lv[k] += bool(v)
    print("\n== Files passing each level (attempted)")
    for k in sorted(tot):
        print(f"   {k}: {lv[k]}/{tot[k]}")
    print(f"   crashed: {sum('crash' in r for r in results)}")
    kinds = Counter()
    for r in results:
        for stage, where, msg in r.get("errors", []):
            kinds[(stage, msg.split(':')[0] + ':' + msg.split(':', 1)[1][:90] if ':' in msg else msg)] += 1
    print("\n== Most frequent failures")
    for (stage, msg), n in kinds.most_common(60):
        print(f"   {n:4d}  {stage}: {msg}")


if __name__ == "__main__":
    sys.exit(main())
