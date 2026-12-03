#!/usr/bin/env python3
"""Test 11: the remaining collection and member kinds (spec §6, §14), with a compiled class (collections_writer.C):
vector<bool>, bitset<20>, set, multiset<string>, unordered_set, unordered_map<string,int>, deque<Leaf>,
vector<vector<Leaf>>, map<int,vector<Leaf>> (nested member-wise), std::array<int,3>, enum class : short,
unique_ptr<Leaf>, Leaf*, Leaf* //->, Leaf[2], TString[3], Double32_t[2] //[0,1,10], Long64_t, TUUID.

  1. decode without ROOT: no opaque parts; values equal ROOT's own view (digest printed by the compiled class);
  2. byte-identical re-encode;
  3. member-wise -> object-wise conversion is byte-identical to ROOT's own object-wise output and reads back;
  4. edits written with the codec are read by ROOT.

    python3 format/tests/verify_collections.py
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
from verify_generic_codec import all_keys  # noqa: E402

FAILS = 0
LIB = os.path.join(HERE, "collections_writer_C.so")


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def root_digest(path):
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{LIB}"); collections_check("{path}");'],
                       capture_output=True, text=True)
    line = next((l for l in r.stdout.splitlines() if l.startswith("DIGEST")), "DIGEST <none>")
    noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
    return line, noise


def leaf(l):
    return f"{l['a']}{l['s'].items}"


def items(x):
    return x.items if isinstance(x, ro.Stl) else x


def codec_digest(ev):
    u = ev["uuid"]
    node = u["fNode"]
    uuid = (f"{u['fTimeLow']:08x}-{u['fTimeMid']:04x}-{u['fTimeHiAndVersion']:04x}-"
            f"{u['fClockSeqHiAndReserved']:02x}{u['fClockSeqLow']:02x}-" + "".join(f"{b:02x}" for b in node))
    d32 = [x[1] / 1024 for x in ev["d32a"]]  # [0,1,10]: a / (2^10 / 1)
    up = "null" if ev["up"] is None else leaf(ev["up"])
    ptr = "null" if ev["ptr"] is None else leaf(ev["ptr"])
    parts = [
        "DIGEST vb=" + "".join(str(1 if b else 0) for b in ev["vb"].items),
        "bits=" + "".join(str(b) for b in reversed(ev["bits"].items)),
        "si=" + "".join(f"{x}," for x in sorted(ev["si"].items)),
        "ms=" + "".join(f"{x}," for x in sorted(ev["ms"].items)),
        "us=" + "".join(f"{x}," for x in sorted(ev["us"].items)),
        "um=" + "".join(f"{k}:{v}," for k, v in sorted(ev["um"].items)),
        "dq=" + "".join(leaf(l) + "," for l in ev["dq"].items),
        "vvl=" + "".join("[" + "".join(leaf(l) + "," for l in v) + "]" for v in ev["vvl"].items),
        "mvl=" + "".join(f"{k}:[" + "".join(leaf(l) + "," for l in items(v)) + "]" for k, v in sorted(ev["mvl"].items,
                                                                                                  key=lambda kv: kv[0])),
        f"arr3={','.join(str(x) for x in ev['arr3'])}",
        f"sm={ev['sm']}",
        f"up={up}", f"ptr={ptr}", f"inl={leaf(ev['inl'])}",
        f"larr={leaf(ev['larr'][0])},{leaf(ev['larr'][1])}",
        f"tsa={','.join(ev['tsa'].items)}",
        f"d32a={d32[0]:g},{d32[1]:g}", f"l64={ev['l64']}", f"uuid={uuid}"]
    return " ".join(parts)


def load(path, name="event"):
    data = open(path, "rb").read()
    hdr, keys = all_keys(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    codec = ro.Codec(ro.streamer_infos(si))
    key = next(k for n, k in keys if n == name)
    kh, kb = ref.read_key_buffer(data, key.seek_key)
    ev, notes = ro.read_key_object(codec, kb, kh.keylen, "CollEvent")
    return codec, si, key, kh, kb, ev, notes


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "collections.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "collections_writer.C")}+("{src}")'],
                   check=True, capture_output=True, cwd=HERE)
    codec, si, key, kh, kb, ev, notes = load(src)
    data = open(src, "rb").read()
    sk = ref.read_key_buffer(data, rl.parse_file_header(data).seek_info)[0]
    si_payload = ro.write_key_object(ro.Codec(), si, sk.keylen)

    print("== 1. Decoding")
    check("decoded with no opaque parts", not notes, "; ".join(notes))
    rd, noise = root_digest(src)
    cd = codec_digest(ev)
    print("   ROOT : " + rd)
    print("   codec: " + cd)
    check("codec values equal ROOT's own view", rd == cd and not noise)
    check("std::array<int,3> is stored like int[3] (type 23, length 3); enum class : short as a 32-bit int",
          ev["arr3"] == [7, 8, 9] and ev["sm"] == 300)
    check("bitset<20>: Int32 N then N bytes, one per bit, bit 0 first", len(ev["bits"].items) == 20 and
          ev["bits"].items[0] == 1 and ev["bits"].items[19] == 1 and sum(ev["bits"].items) == 2)
    mvl = ev["mvl"]
    check("map<int,vector<Leaf>>: member-wise, and its vector<Leaf> values are nested member-wise",
          mvl.mw is not None and all(isinstance(v, ro.Stl) and v.mw for _, v in mvl.items))

    print("\n== 2. Byte-identical re-encode")
    check("CollEvent re-encodes byte-identically", ro.write_key_object(codec, ev, kh.keylen) == kb[kh.keylen:],
          f"{len(kb) - kh.keylen} bytes")

    print("\n== 3. Member-wise -> object-wise")
    ro.to_objectwise(ev)
    ow = ro.write_key_object(codec, ev, kh.keylen)
    ref_path = os.path.join(BUILD, "collections_objectwise_ref.root")
    subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{LIB}"); TVirtualStreamerInfo::SetStreamMemberWise(kFALSE); '
                    f'collections_writer("{ref_path}");'], check=True, capture_output=True)
    rdata = open(ref_path, "rb").read()
    rkey = next(k for n, k in all_keys(rdata)[1] if n == "event")
    rkh, rkb = ref.read_key_buffer(rdata, rkey.seek_key)
    # The TUUID member is fixed in the writer, so the two payloads are directly comparable.
    check("object-wise conversion is byte-identical to ROOT's own object-wise output",
          ow == rkb[rkh.keylen:], f"{len(ow)} vs {len(rkb) - rkh.keylen} bytes")
    path_ow = os.path.join(BUILD, "collections_as_objectwise.root")
    ref.write_minimal_file(path_ow, [(key.class_name, key.name, key.title, ow)], streamer_info_payload=si_payload)
    rd2, noise = root_digest(path_ow)
    check("ROOT reads the object-wise rewrite as the same object", rd2 == rd and not noise, " ".join(noise)[:160])

    print("\n== 4. Edits")
    codec, si, key, kh, kb, ev, notes = load(src)
    new = ro.default_object(codec, "Leaf")
    new["a"], new["s"] = 99, ro.Stl(10, "new")
    ev["dq"].items.append(new)
    ev["bits"].items[5] = 1
    ev["si"].items.append(42)
    ev["um"].items.append(("z", 3))
    ev["sm"] = 2
    ev["up"] = None
    ev["arr3"][1] = -8
    path_ed = os.path.join(BUILD, "collections_edited.root")
    ref.write_minimal_file(path_ed, [(key.class_name, key.name, key.title, ro.write_key_object(codec, ev, kh.keylen))],
                           streamer_info_payload=si_payload)
    rd3, noise = root_digest(path_ed)
    print("   ROOT : " + rd3)
    check("ROOT reads the edits (new deque Leaf, bit 5, set 42, map z:3, enum 2, null unique_ptr, arr3[1] = -8)",
          rd3 == codec_digest(ev) and not noise, " ".join(noise)[:160])
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
