// Writes, with ROOT itself, a tree with a TBranchRef whose references name
// objects of other branches of the same entry, and of other entries. At
// entry e: `hits`, a split TClonesArray of the TNamed "hit e:k" for k up
// to e; `named`, an unsplit TNamed "named e"; `to_hit`, a TRef to the last
// hit; `to_named`, a TRef to `named`; `to_previous`, a TRef to the `named`
// of entry e-1 (none at entry 0), which ROOT does not follow (TBranchRef
// reads the entry a reference was read from); `all`, a TRefArray of the
// hits of even k, `named`, and the `named` of entry e-1. The fixture of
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
   TNamed *named = nullptr, *previous = nullptr;
   TRef to_hit, to_named, to_previous;
   TRefArray all;
   t.Branch("hits", &hits);
   t.Branch("named", &named, 32000, 0);
   t.Branch("to_hit", "TRef", &to_hit);
   t.Branch("to_named", "TRef", &to_named);
   t.Branch("to_previous", "TRef", &to_previous);
   t.Branch("all", "TRefArray", &all);
   t.BranchRef();
   for (int e = 0; e < 3; ++e) {
      hits.Clear();
      all.Clear();
      named = new TNamed(Form("named %d", e), "");
      for (int k = 0; k <= e; ++k) {
         auto *h = new (hits[k]) TNamed(Form("hit %d:%d", e, k), "");
         if (k % 2 == 0) all.Add(h);
         to_hit = h;
      }
      to_named = named;
      all.Add(named);
      to_previous = previous;
      if (previous) all.Add(previous);
      t.Fill();
      previous = named;
   }
   t.Write();
}
