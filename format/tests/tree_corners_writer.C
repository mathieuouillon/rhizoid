// TTree corner cases for verify_tree_corners.py (spec §7): offset maps (kGenerateOffsetMap), split std::map
// members, TBranchRef with TRef, friend trees, and an old-style TBranchObject (BranchOld). ROOT 6.42 cannot
// produce a TBranchClones: BranchOld of a TClonesArray splits the array object itself and stores no content.
//    root -l -b -q 'format/tests/tree_corners_writer.C+("out.root")'
#include <TBranchRef.h>
#include <TClonesArray.h>
#include <TFile.h>
#include <TNamed.h>
#include <TObjString.h>
#include <TRef.h>
#include <TTree.h>
#include <ROOT/TIOFeatures.hxx>
#include <Rtypes.h>
#include <cstdio>
#include <map>
#include <string>
#include <vector>

struct CHit {
   int layer = 0;
   float e = 0;
   virtual ~CHit() = default;
   ClassDef(CHit, 1)
};

struct CEvent {
   int run = 0;
   std::map<int, CHit> hits;          // split map of a class
   std::map<std::string, float> tags; // map of basic types
   virtual ~CEvent() = default;
   ClassDef(CEvent, 1)
};

class CRefHolder : public TObject {
public:
   TRef ref;
   int id = 0;
   ClassDefOverride(CRefHolder, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class CHit+;
#pragma link C++ class CEvent+;
#pragma link C++ class CRefHolder+;
#pragma link C++ class std::map<int, CHit>+;
#pragma link C++ class std::pair<int, CHit>+;
#endif

void tree_corners_writer(const char *fname)
{
   TFile f(fname, "RECREATE");

   // 1. Offset maps: experimental I/O feature kGenerateOffsetMap.
   {
      TTree t("offsetmap", "kGenerateOffsetMap");
      ROOT::TIOFeatures feat;
      feat.Set(ROOT::Experimental::EIOFeatures::kGenerateOffsetMap);
      t.SetIOFeatures(feat);
      Int_t n = 0;
      Float_t arr[8];
      std::vector<float> vf;
      t.Branch("n", &n, "n/I");
      t.Branch("arr", arr, "arr[n]/F");
      t.Branch("vf", &vf);
      for (int i = 0; i < 20; ++i) {
         n = i % 5;
         for (int k = 0; k < n; ++k)
            arr[k] = i + 0.25f * k;
         vf.assign(i % 3, 1.5f * i);
         t.Fill();
      }
      t.Write();
   }

   // 2. Split std::map members (and a top-level split map).
   {
      TTree t("maps", "split maps");
      CEvent ev;
      CEvent *pev = &ev;
      std::map<int, CHit> top;
      auto *ptop = &top;
      t.Branch("ev", &pev, 32000, 99);
      t.Branch("topmap", &ptop, 32000, 99);
      for (int i = 0; i < 6; ++i) {
         ev.run = i;
         ev.hits.clear();
         ev.tags.clear();
         top.clear();
         for (int k = 0; k < i % 4; ++k) {
            CHit h;
            h.layer = 10 * i + k;
            h.e = 0.5f * k + i;
            ev.hits[k * 3] = h;
            top[100 + k] = h;
            ev.tags["t" + std::to_string(k)] = 0.25f * k;
         }
         t.Fill();
      }
      t.Write();
   }

   // 3. TBranchRef: TRef between objects of two branches.
   {
      TTree t("refs", "TBranchRef");
      auto *target = new TNamed("target", "t");
      auto *holder = new CRefHolder;
      t.Branch("target", &target);
      t.Branch("holder", &holder);
      t.BranchRef();
      for (int i = 0; i < 4; ++i) {
         target->SetTitle(Form("title%d", i));
         holder->id = i;
         holder->ref = target;
         t.Fill();
      }
      t.Write();
   }

   // 4. Friends.
   {
      TTree a("main", "main tree"), b("side", "friend tree");
      Int_t x = 0, y = 0;
      a.Branch("x", &x, "x/I");
      b.Branch("y", &y, "y/I");
      for (int i = 0; i < 5; ++i) {
         x = i;
         y = 10 * i;
         a.Fill();
         b.Fill();
      }
      b.Write();
      a.AddFriend(&b, "sidealias");
      a.Write();
   }

   // 5. Old-style branches: TBranchObject and TBranchClones.
   {
      TTree t("old", "BranchOld");
      auto *named = new TNamed("n0", "t0");
      t.BranchOld("named", "TNamed", &named, 32000, 0);
      for (int i = 0; i < 5; ++i) {
         named->SetName(Form("name%d", i));
         named->SetTitle(Form("title%d", i));
         t.Fill();
      }
      t.Write();
   }
   f.Close();
}

void tree_corners_dump(const char *fname)
{
   TFile f(fname);
   {
      auto *t = f.Get<TTree>("offsetmap");
      Int_t n;
      Float_t arr[8];
      std::vector<float> *vf = nullptr;
      t->SetBranchAddress("n", &n);
      t->SetBranchAddress("arr", arr);
      t->SetBranchAddress("vf", &vf);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         printf("OFFSETMAP %lld n=%d arr=", e, n);
         for (int k = 0; k < n; ++k)
            printf("%g,", arr[k]);
         printf(" vf=");
         for (float x : *vf)
            printf("%g,", x);
         printf("\n");
      }
   }
   {
      auto *t = f.Get<TTree>("maps");
      CEvent *ev = nullptr;
      std::map<int, CHit> *top = nullptr;
      t->SetBranchAddress("ev", &ev);
      t->SetBranchAddress("topmap", &top);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         printf("MAPS %lld run=%d hits=", e, ev->run);
         for (auto &kv : ev->hits)
            printf("%d:%d/%g,", kv.first, kv.second.layer, kv.second.e);
         printf(" tags=");
         for (auto &kv : ev->tags)
            printf("%s:%g,", kv.first.c_str(), kv.second);
         printf(" top=");
         for (auto &kv : *top)
            printf("%d:%d/%g,", kv.first, kv.second.layer, kv.second.e);
         printf("\n");
      }
   }
   {
      auto *t = f.Get<TTree>("refs");
      TNamed *target = nullptr;
      CRefHolder *holder = nullptr;
      t->SetBranchAddress("target", &target);
      t->SetBranchAddress("holder", &holder);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         auto *o = holder->ref.GetObject();
         printf("REFS %lld id=%d target=%s ref=%s uid=%u\n", e, holder->id, target->GetTitle(),
                o ? o->GetTitle() : "null", holder->ref.GetUniqueID());
      }
   }
   {
      auto *t = f.Get<TTree>("main");
      printf("FRIENDS %d", t->GetListOfFriends() ? t->GetListOfFriends()->GetSize() : 0);
      t->Scan("x:sidealias.y", "", "colsize=4");
      Int_t x, y;
      t->SetBranchAddress("x", &x);
      t->SetBranchAddress("sidealias.y", &y);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         printf("FRIENDROW %lld x=%d y=%d\n", e, x, y);
      }
   }
   {
      auto *t = f.Get<TTree>("old");
      TNamed *named = nullptr;
      t->SetBranchAddress("named", &named);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         printf("OLD %lld named=%s/%s\n", e, named->GetName(), named->GetTitle());
      }
   }
}
