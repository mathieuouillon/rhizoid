// Writes, with ROOT itself, split objects in branches named without a
// trailing dot, whose sub-branches are named without their parent's
// (`fUniqueID`, `fBits`, `fN`, `fV` under `a` and again under `b`): the
// names repeat, as in ATLAS metadata and uproot issue 126. `fV` is counted
// by `fN`, its sibling. The fixture of `tests/twin_names.rs`.
//
//   root -b -q -l 'tests/cross/root_twin_names.C+("crates/rhizoid-io/tests/data/root_twin_names.root")'

#include <TFile.h>
#include <TObject.h>
#include <TTree.h>

class TwinInner : public TObject {
public:
   Int_t fX = 0;
   Int_t fN = 0;
   Float_t *fV = nullptr; //[fN]
   ~TwinInner() override { delete[] fV; }
   void Set(int x, int n)
   {
      fX = x;
      delete[] fV;
      fN = n;
      fV = new Float_t[n];
      for (int i = 0; i < n; ++i)
         fV[i] = x + 0.5f * i;
   }
   ClassDefOverride(TwinInner, 1)
};

class TwinOuter : public TObject {
public:
   Int_t fX = 0;
   TwinInner fIn;
   ClassDefOverride(TwinOuter, 1)
};

void root_twin_names(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   TTree t("t", "");
   TwinInner a, b;
   TwinOuter c;
   t.Branch("a", &a, 32000, 99);
   t.Branch("b", &b, 32000, 99);
   t.Branch("c", &c, 32000, 99);
   // Entry e: a has x = e and e values; b has x = 100 + e and 3 - e values;
   // c has x = -e and its inner x = 200 + e with 1 value.
   for (int e = 0; e < 4; ++e) {
      a.Set(e, e);
      b.Set(100 + e, 3 - e);
      c.fX = -e;
      c.fIn.Set(200 + e, 1);
      a.SetUniqueID(10 + e);
      b.SetUniqueID(20 + e);
      t.Fill();
   }
   t.Write();
}
