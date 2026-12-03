// TTree layouts for verify_ttree.py (spec §7): leaf lists, /C, [n], STL, std::string, split and unsplit objects,
// split vector<Track>, split TClonesArray, and a memory-resident tree whose baskets end up inside the TTree object.
//    root -l -b -q 'format/tests/tree_writer.C+("format/tests/build/trees.root")'
#include <TFile.h>
#include <TTree.h>
#include <TClonesArray.h>
#include <TObjString.h>
#include <Rtypes.h>
#include <cstdio>
#include <string>
#include <vector>

struct TrackBase {
   short charge = 0;
   virtual ~TrackBase() = default;
   ClassDef(TrackBase, 1)
};

struct Track : public TrackBase {
   int id = 0;
   float pt = 0.f;
   Double32_t q = 0; //[0,10,8]
   std::vector<double> samples;
   std::string label;
   ClassDef(Track, 2)
};

#ifdef __ROOTCLING__
#pragma link C++ class std::vector<Track>+;
#endif

namespace {
Track makeTrack(int i)
{
   Track t;
   t.charge = short(i % 2 ? 1 : -1);
   t.id = i;
   t.pt = 0.5f * i;
   t.q = 0.25 * i;
   t.samples.assign(i % 3, 1.0 * i);
   t.label = "t" + std::to_string(i);
   return t;
}

void fill(TTree &t, int nentries)
{
   Int_t n = 0;
   Float_t arr[8];
   Double_t d = 0;
   Char_t cstr[32];
   Bool_t flag = false;
   std::vector<float> vf;
   std::string sstr;
   Track one, unsplit;
   Track *pone = &one, *punsplit = &unsplit;
   std::vector<Track> tracks;
   auto *pt = &tracks;
   auto *ca = new TClonesArray("TObjString", 4);
   t.Branch("n", &n, "n/I");
   t.Branch("arr", arr, "arr[n]/F");
   t.Branch("d", &d, "d/D");
   t.Branch("cstr", cstr, "cstr/C");
   t.Branch("flag", &flag, "flag/O");
   t.Branch("vf", &vf);
   t.Branch("sstr", &sstr);
   t.Branch("one", &pone, 32000, 99);
   t.Branch("unsplit", &punsplit, 32000, 0);
   t.Branch("tracks", &pt, 32000, 99);
   t.Branch("clones", &ca, 32000, 99);
   for (int i = 0; i < nentries; ++i) {
      n = i % 4;
      for (int k = 0; k < n; ++k)
         arr[k] = i + 0.5f * k;
      d = 1.5 * i;
      snprintf(cstr, sizeof cstr, i % 3 ? "c%d" : "longer-string-%d", i);
      flag = i % 2;
      vf.assign(n, 0.25f * i);
      sstr = "s" + std::to_string(i);
      one = makeTrack(i);
      unsplit = makeTrack(100 + i);
      tracks.clear();
      for (int k = 0; k < n; ++k)
         tracks.push_back(makeTrack(10 * i + k));
      ca->Clear();
      for (int k = 0; k < n; ++k)
         new ((*ca)[k]) TObjString(("o" + std::to_string(i) + "_" + std::to_string(k)).c_str());
      t.Fill();
   }
   t.ResetBranchAddresses();
   delete ca;
}
} // namespace

void tree_writer(const char *fname)
{
   TFile f(fname, "RECREATE");
   TTree t("tree", "branch kinds");
   fill(t, 25);
   t.Write();
   // Memory-resident tree written as a whole: its baskets stay inside the TTree object (TBranch::fBaskets).
   TTree mem("memtree", "baskets inside the TTree object");
   mem.SetDirectory(nullptr);
   fill(mem, 7);
   f.WriteObject(&mem, "memtree");
   // A tree with several baskets per branch.
   TTree many("manybaskets", "small baskets");
   many.SetAutoFlush(10);
   fill(many, 35);
   many.Write();
}

void tree_dump(const char *fname, const char *tname)
{
   TFile f(fname);
   auto *t = f.Get<TTree>(tname);
   Int_t n;
   Float_t arr[8];
   Double_t d;
   Char_t cstr[32];
   Bool_t flag;
   std::vector<float> *vf = nullptr;
   std::string *sstr = nullptr;
   Track *one = nullptr, *unsplit = nullptr;
   std::vector<Track> *tracks = nullptr;
   TClonesArray *ca = nullptr;
   t->SetBranchAddress("n", &n);
   t->SetBranchAddress("arr", arr);
   t->SetBranchAddress("d", &d);
   t->SetBranchAddress("cstr", cstr);
   t->SetBranchAddress("flag", &flag);
   t->SetBranchAddress("vf", &vf);
   t->SetBranchAddress("sstr", &sstr);
   t->SetBranchAddress("one", &one);
   t->SetBranchAddress("unsplit", &unsplit);
   t->SetBranchAddress("tracks", &tracks);
   t->SetBranchAddress("clones", &ca);
   for (Long64_t e = 0; e < t->GetEntries(); ++e) {
      t->GetEntry(e);
      printf("ENTRY %lld n=%d arr=", e, n);
      for (int k = 0; k < n; ++k)
         printf("%g,", arr[k]);
      printf(" d=%g cstr=%s flag=%d vf=%zu sstr=%s one=%d/%d/%g/%g/%zu/%s unsplit=%d/%s tracks=", d, cstr, flag,
             vf->size(), sstr->c_str(), one->charge, one->id, one->pt, one->q, one->samples.size(), one->label.c_str(),
             unsplit->id, unsplit->label.c_str());
      for (auto &tr : *tracks)
         printf("%d:%g:%zu:%s,", tr.id, tr.q, tr.samples.size(), tr.label.c_str());
      printf(" clones=");
      for (int k = 0; k < ca->GetEntriesFast(); ++k)
         printf("%s,", ((TObjString *)ca->At(k))->GetString().Data());
      printf("\n");
   }
}
