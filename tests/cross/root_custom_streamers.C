// Writes, with ROOT itself, objects of classes whose hand-written
// streamers the file does not describe, and the split collections that
// hold loop members and bases: the fixture of `tests/custom_streamers.rs`,
// which checks every value written here.
//
//   root -b -q -l 'tests/cross/root_custom_streamers.C+("crates/rhizoid-io/tests/data/root_custom_streamers.root")'

#include <RooLinkedList.h>
#include <RooRealVar.h>
#include <RooWorkspace.h>
#include <TBtree.h>
#include <TBuffer.h>
#include <TCanvas.h>
#include <TChain.h>
#include <TChainElement.h>
#include <TFile.h>
#include <THashTable.h>
#include <TNamed.h>
#include <TObject.h>
#include <TOrdCollection.h>
#include <TPad.h>
#include <TSortedList.h>
#include <TTime.h>
#include <TTree.h>

#include <vector>

class CsHit : public TObject {
public:
   Int_t fId = 0;
   Float_t fE = 0;
   CsHit() = default;
   CsHit(Int_t id, Float_t e) : fId(id), fE(e) {}
   ClassDef(CsHit, 1)
};

// A base of a streamer of its own (its number, without a header, as
// KM3NeT's `JDAQPreamble`): not split, its members stored for all
// elements in turn.
class CsBase {
public:
   Int_t fB = 0;
   virtual ~CsBase() {}
   ClassDef(CsBase, 1)
};

void CsBase::Streamer(TBuffer &b)
{
   if (b.IsReading())
      b >> fB;
   else
      b << fB;
}

// Copied by the vector without its hits: the macro leaks them.
class CsElem : public CsBase {
public:
   Int_t fN = 0;
   CsHit *fHits = nullptr; //[fN]
   Int_t fM = 0;
   CsHit **fPtrs = nullptr; //[fM]
   ClassDef(CsElem, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class CsHit + ;
#pragma link C++ class CsBase - ;
#pragma link C++ class CsElem + ;
#pragma link C++ class std::vector<CsElem> + ;
#endif

// Element `k` of entry `e`: base `10 e + k`, `n` hits with ids `100 e +
// 10 k + i`, `m` pointers to hits with ids `-(100 e + 10 k + i)`.
CsElem elem(int e, int k, int n, int m)
{
   CsElem x;
   x.fB = 10 * e + k;
   x.fN = n;
   x.fHits = n ? new CsHit[n] : nullptr;
   for (int i = 0; i < n; ++i)
      x.fHits[i] = CsHit(100 * e + 10 * k + i, 0.5f * i);
   x.fM = m;
   x.fPtrs = m ? new CsHit *[m] : nullptr;
   for (int i = 0; i < m; ++i)
      x.fPtrs[i] = new CsHit(-(100 * e + 10 * k + i), 1.5f);
   return x;
}

void root_custom_streamers(const char *path)
{
   TFile f(path, "RECREATE");

   TCanvas c("canvas", "a canvas", 300, 200);
   c.Write();
   // A pad alone: described, with a `TQObject` base of no bytes.
   TPad pad("pad", "a pad", 0.1, 0.2, 0.9, 0.8);
   pad.Write();

   TChain chain("t");
   chain.AddFile("first.root", 5, "t");
   chain.AddFile("second.root", 7, "t");
   chain.Write("chain");

   THashTable hash;
   TOrdCollection ord;
   TSortedList sorted;
   TBtree btree;
   for (const char *name : {"b", "a"}) {
      hash.Add(new TNamed(name, "hash"));
      ord.Add(new TNamed(name, "ord"));
      sorted.Add(new TNamed(name, "sorted"));
      btree.Add(new TNamed(name, "btree"));
   }
   hash.Write("hash", TObject::kSingleKey);
   ord.Write("ord", TObject::kSingleKey);
   sorted.Write("sorted", TObject::kSingleKey);
   btree.Write("btree", TObject::kSingleKey);

   TTime time(1234);
   f.WriteObject(&time, "time");

   RooRealVar x("x", "an x", 1.5, 0, 10);
   x.setError(0.25);
   x.Write("x");
   RooLinkedList list;
   list.Add(&x);
   list.Write("list");
   RooWorkspace w("w");
   w.import(x);
   w.Write("w");

   // Split, a vector of elements with a base and loop members; and a
   // `TTime` whole in each entry, split and not.
   TTree t("t", "split loops");
   std::vector<CsElem> v;
   TTime tt;
   // A class of a streamer of its own, whole in each entry: its
   // streamer's bytes, `30 + e`.
   CsBase base;
   t.Branch("v", &v, 32000, 99);
   t.Branch("base", &base, 32000, 0);
   t.Branch("time", &tt, 32000, 99);
   t.Branch("time0", &tt, 32000, 0);
   for (int e = 0; e < 3; ++e) {
      v.clear();
      if (e == 0) {
         v.push_back(elem(e, 0, 2, 1));
         v.push_back(elem(e, 1, 1, 0));
      } else if (e == 2) {
         v.push_back(elem(e, 0, 0, 2));
      }
      tt = TTime(1000 + e);
      base.fB = 30 + e;
      t.Fill();
   }
   t.Write();

   // A plain tree whose user information is an object of a class with a
   // hand-written streamer: merged and extended as it is.
   TTree info("info", "a tree with user information");
   Int_t n = 0;
   info.Branch("n", &n, "n/I");
   for (n = 0; n < 3; ++n)
      info.Fill();
   info.GetUserInfo()->Add(new TChainElement("t", "info.root"));
   info.Write();
}
