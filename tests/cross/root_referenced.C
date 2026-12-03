// Writes, with ROOT itself, split objects that a TRef refers to in some
// entries: the split `fBits` of a referenced object holds `kIsReferenced`,
// then the object's process ID (two bytes more). The fixture of
// `tests/referenced.rs`, which checks every value.
//
//   root -b -q -l 'tests/cross/root_referenced.C+("crates/rhizoid-io/tests/data/root_referenced.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TNamed.h>
#include <TObject.h>
#include <TRef.h>
#include <TTree.h>

class RefHolder : public TObject {
public:
   Int_t fId = 0;
   TRef fRef;
   ClassDef(RefHolder, 1)
};

// Entry e: `target` titled "title<e>", referenced in even entries; the
// TClonesArray `targets` holds e % 3 TNamed, the first referenced in odd
// entries.
void root_referenced(const char *path)
{
   TFile f(path, "RECREATE");
   TTree t("t", "referenced split objects");
   t.BranchRef();
   auto *target = new TNamed("target", "t");
   auto *targets = new TClonesArray("TNamed");
   auto *holder = new RefHolder;
   t.Branch("target", &target, 32000, 99);
   t.Branch("targets", &targets, 32000, 99);
   t.Branch("holder", &holder, 32000, 0);
   for (int e = 0; e < 6; ++e) {
      delete target;
      target = new TNamed("target", Form("title%d", e));
      targets->Clear();
      for (int k = 0; k < e % 3; ++k)
         new ((*targets)[k]) TNamed(Form("n%d.%d", e, k), "t");
      holder->fId = e;
      holder->fRef = nullptr;
      if (e % 2 == 0)
         holder->fRef = target;
      else if (targets->GetEntriesFast() > 0)
         holder->fRef = targets->At(0);
      t.Fill();
   }
   t.Write();
}
