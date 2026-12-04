// A tree of objects split, one member a pointer to a list holding an object
// twice and the object holding the list: ROOT maps, in the member's
// entries, the object holding it first (at 1), and the list's objects
// after. And a tree of objects split one level, of a member and a base
// (each a branch, unsplit) that point to the object they are in. Writes crates/rhizoid-io/tests/data/root_holders.root, compiled
// for its dictionary:
//
//   root -l -b -q 'tests/cross/root_holders.C+("crates/rhizoid-io/tests/data/root_holders.root")'

#include <TFile.h>
#include <TList.h>
#include <TNamed.h>
#include <TTree.h>
// An object that points to the one it is in.
class Inner : public TObject {
public:
   TObject *fOwner = nullptr;
   Int_t fX = 0;
   ClassDefOverride(Inner, 1);
};

// A base that points to the object it is part of.
class Owned : public TObject {
public:
   TObject *fSelf = nullptr;
   ClassDefOverride(Owned, 1);
};

// An object of such a member and such a base.
class Outer : public Owned {
public:
   Inner fInner;
   Int_t fN = 0;
   ClassDefOverride(Outer, 1);
};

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
   // Split one level: the member and the base, a branch each, unsplit.
   TTree outers("outers", "an embedded member and a base pointing to their owner");
   auto o = new Outer;
   outers.Branch("o", &o, 32000, 1);
   for (int i = 0; i < 2; ++i) {
      o->fN = i;
      o->fInner.fX = 10 + i;
      o->fInner.fOwner = o;
      o->fSelf = o;
      outers.Fill();
   }
   outers.Write();
   f.Close();
}
