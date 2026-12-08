// Writes, with ROOT itself, a tree `t` whose references name objects of the
// same entry: `named`, an unsplit TNamed "named <tag>:<e>", and `to_named`,
// a TRef to it, with a table of references (`TTree::BranchRef`) if `table`
// is set. Three entries; with `elsewhere` set, 400, and a branch `e` of
// ints (the entry's number) in small baskets kept in `<path minus
// .root>_e.root` (`TBranch::SetFile`). The table's basket stays in the
// tree's object, as `t.Write()` leaves it. Each fixture is written by a ROOT
// process of its own, so that their processes (`TProcessID`s) differ. The
// fixtures of `tests/merge.rs`.
//
//   root -b -q -l 'tests/cross/root_branch_ref.C("root_branch_ref.root", 1, 1, 0)'
//   root -b -q -l 'tests/cross/root_branch_ref.C("root_branch_ref_other.root", 4, 1, 0)'
//   root -b -q -l 'tests/cross/root_branch_ref.C("root_branch_ref_elsewhere.root", 2, 1, 1)'
//   root -b -q -l 'tests/cross/root_branch_ref.C("root_branch_ref_none.root", 3, 0, 0)'

#include <TBranch.h>
#include <TFile.h>
#include <TNamed.h>
#include <TRef.h>
#include <TString.h>
#include <TTree.h>

void root_branch_ref(const char *path, int tag, int table, int elsewhere)
{
   TFile f(path, "RECREATE");
   TTree t("t", "");
   TNamed *named = nullptr;
   TRef to_named;
   int entry = 0;
   t.Branch("named", &named, 32000, 0);
   t.Branch("to_named", "TRef", &to_named);
   const int n = elsewhere ? 400 : 3;
   if (elsewhere) {
      TString other(path);
      other.ReplaceAll(".root", "_e.root");
      t.Branch("e", &entry, "e/I", 1000)->SetFile(other.Data());
   }
   if (table)
      t.BranchRef();
   for (int e = 0; e < n; ++e) {
      named = new TNamed(Form("named %d:%d", tag, e), "");
      to_named = named;
      entry = e;
      t.Fill();
   }
   f.cd();
   t.Write();
}
