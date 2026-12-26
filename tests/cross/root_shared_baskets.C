// Writes, with ROOT itself, trees whose removal must not free what others
// use. The fixture of `tests/remove.rs`.
//
// `t`, `backup` and `d/t` are one tree (`x`, 7 e), written three times: three
// keys, on the same baskets. `elsewhere` (`x`, 7 e) keeps its baskets in
// another file, `<path without .root>_x.root`, where they are at the places
// that the baskets of `kept` (`y`, 3 e) have in this one.
//
// Run where it is to be, as the file names the other one as this does:
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_shared_baskets.C("root_shared_baskets.root")'

#include <TDirectory.h>
#include <TFile.h>
#include <TString.h>
#include <TTree.h>

void root_shared_baskets(const char *path)
{
   const Int_t entries = 1000;
   TFile f(path, "RECREATE", "", 101);
   Int_t x, y;
   TTree kept("kept", "kept");
   kept.Branch("y", &y, "y/I", 1000);
   for (Int_t e = 0; e < entries; ++e) {
      y = 3 * e;
      kept.Fill();
   }
   kept.Write();

   TString other(path);
   other.ReplaceAll(".root", "_x.root");
   TTree elsewhere("elsewhere", "elsewhere");
   elsewhere.Branch("x", &x, "x/I", 1000)->SetFile(other.Data());
   for (Int_t e = 0; e < entries; ++e) {
      x = 7 * e;
      elsewhere.Fill();
   }
   elsewhere.Write();

   TTree t("t", "t");
   t.Branch("x", &x, "x/I", 1000);
   for (Int_t e = 0; e < entries; ++e) {
      x = 7 * e;
      t.Fill();
   }
   t.Write();
   t.Write("backup");
   f.mkdir("d")->cd();
   t.Write();
   f.Close();
}
