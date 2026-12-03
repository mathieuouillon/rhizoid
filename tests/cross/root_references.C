// Writes, with ROOT itself, references: in keys, a TRef to the TNamed `a`
// and a TRefArray of `a` and `b`, other keys; in a tree with a TBranchRef,
// at entry e, a TClonesArray of the TObjStrings "e:k" for k up to e, a TRef
// to the last and a TRefArray of those of even k. The fixture of
// `references_name_their_objects` in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_references.C("root_references.root")'

#include <TFile.h>
#include <TTree.h>
#include <TRef.h>
#include <TRefArray.h>
#include <TClonesArray.h>
#include <TObjString.h>
#include <TNamed.h>
void root_references(const char *path) {
   TFile f(path, "RECREATE", "", 0);
   TNamed a("a", "first"), b("b", "second");
   TRef ra(&a);
   TRefArray both;
   both.Add(&a);
   both.Add(&b);
   a.Write("a");
   b.Write("b");
   f.WriteTObject(&ra, "ref");
   f.WriteTObject(&both, "refs");
   TTree t("t", "");
   TClonesArray strings("TObjString");
   TRef last;
   TRefArray even;
   t.Branch("strings", &strings);
   t.Branch("last", "TRef", &last);
   t.Branch("even", "TRefArray", &even);
   t.BranchRef();
   for (int e = 0; e < 3; ++e) {
      strings.Clear();
      even.Clear();
      for (int k = 0; k <= e; ++k) {
         auto *s = new (strings[k]) TObjString(Form("%d:%d", e, k));
         if (k % 2 == 0) even.Add(s);
         last = s;
      }
      t.Fill();
   }
   t.Write();
}
