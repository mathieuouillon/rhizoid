"""Fetch the corpus: ROOT-written test files from scikit-hep-testdata.

TTree and RNTuple files, about 44 MB, capped at 50 MB.
Usage: python fetch_corpus.py DIR
With --all, every .root file it knows (some 225, about 330 MB), uncapped:
the nightly `measure` job reads all of them (examples/measure.rs).
Then: RHIZOID_CORPUS=DIR RHIZOID_ORACLE_PYTHON=python cargo test --test corpus
(and --test rntuple).
"""

import os
import shutil
import sys

import skhep_testdata

out = sys.argv[1]
cap = 50 * 1024 * 1024
every = "--all" in sys.argv[2:]
names = [
    "uproot-HZZ.root",
    "uproot-Zmumu.root",
    "uproot-simple.root",
    "uproot-leaflist.root",
    "uproot-small-flat-tree.root",
    "uproot-sample-6.20.04-zlib.root",
    "uproot-sample-6.20.04-lz4.root",
    "uproot-sample-6.08.04-lzma.root",
    "uproot-sample-5.30.00-zlib.root",
    "uproot-sample-5.23.02-zlib.root",
    "uproot-small-evnt-tree-fullsplit.root",
    "uproot-small-evnt-tree-nosplit.root",
    "uproot-stl_containers.root",
    "uproot-vectorVectorDouble.root",
    "uproot-HZZ-objects.root",
    "uproot-small-dy-withoffsets.root",
    "uproot-small-dy-nooffsets.root",
    "uproot-double32-float16.root",
    "uproot-demo-double32.root",
    "uproot-foriter.root",
    "uproot-nesteddirs.root",
    "uproot-issue21.root",
    "uproot-mc10events.root",
    "uproot-Event.root",
    # RNTuple, written by ROOT (format 1.0.0.0 to 1.0.1.0)
    "Run2012BC_DoubleMuParked_Muons_1000evts_rntuple_v1-0-0-0.root",
    "cmsopendata2015_ttbar_19980_NANOAOD_RNTupleImporter_rntuple_v1-0-0-1.root",
    "ntpl001_staff_rntuple_v1-0-0-0.root",
    "ntpl001_staff_rntuple_v1-0-1-0.root",
    "rntviewer-testfile-multiple-rntuples-v1-0-0-0.root",
    "rntviewer-testfile-uncomp-single-rntuple-v1-0-0-0.root",
    "test_1jag_int_float_rntuple_v1-0-0-0.root",
    "test_atomic_bitset_rntuple_v1-0-0-0.root",
    "test_bit_rntuple_v1-0-0-0.root",
    "test_class_inheritance_rntuple_v1-0-0-1.root",
    "test_emptystruct_invalidvar_rntuple_v1-0-0-0.root",
    "test_extension_columns_rntuple_v1-0-0-0.root",
    "test_float_types_rntuple_v1-0-0-0.root",
    "test_index_multicluster_rntuple_v1-0-0-0.root",
    "test_int_5e4_rntuple_v1-0-0-0.root",
    "test_int_float_rntuple_v1-0-0-0.root",
    "test_int_multicluster_rntuple_v1-0-0-0.root",
    "test_int_vfloat_tlv_vtlv_rntuple_v1-0-0-0.root",
    "test_multiple_cluster_groups_rntuple_v1-0-0-0.root",
    "test_multiple_representations_rntuple_v1-0-0-0.root",
    "test_nested_structs_rntuple_v1-0-0-0.root",
    "test_split_3e4_rntuple_v1-0-0-0.root",
    "test_splitint_rntuple_v1-0-1-0.root",
    "test_stl_containers_rntuple_v1-0-0-0.root",
    "uproot-physlite-rntuple_v1-0-0-0.root",
]
if every:
    names = sorted(n for n in skhep_testdata.known_files if n.endswith(".root"))
    cap = float("inf")
os.makedirs(out, exist_ok=True)
total = 0
for name in names:
    if total >= cap:
        print("cap reached, skipping", name)
        continue
    try:
        path = skhep_testdata.data_path(name, cache_dir=out)
    except Exception as e:  # noqa: BLE001
        print("failed", name, e)
        continue
    # A file the package ships is not in the cache: copied there.
    if os.path.dirname(os.path.abspath(path)) != os.path.abspath(out):
        shutil.copyfile(path, os.path.join(out, name))
        path = os.path.join(out, name)
    size = os.path.getsize(path)
    total += size
    print(f"{size:>10}  {name}")
    if total > cap:
        os.remove(path)
        total -= size
        print("removed (over cap)", name)
print("total", total)
