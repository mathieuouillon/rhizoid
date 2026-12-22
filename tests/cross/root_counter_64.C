// Writes, with ROOT itself, arrays counted by 64-bit leaves: `a[nl]/F`,
// counted by `nl/L` (signed), and `b[nu]/F`, counted by `nu/l`
// (unsigned), over 2 entries: the fixture of
// `offsets_are_made_from_64_bit_counters` in crates/rhizoid-io/src/tree/mod.rs.
// Plain C++, no dictionary.
//
//   root -b -q -l 'tests/cross/root_counter_64.C("crates/rhizoid-io/tests/data/root_counter_64.root")'

#include <TFile.h>
#include <TTree.h>

void root_counter_64(const char *path)
{
   TFile f(path, "RECREATE");
   TTree t("t", "64-bit counters");
   Long64_t nl = 0;
   ULong64_t nu = 0;
   Float_t a[3] = {};
   Float_t b[3] = {};
   t.Branch("nl", &nl, "nl/L");
   t.Branch("nu", &nu, "nu/l");
   t.Branch("a", a, "a[nl]/F");
   t.Branch("b", b, "b[nu]/F");
   // Entry 0: a = {1}, b = {2, 3}; entry 1: a = {4, 5}, b = {6}.
   nl = 1;
   nu = 2;
   a[0] = 1;
   b[0] = 2;
   b[1] = 3;
   t.Fill();
   nl = 2;
   nu = 1;
   a[0] = 4;
   a[1] = 5;
   b[0] = 6;
   t.Fill();
   t.Write();
   f.Close();
}
