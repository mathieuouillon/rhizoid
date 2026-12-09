// Writes, with ROOT itself, a tree `t` of ints `a` and `b`. With `full`
// unset: 400 entries, a = 100 + e for each; b = -(100 + e) for the first
// 300 only (filled with the tree, then `a` filled alone, `TBranch::Fill`):
// a branch with fewer entries than its tree, in small baskets, in `<path minus .root>_b.root`
// (`TBranch::SetFile`). With `full` set, three entries of both, a = 900 + e,
// b = -(900 + e), all in this file. The fixtures of `tests/merge.rs`.
//
//   root -b -q -l 'tests/cross/root_short_branch.C("root_short_branch.root", 0)'
//   root -b -q -l 'tests/cross/root_short_branch.C("root_short_branch_full.root", 1)'

#include <TBranch.h>
#include <TFile.h>
#include <TString.h>
#include <TTree.h>

void root_short_branch(const char *path, int full)
{
   TFile f(path, "RECREATE");
   TTree t("t", "");
   int a = 0, b = 0;
   TBranch *ba = t.Branch("a", &a, "a/I");
   // Small baskets for `b`, so that they are written, not kept in the tree.
   TBranch *bb = t.Branch("b", &b, "b/I", full ? 32000 : 1000);
   if (full) {
      for (int e = 0; e < 3; ++e) {
         a = 900 + e;
         b = -(900 + e);
         t.Fill();
      }
   } else {
      TString other(path);
      other.ReplaceAll(".root", "_b.root");
      bb->SetFile(other.Data());
      for (int e = 0; e < 300; ++e) {
         a = 100 + e;
         b = -(100 + e);
         t.Fill();
      }
      for (int e = 300; e < 400; ++e) {
         a = 100 + e;
         ba->Fill();
      }
      t.SetEntries(400);
   }
   f.cd();
   t.Write();
}
