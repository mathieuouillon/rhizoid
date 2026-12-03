#!/usr/bin/env python3
"""Test 9: member-wise collections (spec §6.5, §14.11) in the general codec (rootobject.py).

memberwise_writer.C (compiled with ACLiC, so ROOT streams with real dictionaries) writes an MwEvent whose
collections of a class (vector<Hit>, map<int,Hit>, vector<pair<int,string>>, list<Hit>, vector<Hit>[2]) are stored
member-wise; Hit has a base class, a Double32_t with range, a nested vector<double> and a std::string.

  1. decode without ROOT: no opaque parts, values equal ROOT's own view (a digest printed by the compiled class);
  2. byte-identical re-encode;
  3. switch every collection to object-wise (mw = None), write, and ROOT reads the same object;
  4. edit (append a Hit built from its schema, add a map entry and a tag), write member-wise, ROOT reads the edits.

    python3 format/tests/verify_memberwise.py
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
from verify_generic_codec import all_keys  # noqa: E402

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def root_digest(path):
    lib = os.path.join(HERE, "memberwise_writer_C.so")
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{lib}"); memberwise_check("{path}");'],
                       capture_output=True, text=True)
    line = next((l for l in r.stdout.splitlines() if l.startswith("DIGEST")), "DIGEST <none>")
    noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
    return line, noise


def charge(x):  # Double32_t //[0,10,8] stored as ("u", a): x = 0 + a / (2^8 / 10)
    return x[1] * 10 / 256 if x[0] == "u" else x[1]


def codec_digest(ev):
    def hit(h):
        return f"[{h['HitBase']['layer']} {h['id']} {h['energy']:g} {charge(h['charge']):g} " \
               f"{len(h['samples'].items)} {h['label'].items}]"
    parts = [f"DIGEST hits={len(ev['hits'].items)}"] + [hit(h) for h in ev["hits"].items]
    parts.append(f"empty={len(ev['empty'].items)} byId={len(ev['byId'].items)}")
    parts += [f"{{{k}:{h['id']} {h['label'].items}}}" for k, h in sorted(ev["byId"].items, key=lambda kv: kv[0])]
    parts.append(f"tags={len(ev['tags'].items)}")
    parts += [f"({k} {s})" for k, s in ev["tags"].items]
    parts.append(f"list={len(ev['hitList'].items)}")
    parts += [f"<{h['id']}>" for h in ev["hitList"].items]
    a0, a1 = ev["pair2"].items
    parts.append(f"arr={len(a0)}/{len(a1)}")
    parts += [f"#{h['id']}" for h in a0 + a1]
    return " ".join(parts)


def write_with(codec, ev, key, path, si_payload):
    payload = ro.write_key_object(codec, ev, key.keylen)
    ref.write_minimal_file(path, [(key.class_name, key.name, key.title, payload)], fname=os.path.basename(path),
                           streamer_info_payload=si_payload)


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "memberwise.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "memberwise_writer.C")}+("{src}")'],
                   check=True, capture_output=True, cwd=HERE)
    data = open(src, "rb").read()
    hdr, keys = all_keys(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    si_payload = ro.write_key_object(ro.Codec(), si, sk.keylen)
    codec = ro.Codec(ro.streamer_infos(si))
    key = next(k for n, k in keys if n == "event")
    kh, kb = ref.read_key_buffer(data, key.seek_key)
    ev, notes = ro.read_key_object(codec, kb, kh.keylen, "MwEvent")

    print("== 1. Decoding member-wise collections")
    mw = {n: ev[n].mw for n in ("hits", "empty", "byId", "tags", "hitList", "pair2")}
    check("all six collections are stored member-wise (version has 0x4000)", all(mw.values()),
          ", ".join(f"{n}:{m['vclass']} v{m['vversion']}" + (f"+checksum 0x{m['vchecksum']:08x}" if m["vchecksum"] is not None else "")
                    for n, m in mw.items() if m))
    check("pair<int,Hit> has no TStreamerInfo in the file: version 0 + checksum, layout synthesised",
          mw["byId"]["vversion"] == 0 and mw["byId"]["vchecksum"] is not None and codec.find_schema("pair<int,Hit>") is None)
    check("decoded with no opaque parts", not notes, "; ".join(notes))
    rd, noise = root_digest(src)
    cd = codec_digest(ev)
    print("   ROOT : " + rd)
    print("   codec: " + cd)
    check("codec values equal ROOT's own view of the object", rd == cd and not noise)

    print("\n== 2. Byte-identical re-encode")
    check("member-wise MwEvent re-encodes byte-identically", ro.write_key_object(codec, ev, kh.keylen) == kb[kh.keylen:],
          f"{len(kb) - kh.keylen} bytes")

    print("\n== 3. Switch every collection to object-wise storage")
    for n in mw:
        ev[n].mw = None
    path_ow = os.path.join(BUILD, "memberwise_as_objectwise.root")
    write_with(codec, ev, key, path_ow, si_payload)
    ow_bytes = ro.write_key_object(codec, ev, kh.keylen)
    check("object-wise encoding differs from member-wise (different byte layout)", ow_bytes != kb[kh.keylen:],
          f"{len(ow_bytes)} vs {len(kb) - kh.keylen} bytes")
    rd2, noise = root_digest(path_ow)
    check("ROOT reads the object-wise rewrite as the same object", rd2 == rd and not noise, " ".join(noise)[:200])
    ref_path = os.path.join(BUILD, "objectwise_ref.root")  # ROOT itself, member-wise streaming switched off
    lib = os.path.join(HERE, "memberwise_writer_C.so")
    subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{lib}"); '
                    f'TVirtualStreamerInfo::SetStreamMemberWise(kFALSE); memberwise_writer("{ref_path}");'],
                   check=True, capture_output=True)
    rdata = open(ref_path, "rb").read()
    rkey = next(k for n, k in all_keys(rdata)[1] if n == "event")
    rkh, rkb = ref.read_key_buffer(rdata, rkey.seek_key)
    check("codec's object-wise encoding is byte-identical to ROOT's own (SetStreamMemberWise(kFALSE))",
          ow_bytes == rkb[rkh.keylen:] and rkh.keylen == kh.keylen, f"{len(ow_bytes)} vs {len(rkb) - rkh.keylen} bytes")
    ev2, notes2 = ro.read_key_object(codec, kb[:kh.keylen] + ow_bytes, kh.keylen, "MwEvent")
    check("codec reads its object-wise rewrite back: no member-wise flags, same values",
          not any(ev2[n].mw for n in mw) and codec_digest(ev2) == cd and not notes2)

    print("\n== 4. Edit and write member-wise")
    for n in mw:
        ev[n].mw = mw[n]
    new = ro.default_object(codec, "Hit")
    new["HitBase"]["layer"], new["id"], new["energy"] = 20, 999, 9.5
    new["charge"] = ("u", 64)  # 64 * 10 / 256 = 2.5
    new["samples"] = ro.Stl(10, [1.0, 2.0, 3.0])
    new["label"] = ro.Stl(10, "new")
    ev["hits"].items.append(new)
    ev["byId"].items.append((9, new))  # the same object twice: written once, then as a back-reference? (no: by value)
    ev["tags"].items.append((3, "three"))
    path_ed = os.path.join(BUILD, "memberwise_edited.root")
    write_with(codec, ev, key, path_ed, si_payload)
    rd3, noise = root_digest(path_ed)
    expected = codec_digest(ev)
    print("   ROOT : " + rd3)
    check("ROOT reads the edited member-wise object: 4 hits, new map entry 9, tag 'three'",
          rd3 == expected and "hits=4" in rd3 and "{9:999 new}" in rd3 and "(3 three)" in rd3 and not noise,
          " ".join(noise)[:200])
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
