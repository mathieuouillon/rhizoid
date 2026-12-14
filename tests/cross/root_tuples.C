// Writes, with ROOT itself on Linux, a `std::tuple` in an object and in a
// vector in it: libstdc++ lays a `std::tuple` out backwards, so ROOT lists
// its members last first (`_2`, `_1`, `_0`). One object, key `h`, and a
// tree `t` of three entries with the class split (branch `s`) and kept
// whole (branch `w`). The fixture of `tests/tuples.rs`. Made in
// `rootproject/root:6.38.00-ubuntu25.10`:
//
//   root -b -q -l 'tests/cross/root_tuples.C+("crates/rhizoid-io/tests/data/root_tuples.root")'

#include <TFile.h>
#include <TTree.h>

#include <tuple>
#include <vector>

struct TupHolder {
   std::tuple<int, double, short> t;
   std::vector<std::tuple<int, double, short>> v;
   ClassDef(TupHolder, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class std::tuple<int, double, short>+;
#pragma link C++ class std::vector<std::tuple<int, double, short>>+;
#endif

void root_tuples(const char *path)
{
   TFile f(path, "RECREATE");
   TupHolder h;
   h.t = std::make_tuple(7, 2.5, short(-3));
   for (int i = 0; i < 3; ++i)
      h.v.emplace_back(10 + i, 0.5 * i, short(100 + i));
   f.WriteObjectAny(&h, "TupHolder", "h");
   TTree tree("t", "tuples");
   TupHolder e;
   tree.Branch("s", &e, 32000, 99);
   tree.Branch("w", &e, 32000, 0);
   for (int k = 0; k < 3; ++k) {
      e.t = std::make_tuple(k, 1.5 * k, short(-k));
      e.v.clear();
      for (int i = 0; i < k; ++i)
         e.v.emplace_back(k + i, 0.25 * i, short(i));
      tree.Fill();
   }
   tree.Write();
}
