// Writes, with ROOT itself, branches that rhizoid could not read: one tree
// for each kind. The fixture of `tests/unread.rs`, which says what each
// tree holds and checks every value.
//
//   root -b -q -l 'tests/cross/root_unread.C+("crates/rhizoid-io/tests/data/root_unread.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TLeafI.h>
#include <TLorentzVector.h>
#include <TNamed.h>
#include <TObject.h>
#include <TString.h>
#include <TSystem.h>
#include <TTree.h>

#include <array>
#include <deque>
#include <forward_list>
#include <list>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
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

// C++ containers, in an object.
class UnreadBox {
public:
   std::forward_list<int> fForward;
   std::array<float, 3> fArray{};
   std::array<std::string, 2> fNames;
   std::unique_ptr<UnreadHit> fOwned;
   std::multiset<int> fMulti;
   std::multimap<int, float> fMultiMap;
   std::unordered_multiset<int> fUnorderedMulti;
   std::list<std::vector<int>> fListOfVectors;
   std::vector<std::list<std::string>> fVectorOfLists;
   std::map<int, std::vector<std::pair<int, float>>> fNested;
   std::deque<std::string> fDeque;
   std::pair<std::string, std::vector<double>> fPair;
   std::vector<std::set<int>> fVectorOfSets;
   TString fTexts[2];
   TNamed fNamedPair[2];
   std::vector<int> fVectors[2];
   std::array<std::vector<int>, 2> fArrayOfVectors;
   std::array<UnreadHit, 2> fHits;
   ClassDef(UnreadBox, 1)
};

// A class with a member of an enum, which ROOT stores as an int.
enum UnreadColor { kUnreadRed = 1, kUnreadBlue = 2 };

class UnreadColored {
public:
   Int_t fId = 0;
   UnreadColor fColor = kUnreadRed;
   ClassDef(UnreadColored, 1)
};

// Collections of an enum and of a class, whose names a layout compares.
class UnreadHue {
public:
   Int_t fLevel = 0;
   ClassDef(UnreadHue, 1)
};

