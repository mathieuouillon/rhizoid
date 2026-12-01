// Writes, with ROOT itself, a tree `t` (`x`, the entry) whose first cycle is
// kept as a backup: `t;1` of 100 entries and `t;2` of 150, on the same
// baskets. The fixture of `tests/gaps.rs`.
//
//   root -b -q -l 'tests/cross/root_cycles.C("root_cycles.root")'

#include <TFile.h>
#include <TTree.h>

void root_cycles(const char *path)
{
   TFile f(path, "RECREATE", "", 101);
   Int_t x;
   TTree t("t", "t");
   t.Branch("x", &x, "x/I", 4000);
   for (x = 0; x < 100; ++x)
      t.Fill();
   t.FlushBaskets();
   t.Write();
   for (; x < 150; ++x)
      t.Fill();
   t.Write();
   f.Close();
}
