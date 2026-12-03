#!/usr/bin/env python3
"""Test 8: the general object codec of spec §14 (rootobject.py), in three experiments.

  1. Round trip: every object of the catalogue file (spec Appendix A) is decoded into the value model and
     re-encoded; the bytes must be identical to the original key payload. The StreamerInfo record too.
  2. Rewrite: the re-encoded objects and StreamerInfo go into a new file built by the reference writer; ROOT
     reads every object from both files and its own re-serializations must be identical.
  3. Create and modify: a TH1D built from nothing but its TStreamerInfo (default_object + field assignment),
     and a TH1F read, renamed and edited, are written; ROOT must read the expected contents.

    python3 format/tests/verify_generic_codec.py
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
NOT_RELOCATABLE = {"TTree", "TNtuple", "TNtupleD", "ROOT::RNTuple"}  # hold file offsets of the original file
# ROOT cannot judge these: a TCanvas re-serializes differently even from itself, and reading two TGeoManager
# objects in one process hangs. Their payload round trip is still checked byte-for-byte.
NONDETERMINISTIC_IN_ROOT = {"TCanvas", "TGeoManager"}


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def all_keys(data):
    hdr = rl.parse_file_header(data)
    top = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    out = []
    _, keys = ref.read_keys_list(data, top.seek_keys)
    for k in keys:
        if k.class_name == "TDirectory":
            sub = rl.parse_directory_record(data, k.seek_key + k.keylen)
            _, subkeys = ref.read_keys_list(data, sub.seek_keys)
            out += [("subdir/" + s.name, s) for s in subkeys]
        else:
            out.append((k.name, k))
    return hdr, out


def run_root_compare(a, b, names):
    macro = os.path.join(HERE, "compare_objects.C")
    r = subprocess.run(["root", "-l", "-b", "-q", f'{macro}("{a}","{b}","{",".join(names)}")'],
                       capture_output=True, text=True)
    res = {}
    for line in r.stdout.splitlines():
        if line.startswith("RESULT"):
            parts = line.split("\t")
            res[parts[1]] = parts[2]
    noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
    return res, noise


def root_eval(path, code):
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'TFile f("{path}"); {code}'], capture_output=True, text=True)
    return r.stdout + r.stderr


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "catalog.root")
    if not os.path.exists(src):
        subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "catalog_writer.C")}("{src}",'
                        f'"{os.path.join(BUILD, "catalog.jsonl")}")'], check=True, capture_output=True)
    data = open(src, "rb").read()
    hdr, keys = all_keys(data)

    print("== 1. Byte-identical round trip through the value model")
    sk, sbuf = ref.read_key_buffer(data, hdr.seek_info)
    bootstrap = ro.Codec()
    si_value, notes = ro.read_key_object(bootstrap, sbuf, sk.keylen, "TList")
    si_bytes = ro.write_key_object(bootstrap, si_value, sk.keylen)
    infos = ro.streamer_infos(si_value)
    check("StreamerInfo record (TList of TStreamerInfo + listOfRules) re-encodes byte-identically",
          si_bytes == sbuf[sk.keylen:], f"{len(infos)} classes, {len(si_bytes)} bytes")
    codec = ro.Codec(infos)
    decoded, opaque_notes, identical, with_opaque = {}, {}, 0, 0
    for name, k in keys:
        kh, kb = ref.read_key_buffer(data, k.seek_key)
        try:
            obj, n = ro.read_key_object(codec, kb, kh.keylen, k.class_name if k.class_name != "TDirectory"
                                        else "TDirectoryFile")
            out = ro.write_key_object(codec, obj, kh.keylen)
            same = out == kb[kh.keylen:]
            why = "" if same else f"{len(out)} vs {len(kb) - kh.keylen} bytes"
        except Exception as e:
            same, why, obj, n = False, f"{type(e).__name__}: {e}", None, []
        identical += same
        decoded[name] = (k, obj)
        if n:
            opaque_notes[name] = n
            with_opaque += 1
        check(f"round trip '{name};{k.cycle}' ({k.class_name})", same,
              why or ("opaque parts: " + "; ".join(sorted(set(n)))[:160] if n else f"{len(kb) - kh.keylen} bytes"))
    print(f"   {identical}/{len(keys)} keys byte-identical; {len(keys) - with_opaque} fully decoded, "
          f"{with_opaque} with opaque parts")

    print("\n== 2. Rewrite into a new file; ROOT compares every object with the original")
    out_path = os.path.join(BUILD, "codec_rewritten.root")
    objs, names = [], []
    seen = set()
    for name, (k, obj) in decoded.items():
        if obj is None or name.startswith("subdir/") or k.class_name in NOT_RELOCATABLE or name in seen:
            continue
        if k.cycle != max(kk.cycle for nm, kk in keys if nm == name):
            continue
        seen.add(name)
        payload = ro.write_key_object(codec, obj, k.keylen)
        objs.append((k.class_name, k.name, k.title, payload))
        names.append(name)
    ref.write_minimal_file(out_path, objs, compress_level=1, fname=os.path.basename(src),
                           streamer_info_payload=si_bytes)
    new_data = open(out_path, "rb").read()
    _, new_keys = all_keys(new_data)
    new_by_name = {n: k for n, k in new_keys}
    raw_same = 0
    for name in names:
        ok_ = ref.read_key_buffer(new_data, new_by_name[name].seek_key)[1][new_by_name[name].keylen:] == \
            ref.read_key_buffer(data, decoded[name][0].seek_key)[1][decoded[name][0].keylen:]
        raw_same += ok_
    check("every rewritten key's uncompressed payload equals the original's", raw_same == len(names),
          f"{raw_same}/{len(names)}")
    judged = [n for n in names if decoded[n][0].class_name not in NONDETERMINISTIC_IN_ROOT]
    res, noise = run_root_compare(src, out_path, judged)
    same = [n for n in judged if res.get(n) == "same"]
    check("ROOT opens the rewritten file without warnings or recovery", "file" not in res and not noise,
          "; ".join(noise)[:200])
    check("ROOT's re-serialization of every rewritten object equals the original's",
          len(same) == len(judged), f"{len(same)}/{len(judged)} same (TCanvas, TGeoManager excluded, see "
          f"NONDETERMINISTIC_IN_ROOT); different: "
          + ", ".join(n for n in judged if res.get(n) != "same"))

    print("\n== 3. Creating and modifying objects from schemas")
    th1d = ro.default_object(codec, "TH1D")
    th1 = th1d["TH1"]
    th1["TNamed"]["fName"], th1["TNamed"]["fTitle"] = "made_by_codec", "TH1D built from its TStreamerInfo"
    nbins, contents = 4, [0.0, 1.0, 2.5, 4.0, 0.5, 0.0]  # underflow, 4 bins, overflow
    th1["fNcells"] = nbins + 2
    for ax, nb, hi in (("fXaxis", nbins, 4.0), ("fYaxis", 1, 1.0), ("fZaxis", 1, 1.0)):
        th1[ax]["TNamed"]["fName"] = ax[1:].lower()
        th1[ax]["fNbins"], th1[ax]["fXmin"], th1[ax]["fXmax"] = nb, 0.0, hi
    th1d["TArrayD"]["values"] = contents
    th1["fEntries"] = th1["fTsumw"] = sum(contents[1:5])
    th1["fBarWidth"], th1["fNormFactor"] = 1000, 0.0
    th1["fMaximum"] = th1["fMinimum"] = -1111.0
    new_path = os.path.join(BUILD, "codec_created.root")
    payload = ro.write_key_object(codec, th1d, ref._keylen("TH1D", "made_by_codec", th1["TNamed"]["fTitle"]))
    # modify: rename a TH1F read from the catalogue and change one bin
    k, h1f = decoded["h1f"]
    h1f["TH1"]["TNamed"]["fName"] = "renamed_h1f"
    h1f["TArrayF"]["values"][3] = 42.0
    payload2 = ro.write_key_object(codec, h1f, ref._keylen("TH1F", "renamed_h1f", k.title))
    ref.write_minimal_file(new_path, [("TH1D", "made_by_codec", th1["TNamed"]["fTitle"], payload),
                                      ("TH1F", "renamed_h1f", k.title, payload2)],
                           fname="codec_created.root", streamer_info_payload=si_bytes)
    out = root_eval(new_path, 'auto h = f.Get<TH1D>("made_by_codec"); auto g = f.Get<TH1F>("renamed_h1f"); '
                              'printf("CHECK %d %g %g %g %g %g %s|%s %g %g\\n", h->GetNbinsX(), h->GetBinContent(1), '
                              'h->GetBinContent(2), h->GetBinContent(3), h->GetEntries(), h->GetXaxis()->GetXmax(), '
                              'h->GetName(), g->GetName(), g->GetBinContent(3), g->GetEntries());')
    line = next((l for l in out.splitlines() if l.startswith("CHECK")), "")
    noise = [l for l in out.splitlines() if l.startswith(("Error", "Warning"))]
    check("ROOT reads the TH1D created from its schema: 4 bins, contents 1 2.5 4, entries 8, xmax 4",
          line.split()[1:7] == ["4", "1", "2.5", "4", "8", "4"] and not noise, line + " " + " ".join(noise)[:160])
    check("ROOT reads the modified TH1F: new name and bin 3 = 42", line.split()[7:9] == [
        "made_by_codec|renamed_h1f", "42"], line)
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
