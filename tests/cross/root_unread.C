// Writes, with ROOT itself, branches that rhizoid could not read: one tree
// for each kind. The fixture of `tests/unread.rs`, which says what each
// tree holds and checks every value.
//
//   root -b -q -l 'tests/cross/root_unread.C+("crates/rhizoid-io/tests/data/root_unread.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TLorentzVector.h>
#include <TObject.h>
#include <TString.h>
#include <TTree.h>

#include <vector>

// Objects and pointers inside a split collection: ROOT splits the numbers
// of each element, but not these, which it streams element by element.
class UnreadHit : public TObject {
public:
   Int_t fId = 0;
   Float_t fE = 0;
   ClassDef(UnreadHit, 1)
};

class UnreadSubHit : public UnreadHit {
public:
   Double_t fW = 0;
   ClassDef(UnreadSubHit, 1)
};

class UnreadBase {
public:
   Int_t fBase = 0;
   virtual ~UnreadBase() {}
   ClassDef(UnreadBase, 1)
};

class UnreadTrack : public TObject, public UnreadBase {
public:
   Float_t fPt = 0;
   TLorentzVector fP4;           // an object: its header, then its members
   UnreadHit *fHit = nullptr;    // a pointer that may be null: a class tag
   UnreadHit *fSure = nullptr;   //-> a pointer never null: the object alone
   UnreadTrack() : fSure(new UnreadHit) {}
   UnreadTrack(const UnreadTrack &o)
      : TObject(o), UnreadBase(o), fPt(o.fPt), fP4(o.fP4), fHit(copy(o.fHit)),
        fSure(new UnreadHit(*o.fSure))
   {
   }
   UnreadTrack &operator=(const UnreadTrack &o)
   {
      if (this != &o) {
         TObject::operator=(o);
         UnreadBase::operator=(o);
         fPt = o.fPt;
         fP4 = o.fP4;
         delete fHit;
         fHit = copy(o.fHit);
         *fSure = *o.fSure;
      }
      return *this;
   }
   ~UnreadTrack() override
   {
      delete fHit;
      delete fSure;
   }
   static UnreadHit *copy(const UnreadHit *h)
   {
      if (!h)
         return nullptr;
      if (auto s = dynamic_cast<const UnreadSubHit *>(h))
         return new UnreadSubHit(*s);
      return new UnreadHit(*h);
   }
   ClassDefOverride(UnreadTrack, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class UnreadHit + ;
#pragma link C++ class UnreadSubHit + ;
#pragma link C++ class UnreadBase + ;
#pragma link C++ class UnreadTrack + ;
#pragma link C++ class std::vector<UnreadTrack> + ;
#endif

// Track k of entry e: entry e has e % 3 tracks; the hit of track k is null
// when k is odd, and of the derived class in odd entries.
UnreadTrack track(int e, int k)
{
   UnreadTrack t;
   t.fBase = 10 * e + k;
   t.fPt = e + 0.5f * k;
   t.fP4.SetPxPyPzE(e, k, 1, 2);
   if (k % 2 == 0) {
      UnreadHit *h = e % 2 ? new UnreadSubHit : new UnreadHit;
      h->fId = 100 * e + k;
      h->fE = 0.25f * k;
      if (auto s = dynamic_cast<UnreadSubHit *>(h))
         s->fW = -e;
      t.fHit = h;
   }
   t.fSure->fId = -k;
   t.fSure->fE = e;
   return t;
}

void objects_in_collections()
{
   std::vector<UnreadTrack> tracks, *pt = &tracks;
   TClonesArray clones("UnreadTrack"), *pc = &clones;
   TTree t("objects", "objects and pointers in split collections");
   t.Branch("tracks", &pt, 32000, 99);
   t.Branch("clones", &pc, 32000, 99);
   for (int e = 0; e < 6; ++e) {
      tracks.clear();
      clones.Clear("C");
      for (int k = 0; k < e % 3; ++k) {
         tracks.push_back(track(e, k));
         new (clones[k]) UnreadTrack(track(e, k));
      }
      t.Fill();
   }
   t.Write();
}

void root_unread(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   objects_in_collections();
}
