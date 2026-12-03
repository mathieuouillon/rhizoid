// Writes, with ROOT itself, split objects in branches named without a
// trailing dot, whose sub-branches are named without their parent's
// (`fUniqueID`, `fBits`, `fN`, `fV` under `a` and again under `b`): the
// names repeat, as in ATLAS metadata and uproot issue 126. `fV` is counted
// by `fN`, its sibling; in `d` and `e`, by the `fN` of their base class's
// branch; in the items of `g` and `h`, by their items' `fN`. The fixture of
// `tests/twin_names.rs`.
//
//   root -b -q -l 'tests/cross/root_twin_names.C+("crates/rhizoid-io/tests/data/root_twin_names.root")'

#include <TClonesArray.h>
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

class TwinBase : public TObject {
public:
   Int_t fN = 0;
   ClassDefOverride(TwinBase, 1)
};

class TwinDerived : public TwinBase {
public:
   Float_t *fV = nullptr; //[fN]
   ~TwinDerived() override { delete[] fV; }
   void Set(int x, int n)
   {
      delete[] fV;
      fN = n;
      fV = new Float_t[n];
      for (int i = 0; i < n; ++i)
         fV[i] = x + i;
   }
   ClassDefOverride(TwinDerived, 1)
};

class TwinHit : public TObject {
public:
   Int_t fN = 0;
   Float_t *fW = nullptr; //[fN]
   TwinHit() = default;
   TwinHit(float x, int n) : fN(n), fW(new Float_t[n])
   {
      for (int i = 0; i < n; ++i)
         fW[i] = x + i;
   }
   ~TwinHit() override { delete[] fW; }
   ClassDefOverride(TwinHit, 1)
};

class TwinHolder : public TObject {
public:
   TClonesArray *fHits = new TClonesArray("TwinHit");
   ~TwinHolder() override { delete fHits; }
   ClassDefOverride(TwinHolder, 1)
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
   TwinDerived d, d2;
   t.Branch("d", &d, 32000, 99);
   t.Branch("e", &d2, 32000, 99);
   TwinHolder g, h;
   t.Branch("g", &g, 32000, 99);
   t.Branch("h", &h, 32000, 99);
   // Entry e: a has x = e and e values; b has x = 100 + e and 3 - e values;
   // c has x = -e and its inner x = 200 + e with 1 value; d has e values
   // from 10 e, e has 3 - e from 50 + e; g has e hits, hit k with k values
   // from 1000 e, h one hit of 2 values from -e.
   for (int e = 0; e < 4; ++e) {
      a.Set(e, e);
      b.Set(100 + e, 3 - e);
      c.fX = -e;
      c.fIn.Set(200 + e, 1);
      d.Set(10 * e, e);
      d2.Set(50 + e, 3 - e);
      g.fHits->Clear("C");
      for (int k = 0; k < e; ++k)
         new ((*g.fHits)[k]) TwinHit(1000 * e, k);
      h.fHits->Clear("C");
      new ((*h.fHits)[0]) TwinHit(-e, 2);
      a.SetUniqueID(10 + e);
      b.SetUniqueID(20 + e);
      t.Fill();
   }
   t.Write();
}
