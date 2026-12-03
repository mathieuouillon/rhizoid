// Writes, with ROOT itself, a tree copied with some branches switched off
// (`SetBranchStatus(.., 0)` on the copy before it is filled): they are kept,
// with `kDoNotProcess`, no entry and no basket, as in uproot-issue327 or an
// LHCb masterclass `DecayTree`. Tree `copy`, 5 entries: `v`, a split
// `TClonesArray` of `TVector3` (entry i: i of them, (i, j + 0.5, i j)),
// whose `v.fZ` is off; `both`, a split `Both` (bases `Left` and `Right`, member
// `fB`), whose base `Left` is off. In ROOT's reading (printed below) they
// keep what their constructor gave them. The fixture of `tests/switched_off.rs`.
// (`CloneTree(-1)` drops a branch switched off on the original instead.)
//
//   root -b -q -l 'tests/cross/root_switched_off.C+("crates/rhizoid-io/tests/data/root_switched_off.root")'

#include <TBranch.h>
#include <TClonesArray.h>
#include <TFile.h>
#include <TTree.h>
#include <TVector3.h>
#include <cstdio>

class Left {
public:
   Int_t fL = 0;
   virtual ~Left() = default;
   ClassDef(Left, 1)
};

class Right {
public:
   Float_t fR = 0;
   virtual ~Right() = default;
   ClassDef(Right, 1)
};

class Both : public Left, public Right {
public:
   Int_t fB = 0;
   ClassDef(Both, 1)
};

static void show(TTree *c)
{
   for (auto *o : *c->GetListOfBranches()) {
      auto *b = (TBranch *)o;
      std::printf("%s %lld wb %d off %d\n", b->GetName(), b->GetEntries(), b->GetWriteBasket(), b->TestBit(BIT(10)));
      for (auto *s : *b->GetListOfBranches()) {
         auto *sb = (TBranch *)s;
         std::printf("  %s %s %lld wb %d off %d\n", sb->ClassName(), sb->GetName(), sb->GetEntries(), sb->GetWriteBasket(), sb->TestBit(BIT(10)));
         for (auto *s2 : *sb->GetListOfBranches()) {
            auto *sb2 = (TBranch *)s2;
            std::printf("    %s %lld wb %d off %d\n", sb2->GetName(), sb2->GetEntries(), sb2->GetWriteBasket(), sb2->TestBit(BIT(10)));
         }
      }
   }
}

void root_switched_off(const char *path)
{
   TFile f(path, "RECREATE", "", 101);
   TClonesArray *v = new TClonesArray("TVector3");
   Both *both = new Both;
   TTree t("full", "");
   t.SetDirectory(nullptr);
   t.Branch("v", &v, 32000, 99);
   t.Branch("both", &both, 32000, 99);
   for (int i = 0; i < 5; ++i) {
      v->Clear();
      for (int j = 0; j < i; ++j)
         new ((*v)[j]) TVector3(i, j + 0.5, i * j);
      both->fL = i;
      both->fR = i * 0.5f;
      both->fB = 10 * i;
      t.Fill();
   }
   TTree *c = t.CloneTree(0);
   c->SetName("copy");
   c->SetDirectory(&f);
   c->SetBranchStatus("v.fZ", 0);
   c->SetBranchStatus("Left", 0);
   for (int i = 0; i < 5; ++i) {
      t.GetEntry(i);
      c->Fill();
   }
   show(c);
   f.cd();
   c->Write();
   f.Close();

   // ROOT's reading of the copy, entry by entry.
   TFile in(path);
   auto *r = in.Get<TTree>("copy");
   TClonesArray *rv = nullptr;
   Both *rb = nullptr;
   r->SetBranchAddress("v", &rv);
   r->SetBranchAddress("both", &rb);
   for (Long64_t i = 0; i < r->GetEntries(); ++i) {
      r->GetEntry(i);
      std::printf("%lld: both fL %d fR %g fB %d; v", i, rb->fL, rb->fR, rb->fB);
      for (int j = 0; j < rv->GetEntriesFast(); ++j) {
         auto *x = (TVector3 *)rv->At(j);
         std::printf(" (%g %g %g)", x->X(), x->Y(), x->Z());
      }
      std::printf("\n");
   }
}
