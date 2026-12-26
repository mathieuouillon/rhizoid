"""Fetch the corpus: ROOT-written test files from scikit-hep-testdata.

TTree and RNTuple files, about 48 MB, capped at 56 MB; in DIR/streamers, the
files of classes with hand-written streamers that `tests/custom_streamers.rs`
reads (KM3NeT, RooFit, TTime, TMatrixTSym, STAR's StIOEvent, MGDO's
classes; about 2 MB),
which uproot does not read whole; and, in DIR/geometries, the geometries
(`TGeoManager`) that `tests/geometry.rs` reads (nEXO's twice, EDepSim's;
about 22 MB), whose trees hold classes the files do not describe (nEXO's
SmartRef, which `tests/custom_streamers.rs` reads).
Usage: python fetch_corpus.py DIR [--all]
With --all, every .root file it knows (some 225, about 330 MB), uncapped and
all in DIR (no DIR/streamers, no DIR/geometries: the tests find them in DIR
too): the nightly `measure` job reads all of them (examples/measure.rs).
Then: RHIZOID_CORPUS=DIR RHIZOID_ORACLE_PYTHON=python cargo test --test corpus
(and --test rntuple, --test custom_streamers, --test geometry).
"""

import os
import shutil
import sys
import time

import skhep_testdata


def fetch(name, into):
    """The path of the file, asked for again when GitHub refuses it (503)."""
    for wait in (5, 20, 60):
        try:
            return skhep_testdata.data_path(name, cache_dir=into)
        except Exception as e:  # noqa: BLE001
            print("again in", wait, "s:", name, e)
            time.sleep(wait)
    return skhep_testdata.data_path(name, cache_dir=into)


out = sys.argv[1]
cap = 56 * 1024 * 1024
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
    # ROOT::VecOps::RVec<T>, and a vector with RVec's allocator
    "uproot-issue-589.root",
    "uproot-issue-172.root",
    "uproot-mc10events.root",
    "uproot-Event.root",
    # Baskets in the tree object, or a key alone (tests/cases/corpus_trees.toml)
    "uproot-issue187.root",
    "uproot-issue232.root",
    "uproot-issue60.root",
    "uproot-issue-750.root",
    "uproot-issue413.root",
    # ROOT 5's TFormula: TString* loops (loops.rs)
    "uproot-issue-181.root",
    # CoMPASS's histograms, with a TTime (custom_streamers.rs)
    "uproot-issue-861.root",
    # Written by Geant4's g4tools: a TList v4 of descriptions, trees of
    # ROOT 3's layout (tests/cases/g4tools.toml, update.rs)
    "uproot-from-geant4.root",
    "uproot-issue-250.root",
    # Branches switched off when the tree was copied (tests/cases/corpus_switched_off.toml)
    "uproot-issue327.root",
    # Empty branches of a type not read (tests/cases/empty.toml)
    "uproot-issue431.root",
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
        path = fetch(name, out)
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
# Every file is in DIR already: none again in DIR/streamers or
# DIR/geometries.
if every:
    sys.exit(0)

streamers = os.path.join(out, "streamers")
os.makedirs(streamers, exist_ok=True)
for name in [
    "uproot-issue407.root",
    "uproot-issue433-splitlevel2.root",
    "uproot-issue49.root",
    "uproot-issue-861.root",
    "uproot-issue-350.root",
    "uproot-issue-1610.root",
    # STAR's StIOEvent
    "uproot-issue-418.root",
    # MGDO's MGTEvent (custom_streamers.rs) and MGTRun, a key of a class
    # the file does not describe (objects.rs)
    "uproot-issue-607.root",
]:
    try:
        path = fetch(name, streamers)
    except Exception as e:  # noqa: BLE001
        print("failed", name, e)
        continue
    print(f"{os.path.getsize(path):>10}  streamers/{name}")

geometries = os.path.join(out, "geometries")
os.makedirs(geometries, exist_ok=True)
for name in ["uproot-issue475.root", "uproot-issue475b.root", "uproot-issue510b.root"]:
    try:
        path = fetch(name, geometries)
    except Exception as e:  # noqa: BLE001
        print("failed", name, e)
        continue
    print(f"{os.path.getsize(path):>10}  geometries/{name}")
