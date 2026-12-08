// Writes, with ROOT itself, a tree with a TBranchRef whose references name
// objects of other branches of the same entry, and of other entries. At
// entry e: `hits`, a split TClonesArray of the TNamed "hit e:k" for k up
// to e; `named`, an unsplit TNamed "named e"; `split`, a TNamed "split e"
// split by default, whose table entry names its `fBits` sub-branch;
// `to_hit`, a TRef to the last hit; `to_named`, a TRef to `named`;
// `to_split`, a TRef to `split`; `to_previous`, a TRef to the `named` of
// entry e-1 (none at entry 0), which TBranchRef does not look for (it reads
// the table of the reference's entry); `all`, a TRefArray of the hits of
// even k, `named`, and the `named` of entry e-1. Uncompressed: the tests
// find the table's entries by their bytes. The fixture of
// `references_of_a_tree_entry_*` in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_tree_references.C("root_tree_references.root")'

#include <TFile.h>
#include <TTree.h>
#include <TRef.h>
#include <TRefArray.h>
#include <TClonesArray.h>
#include <TNamed.h>
void root_tree_references(const char *path) {
   TFile f(path, "RECREATE", "", 0);
   TTree t("t", "");
   TClonesArray hits("TNamed");
   TNamed *named = nullptr, *previous = nullptr, *split = nullptr;
   TRef to_hit, to_named, to_split, to_previous;
   TRefArray all;
   t.Branch("hits", &hits);
   t.Branch("named", &named, 32000, 0);
   t.Branch("split", &split);
   t.Branch("to_hit", "TRef", &to_hit);
   t.Branch("to_named", "TRef", &to_named);
   t.Branch("to_split", "TRef", &to_split);
   t.Branch("to_previous", "TRef", &to_previous);
   t.Branch("all", "TRefArray", &all);
   t.BranchRef();
   for (int e = 0; e < 3; ++e) {
      hits.Clear();
      all.Clear();
      named = new TNamed(Form("named %d", e), "");
      split = new TNamed(Form("split %d", e), "");
      for (int k = 0; k <= e; ++k) {
         auto *h = new (hits[k]) TNamed(Form("hit %d:%d", e, k), "");
         if (k % 2 == 0) all.Add(h);
         to_hit = h;
      }
      to_named = named;
      to_split = split;
      all.Add(named);
      to_previous = previous;
      if (previous) all.Add(previous);
      t.Fill();
      previous = named;
   }
   t.Write();
}
