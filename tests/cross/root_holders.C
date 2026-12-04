// A tree of objects split, one member a pointer to a list holding an object
// twice and the object holding the list: ROOT maps, in the member's
// entries, the object holding it first (at 1), and the list's objects
// after. Writes crates/rhizoid-io/tests/data/root_holders.root, compiled
// for its dictionary:
//
//   root -l -b -q 'tests/cross/root_holders.C+("crates/rhizoid-io/tests/data/root_holders.root")'

#include <TFile.h>
#include <TList.h>
#include <TNamed.h>
#include <TTree.h>
class Holder : public TObject {
public:
   Int_t fN = 0;
   TList *fList = nullptr;
   ClassDefOverride(Holder, 1);
};
void root_holders(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   TTree t("holders", "holders whose lists hold them");
   auto h = new Holder;
   t.Branch("h", &h, 32000, 99);
   for (int i = 0; i < 2; ++i) {
      h->fN = i;
      h->fList = new TList;
      auto a = new TNamed(Form("a%d", i), "twice");
      h->fList->Add(a);
      h->fList->Add(a);
      h->fList->Add(h);
      t.Fill();
   }
   t.Write();
   f.Close();
}
