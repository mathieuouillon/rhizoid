// Collections of classes as ROOT streams them member by member, and split
// collections with members that are no numbers.
// Writes crates/rhizoid-io/tests/data/root_member_wise.root:
//
//   root -l -b -q 'tests/cross/root_member_wise.C+("crates/rhizoid-io/tests/data/root_member_wise.root")'
#include <TFile.h>
#include <TObject.h>
#include <TNamed.h>
#include <TEfficiency.h>
#include <TH2Poly.h>
#include <TSpline.h>
#include <TString.h>
#include <TTree.h>

#include <deque>
#include <list>
#include <map>
#include <set>
#include <string>
#include <utility>
#include <vector>

struct MBase {
   short b;
};
struct MPart {
   int p;
   float q[2];
};
struct MItem : public MBase {
   int i;
   double d[2];
   bool flag;
   std::string s;
   TString t;
   std::vector<float> v;
   std::vector<std::string> vs;
   MPart part;
   std::vector<MPart> parts;
   std::map<int, float> m;
   std::pair<int, float> pr;
   std::vector<std::vector<int>> vv;
};
class MTObj : public TObject {
public:
   int n;
   ClassDef(MTObj, 2)
};
class MVBase {
public:
   int vb;
   std::string vs;
   virtual ~MVBase() {}
   ClassDef(MVBase, 3)
};
class MVItem : public MVBase {
public:
   short w;
   ClassDef(MVItem, 4)
};
class MNamed : public TNamed {
public:
   int k;
   ClassDef(MNamed, 1)
};
struct MOwner {
   std::vector<MItem> items;
   std::vector<MTObj> objs;
   std::list<MPart> parts;
   std::vector<std::pair<int, std::string>> pairs;
   std::map<std::string, MPart> named;
   std::map<int, std::vector<MPart>> lists;
   std::set<int> set;
};

#ifdef __CLING__
#pragma link C++ class MBase+;
#pragma link C++ class MPart+;
#pragma link C++ class MItem+;
#pragma link C++ class MTObj+;
#pragma link C++ class MVBase+;
#pragma link C++ class MVItem+;
#pragma link C++ class std::vector<MVItem>+;
#pragma link C++ class std::set<short>+;
#pragma link C++ class MNamed+;
#pragma link C++ class std::vector<MNamed>+;
#pragma link C++ class MOwner+;
#pragma link C++ class std::vector<MPart>+;
#pragma link C++ class std::vector<MItem>+;
#pragma link C++ class std::vector<MTObj>+;
#pragma link C++ class std::list<MPart>+;
#pragma link C++ class std::pair<int, std::string>+;
#pragma link C++ class std::pair<int, float>+;
#pragma link C++ class std::vector<std::pair<int, std::string>>+;
#pragma link C++ class std::map<std::string, MPart>+;
#pragma link C++ class std::map<int, std::vector<MPart>>+;
#pragma link C++ class std::map<int, float>+;
#pragma link C++ class std::map<std::string, std::vector<float>>+;
#pragma link C++ class std::vector<std::vector<int>>+;
#endif

struct MFlat {
   int i;
   std::string s;
   TString t;
   std::vector<std::string> vs;
};
#ifdef __CLING__
#pragma link C++ class MFlat+;
#pragma link C++ class std::vector<MFlat>+;
#endif

MItem item(int k)
{
   MItem m;
   m.b = 10 + k;
   m.i = k;
   m.d[0] = 0.5 * k;
   m.d[1] = -k;
   m.flag = k % 2;
   m.s = std::string(k, 's');
   m.t = TString::Format("t%d", k);
   for (int j = 0; j < k; ++j) {
      m.v.push_back(0.25f * j);
      m.vs.push_back(std::string(j, 'v'));
      m.parts.push_back({10 * k + j, {1.5f * j, 2.5f}});
      m.m[j] = 0.5f * k;
      m.vv.push_back(std::vector<int>(j, k));
   }
   m.part = {100 + k, {0.5f, 1.5f * k}};
   m.pr = {k, 0.125f * k};
   return m;
}

void root_member_wise(const char *path = "root_member_wise.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   std::vector<MItem> items, loose;
   std::list<MPart> parts;
   MOwner owner;
   std::vector<MTObj> objs;
   std::vector<MFlat> flat;
   std::vector<MVItem> vitems;
   std::vector<MNamed> named;
   std::map<std::string, std::vector<float>> ms;
   std::list<float> li;
   std::deque<int> dq;
   std::set<short> st;
   TTree t("t", "member by member");
   t.Branch("items", &items, 32000, 0);
   t.Branch("parts", &parts, 32000, 0);
   t.Branch("objs", &objs, 32000, 0);
   t.Branch("owner", &owner, 32000, 0);
   t.Branch("vitems", &vitems, 32000, 0);
   t.Branch("named", &named, 32000, 0);
   t.Branch("flat", &flat);
   t.Branch("ms", &ms);
   t.Branch("li", &li);
   t.Branch("dq", &dq);
   t.Branch("st", &st);
   for (int e = 0; e < 4; ++e) {
      items.clear(); parts.clear(); objs.clear(); flat.clear(); vitems.clear(); named.clear(); ms.clear(); li.clear(); dq.clear(); st.clear();
      owner = MOwner();
      for (int k = 0; k < e; ++k) {
         items.push_back(item(k));
         parts.push_back({k, {0.5f * k, 1.0f}});
         MTObj o; o.n = k; o.SetUniqueID(7 + k);
         objs.push_back(o);
         MVItem vi; vi.vb = 20 + k; vi.vs = std::string(k, 'b'); vi.w = k;
         vitems.push_back(vi);
         MNamed nm; nm.SetNameTitle(Form("n%d", k), Form("title %d", k)); nm.k = k;
         named.push_back(nm);
         flat.push_back({k, std::string(k + 1, 'f'), TString::Format("T%d", k), std::vector<std::string>(k, "x")});
         ms[std::string(k + 1, 'k')] = std::vector<float>(k, 0.5f);
         li.push_back(0.5f * k); dq.push_back(-k); st.insert(3 * k);
         owner.pairs.push_back({k, std::string(k, 'p')});
         owner.named[std::string(1, 'a' + k)] = {k, {1.f, 2.f}};
         owner.lists[k] = std::vector<MPart>(k, MPart{k, {3.f, 4.f}});
         owner.set.insert(k);
      }
      owner.items = items; owner.objs = objs; owner.parts = parts;
      t.Fill();
   }
   t.Write();
   std::vector<float> sv{0.5f, 1.5f};
   std::string ss = "hello";
   std::map<int, float> sm{{1, 0.5f}, {2, 1.5f}};
   std::vector<std::string> vs{"a", "bc"};
   items = {item(2), item(3)};
   f.WriteObject(&sv, "stdvec"); f.WriteObject(&ss, "stdstr"); f.WriteObject(&sm, "stdmap"); f.WriteObject(&vs, "stdvs");
   f.WriteObject(&items, "stditems");
   TEfficiency eff("eff", "e", 4, 0, 1); eff.Fill(true, 0.1); eff.SetBetaBinParameters(1, 2., 3.); eff.Write();
   TH2Poly poly("poly", "p", 0, 1, 0, 1); poly.AddBin(0, 0, .5, .5); poly.AddBin(.5, .5, 1, 1); poly.Fill(.2, .2); poly.Write();
   double xs[3] = {0, 1, 2}, ys[3] = {0, 1, 4};
   TSpline3 sp("sp", xs, ys, 3); sp.Write("spline");
   f.Close();
}
