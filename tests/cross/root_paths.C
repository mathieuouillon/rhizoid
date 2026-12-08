// Writes, with ROOT itself, a tree whose branch `x` keeps its baskets in a
// file of a sibling directory (TBranch::SetFile), named with `..`: the
// fixture of `tests/basket_files.rs`.
//
//   root -b -q -l 'tests/cross/root_paths.C("crates/rhizoid-io/tests/data/paths")'
//
// writes `<dir>/trees/root_paths.root`, whose `x` is in
// `<dir>/baskets/root_paths_baskets.root`. The name is stored as
// `./././…/../baskets/root_paths_baskets.root`, 334 bytes (150 `./`),
// uncompressed: the leading `./` leave room for the tests to put another
// name of the same length in its place, such as an absolute path in a
// temporary directory, however long its name.

#include <TFile.h>
#include <TString.h>
#include <TSystem.h>
#include <TTree.h>

void root_paths(const char *dir)
{
   TString trees = TString(dir) + "/trees";
   gSystem->mkdir(trees, true);
   gSystem->mkdir(TString(dir) + "/baskets", true);
   TString other;
   for (int i = 0; i < 150; ++i)
      other += "./";
   other += "../baskets/root_paths_baskets.root";
   // From the tree's directory, which ROOT names the other file from.
   TString cwd = gSystem->WorkingDirectory();
   gSystem->ChangeDirectory(trees);
   {
      TFile f("root_paths.root", "RECREATE", "", 0);
      Int_t x;
      Double_t y;
      TTree t("paths", "a branch with its baskets in a sibling directory");
      // Small baskets, so that some are written, and not kept in the tree.
      t.Branch("x", &x, "x/I", 1000)->SetFile(other);
      t.Branch("y", &y, "y/D");
      for (int e = 0; e < 1000; ++e) {
         x = 5 * e - 11;
         y = 0.25 * e;
         t.Fill();
      }
      f.cd();
      t.Write();
   }
   gSystem->ChangeDirectory(cwd);
}