class UnreadHolder {
public:
   std::vector<UnreadColor> fColors;
   std::vector<UnreadHue> fHues;
   ClassDef(UnreadHolder, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class UnreadHue + ;
#pragma link C++ class UnreadHolder + ;
#pragma link C++ class std::vector<UnreadColor> + ;
#pragma link C++ class std::vector<UnreadHue> + ;
#pragma link C++ enum UnreadColor + ;
#pragma link C++ class UnreadColored + ;
#pragma link C++ class UnreadBox + ;
#pragma link C++ class std::pair<std::string, std::vector<double>> + ;
#pragma link C++ class UnreadHit + ;
#pragma link C++ class UnreadSubHit + ;
#pragma link C++ class UnreadBase + ;
#pragma link C++ class UnreadTrack + ;
#pragma link C++ class std::vector<UnreadTrack> + ;
#pragma link C++ class std::vector<UnreadHit *> + ;
#pragma link C++ class std::map<int, UnreadHit> + ;
#pragma link C++ class std::vector<std::map<int, float>> + ;
#pragma link C++ class std::map<std::string, std::vector<UnreadHit>> + ;
#pragma link C++ class std::vector<std::map<int, UnreadHit>> + ;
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

// Box `e`: what each container holds depends on e.
void fill(UnreadBox &b, int e)
{
   b.fForward.clear();
   for (int k = 0; k < e % 3; ++k)
      b.fForward.push_front(10 * e + k);
   b.fArray = {float(e), float(e) + 0.5f, -float(e)};
   b.fNames = {Form("first%d", e), Form("second%d", e)};
   if (e % 2) {
      b.fOwned = std::make_unique<UnreadHit>();
      b.fOwned->fId = e;
      b.fOwned->fE = 0.5f * e;
   } else {
      b.fOwned.reset();
   }
   b.fMulti = {e, e, e + 1};
   b.fMultiMap = {{e, 1.5f}, {e, 2.5f}};
   b.fUnorderedMulti = {7, 7};
   b.fListOfVectors = {{e}, {}, {1, 2}};
   b.fVectorOfLists = {{"a", Form("b%d", e)}, {}};
   b.fNested = {{e, {{1, 0.25f}, {2, 0.5f}}}, {e + 1, {}}};
   b.fDeque = {Form("d%d", e), "e"};
   b.fPair = {Form("p%d", e), {double(e), 0.5}};
   b.fVectorOfSets = {{3, 1, 2}, {}};
   b.fTexts[0] = Form("t%d", e);
   b.fTexts[1] = "u";
   b.fNamedPair[0].SetNameTitle(Form("n%d", e), "first");
   b.fNamedPair[1].SetNameTitle("m", "second");
   b.fVectors[0] = {e};
   b.fVectors[1] = {1, 2, 3};
   b.fArrayOfVectors = {std::vector<int>{e, e}, std::vector<int>{}};
   b.fHits[0].fId = e;
   b.fHits[1].fE = 0.5f * e;
}

void containers()
{
   UnreadBox box, *pb = &box;
   fill(box, 1);
   gFile->WriteObject(&box, "box");
   TTree whole("boxes", "containers in objects, not split");
   whole.Branch("box", &pb, 32000, 0);
   TTree split("boxes_split", "containers in objects, split");
   split.Branch("box", &pb, 32000, 99);
   for (int e = 0; e < 4; ++e) {
      fill(box, e);
      whole.Fill();
      split.Fill();
   }
   whole.Write();
   split.Write();
}

// Collections of maps, and maps of objects, as branches of their own.
void maps()
{
   std::map<int, UnreadHit> hits, *ph = &hits;
   std::vector<std::map<int, float>> vmaps, *pv = &vmaps;
   std::map<std::string, std::vector<UnreadHit>> named, *pn = &named;
   std::vector<std::map<int, UnreadHit>> vhits, *pvh = &vhits;
   TTree t("maps", "maps in branches");
   t.Branch("hits", &ph, 32000, 99);
   t.Branch("vmaps", &pv, 32000, 99);
   t.Branch("named", &pn, 32000, 99);
   t.Branch("vhits", &pvh, 32000, 99);
   for (int e = 0; e < 3; ++e) {
      hits.clear();
      vmaps.clear();
      named.clear();
      vhits.clear();
      for (int k = 0; k < e; ++k) {
         UnreadHit h;
         h.fId = 10 * e + k;
         h.fE = 0.5f * k;
         hits[k] = h;
         vmaps.push_back({{k, 0.25f * k}, {k + 10, 1.0f}});
         named[Form("n%d", k)] = {h, h};
         vhits.push_back({{k, h}});
      }
      t.Fill();
   }
   t.Write();
}

// A leaf list of arrays counted by leaves of other branches, two of them,
// followed by a number. ROOT fills the leaves of a list from one buffer,
// placing each array after as many values as its counter held when the
// branch was made (0 here): x, y and id are all read from buf[0], as
// `TTree::Scan` shows. Stored are `n` of x, `m` of y, then id.
void outside_counts()
{
   // Set before the branches are made: ROOT reads the counters then.
   Int_t n = 0, m = 0, buf[16] = {};
   TTree t("outside", "leaf lists counted by other branches");
   t.Branch("n", &n, "n/I");
   t.Branch("m", &m, "m/I");
   static_cast<TLeafI *>(t.GetLeaf("n"))->SetMaximum(4);
   static_cast<TLeafI *>(t.GetLeaf("m"))->SetMaximum(4);
   t.Branch("hit", buf, "x[n]/I:y[m]/I:id/I");
   for (int e = 0; e < 7; ++e) {
      n = e % 4;
      m = (e + 2) % 3;
      for (int k = 0; k < 16; ++k)
         buf[k] = 100 * e + k;
      t.Fill();
   }
   t.Write();
   // Counters named unlike their branches: a leaf is found by its name.
   {
      Int_t a = 0, b = 0, abuf[16] = {};
      TTree u("outside_named", "counters named unlike their branches");
      u.Branch("na", &a, "a/I");
      u.Branch("nb", &b, "b/I");
      static_cast<TLeafI *>(u.GetLeaf("a"))->SetMaximum(4);
      static_cast<TLeafI *>(u.GetLeaf("b"))->SetMaximum(4);
      u.Branch("d", abuf, "x[a]/I:y[b]/I");
      for (int e = 0; e < 4; ++e) {
         a = 1 + e % 2;
         b = 3 - e % 2;
         for (int k = 0; k < 16; ++k)
            abuf[k] = 100 * e + k;
         u.Fill();
      }
      u.Write();
   }
   // A leaf of the list has the name of the counter of another branch:
   // ROOT counts with the other branch's.
   {
      Int_t k = 0, kbuf[16] = {};
      TTree u("outside_same_name", "a counter's name in the list it counts");
      u.Branch("qqqq", &k, "kkkk/I");
      static_cast<TLeafI *>(u.GetLeaf("kkkk"))->SetMaximum(4);
      u.Branch("A", kbuf, "xxxx[kkkk]/I:kkkk/I");
      for (int e = 0; e < 4; ++e) {
         k = e % 3;
         for (int j = 0; j < 16; ++j)
            kbuf[j] = 10 * e + j;
         u.Fill();
      }
      u.Write();
   }
}

// Branches of the classes of older ROOT: a TClonesArray in the old style
// (TBranchClones, of ROOT 3 and 4), and a split collection of pointers
// (TBranchSTL).
void old_styles()
{
   TClonesArray hits("UnreadHit"), *ph = &hits;
   std::vector<UnreadHit *> pointers, *pp = &pointers;
   TTree t("old_styles", "branches of older classes");
   t.BranchOld("hits", "TClonesArray", &ph, 32000, 1);
   // Past 100, collections of pointers are split (kSplitCollectionOfPointers).
   t.Branch("pointers", &pp, 32000, 199);
   t.Branch("pointers_whole", &pp, 32000, 0);
   for (int e = 0; e < 5; ++e) {
      hits.Clear("C");
      for (auto p : pointers)
         delete p;
      pointers.clear();
      for (int k = 0; k < e % 3; ++k) {
         auto h = new (hits[k]) UnreadHit;
         h->fId = 10 * e + k;
         h->fE = 0.5f * k;
         auto p = e % 2 ? new UnreadSubHit : new UnreadHit;
         p->fId = -(10 * e + k);
         p->fE = 0.25f * k;
         pointers.push_back(p);
      }
      // A null pointer, last in odd entries.
      if (e % 2)
         pointers.push_back(nullptr);
      t.Fill();
   }
   t.Write();
   for (auto p : pointers)
      delete p;
}

// A branch whose baskets ROOT writes to another file (TBranch::SetFile),
// named relative to the tree's: `<path>_elsewhere.root`, whose branch `x`
// is in `<path>_elsewhere_baskets.root` next to it. A file of its own, as
// `compact` refuses it.
void elsewhere(const char *path)
{
   TString name = gSystem->BaseName(path);
   name.ReplaceAll(".root", "_elsewhere.root");
   TString other = name;
   other.ReplaceAll(".root", "_baskets.root");
   TFile f(name, "RECREATE", "", 0);
   Int_t x;
   Double_t y;
   TTree t("elsewhere", "a branch with its baskets in another file");
   // Small baskets, so that some are written, and not kept in the tree.
   t.Branch("x", &x, "x/I", 1000)->SetFile(other);
   t.Branch("y", &y, "y/D");
   for (int e = 0; e < 1000; ++e) {
      x = 3 * e - 7;
      y = 0.5 * e;
      t.Fill();
   }
   f.cd();
   t.Write();
}

// A split tree of a class with a member of an enum.
void enums()
{
   UnreadColored c, *pc = &c;
   TTree t("enums", "a member of an enum");
   t.Branch("c.", &pc, 32000, 99);
   for (int e = 0; e < 3; ++e) {
      c.fId = e;
      c.fColor = e % 2 ? kUnreadBlue : kUnreadRed;
      t.Fill();
   }
   t.Write();
   UnreadHolder h, *ph = &h;
   TTree u("holders", "collections of an enum and of a class");
   u.Branch("h.", &ph, 32000, 99);
   for (int e = 0; e < 3; ++e) {
      h.fColors.assign(e, kUnreadBlue);
      h.fHues.assign(e, UnreadHue());
      u.Fill();
   }
   u.Write();
}

void root_unread(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   objects_in_collections();
   containers();
   maps();
   outside_counts();
   old_styles();
   enums();
   // From the file's own directory, which the other file is named in.
   TString cwd = gSystem->WorkingDirectory();
   gSystem->ChangeDirectory(gSystem->GetDirName(path));
   elsewhere(path);
   gSystem->ChangeDirectory(cwd);
}
