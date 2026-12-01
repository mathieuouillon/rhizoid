// Writes, with ROOT itself, what its users write and tests seldom do. Three
// files, not compressed (the bases the `edited_files` fuzz target edits):
// `leaves`, `objects` and `layout`. The fixtures of `tests/odd.rs`, which
// says what each holds; ROOT reads the numbers again in `tests/coverage.rs`.
//
//   root -b -q -l 'tests/cross/root_odd.C+("crates/rhizoid-io/tests/data/root_odd")'

#include <ROOT/TIOFeatures.hxx>
#include <TBits.h>
#include <TClonesArray.h>
#include <TDirectory.h>
#include <TFile.h>
#include <TH1D.h>
#include <TKey.h>
#include <TList.h>
#include <TLorentzVector.h>
#include <TMap.h>
#include <TNamed.h>
#include <TNtuple.h>
#include <TNtupleD.h>
#include <TObjArray.h>
#include <TObjString.h>
#include <TParameter.h>
#include <TProcessID.h>
#include <TRef.h>
#include <TString.h>
#include <TTree.h>
#include <TVector3.h>
#include <TVectorD.h>
#include <TMatrixD.h>

#include <array>
#include <cstring>
#include <deque>
#include <list>
#include <map>
#include <set>
#include <string>
#include <vector>

// Arrays behind pointers, and a class with no object of its own.
class Counted : public TObject {
public:
   Int_t fN = 0;
   Float_t *fA = nullptr;    //[fN]
   Double32_t *fD = nullptr; //[fN]
   ClassDef(Counted, 1)
};

class Abstract : public TObject {
public:
   Int_t fX = 0;
   virtual void pure() = 0;
   ClassDef(Abstract, 1)
};

class Concrete : public Abstract {
public:
   void pure() override {}
   ClassDef(Concrete, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class Counted+;
#pragma link C++ class Abstract+;
#pragma link C++ class Concrete+;
#pragma link C++ class std::vector<std::vector<int>>+;
#pragma link C++ class std::vector<std::vector<std::vector<short>>>+;
#pragma link C++ class std::map<int, std::vector<float>>+;
#pragma link C++ class std::map<std::string, std::vector<int>>+;
#pragma link C++ class std::map<std::string, double>+;
#pragma link C++ class std::vector<std::pair<int, float>>+;
#pragma link C++ class std::multimap<int, int>+;
#pragma link C++ class std::vector<std::set<int>>+;
#pragma link C++ class std::set<std::string>+;
#pragma link C++ class std::multiset<int>+;
#pragma link C++ class std::vector<TVector3>+;
#endif

static const int N = 40;

// Leaf lists: the members back to back.
#pragma pack(push, 1)
struct Mixed { Double_t d; Int_t i; Short_t s; Char_t b; Bool_t o; Long64_t l; };
struct Arrays { Float_t x[3]; Int_t k[2]; UChar_t u[5]; };
#pragma pack(pop)
struct Texted { Float_t x; Int_t n; Char_t name[300]; };

void leaves(const char *path)
{
   TFile f(path, "RECREATE", "", 0);

   // Counted by each kind of integer; two dimensions; counts of nothing.
   {
      TTree t("counted", "");
      UChar_t nb; Short_t ns; UInt_t ni; Long64_t nl; Int_t zero = 0;
      Float_t fb[8]; Double_t fs[8]; Short_t fi[8][3]; Char_t fl[8][2][2]; Int_t fz[8]; Bool_t fo[8];
      t.Branch("nb", &nb, "nb/b", 256);
      t.Branch("ns", &ns, "ns/S", 256);
      t.Branch("ni", &ni, "ni/i", 256);
      t.Branch("nl", &nl, "nl/L", 256);
      t.Branch("zero", &zero, "zero/I", 256);
      t.Branch("fb", fb, "fb[nb]/F", 256);
      t.Branch("fs", fs, "fs[ns]/D", 256);
      t.Branch("fi", fi, "fi[ni][3]/S", 256);
      t.Branch("fl", fl, "fl[nl][2][2]/B", 256);
      t.Branch("fz", fz, "fz[zero]/I", 256);
      t.Branch("fo", fo, "fo[nb]/O", 256);
      for (int e = 0; e < N; ++e) {
         nb = e % 5; ns = e % 3; ni = e % 4; nl = e % 2;
         for (int k = 0; k < 8; ++k) {
            fb[k] = e + k / 4.f; fs[k] = e - k; fo[k] = (e + k) % 2; fz[k] = 1;
            for (int j = 0; j < 3; ++j) fi[k][j] = 100 * e + 10 * k + j;
            for (int j = 0; j < 4; ++j) fl[k][j / 2][j % 2] = e + j;
         }
         t.Fill();
      }
      t.Write();
   }
   // Arrays of two and three dimensions, of one, and longer than a basket.
   {
      TTree t("fixed", "");
      Float_t m[2][3]; Int_t c[2][2][2]; Double_t one[1]; Short_t big[600]; Bool_t o[4]; ULong64_t u = 0;
      t.Branch("m", m, "m[2][3]/F", 256);
      t.Branch("c", c, "c[2][2][2]/I", 256);
      t.Branch("one", one, "one[1]/D", 256);
      t.Branch("big", big, "big[600]/S", 256);
      t.Branch("o", o, "o[4]/O", 256);
      t.Branch("u", &u, "u/l", 256);
      for (int e = 0; e < N; ++e) {
         for (int k = 0; k < 6; ++k) m[k / 3][k % 3] = e + k / 8.f;
         for (int k = 0; k < 8; ++k) c[k / 4][k / 2 % 2][k % 2] = 10 * e + k;
         one[0] = -e;
         for (int k = 0; k < 600; ++k) big[k] = e + k;
         for (int k = 0; k < 4; ++k) o[k] = (e >> k) & 1;
         u = 0xFFFFFFFFFFFFFFFFull - e;
         t.Fill();
      }
      t.Write();
   }
   // Truncated numbers, alone, in arrays, with ranges and with bits only.
   {
      TTree t("packed", "");
      Double32_t d, dr, db, da[3]; Float16_t h, hr, ha[3]; Int_t n; Double32_t dv[4];
      t.Branch("n", &n, "n/I", 256);
      t.Branch("d", &d, "d/d", 256);
      t.Branch("dr", &dr, "dr/d[0,10,8]", 256);
      t.Branch("db", &db, "db/d[0,0,10]", 256);
      t.Branch("da", da, "da[3]/d[-1,1,16]", 256);
      t.Branch("dv", dv, "dv[n]/d[0,100,20]", 256);
      t.Branch("h", &h, "h/f", 256);
      t.Branch("hr", &hr, "hr/f[0,10,6]", 256);
      t.Branch("ha", ha, "ha[3]/f[0,0,5]", 256);
      for (int e = 0; e < N; ++e) {
         n = e % 4;
         d = e / 4.; dr = e / 4.; db = e / 4.; h = e / 4.f; hr = e / 4.f;
         for (int k = 0; k < 3; ++k) { da[k] = k / 2. - 0.5; ha[k] = e + k; }
         for (int k = 0; k < 4; ++k) dv[k] = e + k;
         t.Fill();
      }
      t.Write();
   }
   // Lists of leaves.
   {
      TTree t("lists", "");
      Mixed m; Arrays a; Texted x;
      t.Branch("m", &m, "d/D:i/I:s/S:b/B:o/O:l/L", 256);
      t.Branch("a", &a, "x[3]/F:k[2]/I:u[5]/b", 256);
      t.Branch("x", &x, "x/F:n/I:name/C", 256);
      for (int e = 0; e < N; ++e) {
         m = {e / 2., e, Short_t(-e), Char_t(e), e % 2 == 0, Long64_t(e) << 40};
         for (int k = 0; k < 5; ++k) { a.x[k % 3] = e + k % 3; a.k[k % 2] = e - k % 2; a.u[k] = e + k; }
         x.x = e; x.n = -e;
         const int len = e % 4 == 0 ? 0 : e % 4 == 1 ? 1 : e % 4 == 2 ? 254 : 255;
         std::memset(x.name, 'a' + e % 26, len); x.name[len] = 0;
         t.Fill();
      }
      t.Write();
   }
   // Strings at the limit of a short length; a string without offsets.
   {
      TTree t("strings", "");
      Char_t c[1000], d[8] = "same"; const char *p = nullptr; std::string s; TString ts;
      t.Branch("c", c, "c/C", 512);
      t.Branch("d", d, "d/C", 512);
      t.Branch("s", &s, 512);
      for (int e = 0; e < N; ++e) {
         const int len[] = {0, 1, 253, 254, 255, 256, 257, 900};
         std::memset(c, 'a' + e % 26, len[e % 8]); c[len[e % 8]] = 0;
         s = std::string(len[(e + 3) % 8], 's');
         t.Fill();
      }
      t.Write();
   }
   // Names.
   {
      TTree t("names", "");
      Int_t v = 0;
      for (const char *n : {"a.b", "a", "with space", "été", "UPPER", "x-y", "1st", "trailing.", "p(x)", "under_score"})
         t.Branch(n, &v, "v/I", 256);
      t.Branch("twice", &v, "twice/I", 256);
      t.Branch("twice", &v, "twice/I", 256);
      for (v = 0; v < N; ++v) t.Fill();
      t.SetAlias("doubled", "2*a");
      t.Write();
   }
   TNtuple nt("nt", "", "x:y:z", 256);
   TNtupleD nd("nd", "", "x:y", 256);
   for (int e = 0; e < N; ++e) { nt.Fill(e, e + 1, e + 2); nd.Fill(e / 3., -e); }
   nt.Write();
   nd.Write();
   // None, and no branch.
   TTree none("none", "");
   Int_t v = 0; std::vector<float> vf;
   none.Branch("v", &v, "v/I");
   none.Branch("vf", &vf);
   none.Write();
   TTree bare("bare", "");
   bare.Write();
   TTree counts("counts", "");
   counts.SetEntries(7);
   counts.Write();
   f.Close();
}

void objects(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   {
      TTree t("stl", "");
      std::vector<float> vf; std::vector<bool> vb; std::vector<char> vc; std::vector<std::string> vs;
      std::vector<std::vector<int>> vv; std::vector<std::vector<std::vector<short>>> v3;
      std::map<std::string, double> msd; std::map<int, std::vector<float>> miv; std::set<std::string> ss;
      std::list<double> ld; std::deque<int> dq; std::multiset<int> mi; std::vector<std::pair<int, float>> vp;
      std::pair<std::string, int> pr; std::array<float, 3> af; std::vector<Double32_t> vd; std::vector<Long64_t> vl;
      std::vector<TString> vt; std::vector<TVector3> v3v; std::multimap<int, int> mm; std::vector<std::set<int>> vset;
      t.Branch("vf", &vf, 256); t.Branch("vb", &vb, 256); t.Branch("vc", &vc, 256); t.Branch("vs", &vs, 256);
      t.Branch("vv", &vv, 256); t.Branch("v3", &v3, 256); t.Branch("msd", &msd, 256); t.Branch("miv", &miv, 256);
      t.Branch("ss", &ss, 256); t.Branch("ld", &ld, 256); t.Branch("dq", &dq, 256); t.Branch("mi", &mi, 256);
      t.Branch("vp", &vp, 256); t.Branch("vd", &vd, 256); t.Branch("vl", &vl, 256);
      t.Branch("vt", &vt, 256); t.Branch("v3v", &v3v, 256); t.Branch("v3w", &v3v, 256, 0);
      t.Branch("mm", &mm, 256); t.Branch("vset", &vset, 256);
      for (int e = 0; e < N; ++e) {
         const int n = e % 4;
         vf.assign(n, e); vb.assign(n, e % 2); vc.assign(n, 'a' + n); vs.assign(n, std::string(e, 'v'));
         vv.assign(n, std::vector<int>(e % 3, e)); v3.assign(n, std::vector<std::vector<short>>(2, std::vector<short>(e % 2, -e)));
         msd.clear(); miv.clear(); ss.clear(); ld.assign(n, e / 2.); dq.assign(n, -e); mi.clear(); vp.clear();
         vd.assign(n, e / 8.); vl.assign(n, Long64_t(e) << 33); vt.assign(n, TString('t', e)); v3v.assign(n, TVector3(e, 1, 2));
         mm.clear(); vset.assign(n, std::set<int>{e, e + 1});
         for (int k = 0; k < n; ++k) {
            msd[std::string(k + 1, 'm')] = e; miv[k] = std::vector<float>(k, e); ss.insert(std::string(k, 's'));
            mi.insert(k / 2); vp.emplace_back(k, e); mm.emplace(k / 2, e);
         }
         t.Fill();
      }
      t.Write();
   }
   {
      TTree t("root", "");
      TClonesArray ca("TVector3"), cu("TVector3"); TLorentzVector lv; TBits bits; TObjString os; TNamed nm;
      TVectorD vec(3); TRef ref; TObject *pn = nullptr; TNamed target("target", "");
      TVector3 *maybe = nullptr; TString str;
      ca.BypassStreamer(true);
      t.Branch("ca", &ca, 256, 99); t.Branch("cu", &cu, 256, 0); t.Branch("lv", &lv, 256, 99);
      t.Branch("lu", &lv, 256, 0); t.Branch("bits", &bits, 256, 0); t.Branch("os", &os, 256, 0); t.Branch("nm", &nm, 256, 99);
      t.Branch("vec", &vec, 256, 0); t.Branch("ref", &ref, 256, 99); t.Branch("str", &str, 256);
      TProcessID::AssignID(&target);
      for (int e = 0; e < N; ++e) {
         ca.Clear(); cu.Clear();
         for (int k = 0; k < e % 4; ++k) { new (ca[k]) TVector3(e, k, 1); new (cu[k]) TVector3(k, e, 2); }
         lv.SetPxPyPzE(e, 1, 2, e + 3);
         bits.ResetAllBits(); bits.SetBitNumber(e); bits.Compact();
         os.SetString(TString('o', e)); nm.SetNameTitle(TString::Format("n%d", e), TString('t', 300 * (e % 2)));
         for (int k = 0; k < 3; ++k) vec[k] = e + k;
         ref = e % 2 ? &target : nullptr;
         str = TString('q', e % 3 * 200);
         t.Fill();
      }
      t.Write();
   }
   // Arrays behind pointers, with offsets made from their counts; which ROOT
   // reads with the class's dictionary only.
   {
      TTree t("pointers", "");
      ROOT::TIOFeatures io;
      io.Set(ROOT::Experimental::EIOFeatures::kGenerateOffsetMap);
      t.SetIOFeatures(io);
      Float_t fa[4]; Double32_t fd[4];
      Counted counted, *pc = &counted;
      counted.fA = fa; counted.fD = fd;
      t.Branch("cc.", &pc, 256, 99);
      for (int e = 0; e < N; ++e) {
         counted.fN = e % 4;
         for (int k = 0; k < 4; ++k) { fa[k] = e + k; fd[k] = e - k; }
         t.Fill();
      }
      // In part still in memory.
      f.WriteTObject(&t);
      counted.fA = nullptr; counted.fD = nullptr;
   }
   // A pointer to nothing, every second entry.
   {
      TTree t("null", "");
      Concrete object;
      Abstract *a = &object;
      t.BranchOld("a", "Abstract", &a, 256, 0);
      for (int e = 0; e < N; ++e) {
         object.fX = e;
         a = e % 2 ? nullptr : &object;
         t.Fill();
      }
      t.Write();
   }
   // Under keys.
   TList list; list.SetName("list");
   TNamed a("a", "first"), b("b", "second");
   list.Add(&a, "option of a"); list.Add(&b); list.Add(&a);
   list.Write("list", TObject::kSingleKey);
   list.Write();
   TMap map; TObjString k1("key"), v1("value");
   map.Add(&k1, &v1);
   map.Write("map", TObject::kSingleKey);
   TObjArray arr(5);
   arr.AddAt(&a, 3);
   arr.Write("arr", TObject::kSingleKey);
   // Of objects member by member, or one by one, some of them not there.
   TClonesArray together("TVector3"), apart("TVector3"), holed("TVector3");
   for (int k = 0; k < 5; ++k) {
      new (together[k]) TVector3(k, 10 * k, 1);
      new (apart[k]) TVector3(k, 10 * k, 1);
      if (k % 2)
         new (holed[k]) TVector3(k, 10 * k, 1);
   }
   together.BypassStreamer(true);
   apart.BypassStreamer(false);
   holed.BypassStreamer(false);
   together.Write("together", TObject::kSingleKey);
   apart.Write("apart", TObject::kSingleKey);
   holed.Write("holed", TObject::kSingleKey);
   TParameter<double>("pd", 2.5).Write();
   TParameter<Long64_t>("pl", 1ll << 40).Write();
   TParameter<bool>("pb", true).Write();
   TMatrixD mat(2, 3);
   for (int k = 0; k < 6; ++k) mat(k / 3, k % 3) = k;
   mat.Write("mat");
   TVectorD(3).Write("zeros");
   TObjString("").Write("empty");
   std::vector<int> vi{1, 2, 3};
   f.WriteObject(&vi, "vi");
   std::string text(400, 'x');
   f.WriteObject(&text, "text");
   std::map<std::string, std::vector<int>> msv{{"one", {1}}, {"none", {}}};
   f.WriteObject(&msv, "msv");
   f.Close();
}

void layout(const char *path)
{
   TFile f(path, "RECREATE", "a title", 0);
   Int_t x = 0, n = 0; Float_t y[4] = {0.5, 1.5, 2.5, 3.5};
   auto make = [&](const char *name) {
      auto t = new TTree(name, "");
      t->Branch("x", &x, "x/I", 256);
      t->Branch("n", &n, "n/I", 256);
      t->Branch("y", y, "y[n]/F", 256);
      return t;
   };
   auto fill = [&](TTree *t, int from, int to) {
      for (x = from; x < to; ++x) { n = x % 4; t->Fill(); }
   };
   // Baskets never flushed: kept in the tree object.
   auto kept = make("kept");
   kept->SetAutoFlush(0);
   fill(kept, 0, 100);
   f.WriteTObject(kept);
   // Saved as it grew: several cycles, the last of them whole.
   auto saved = make("saved");
   fill(saved, 0, 60);
   saved->AutoSave();
   fill(saved, 60, 100);
   saved->Write();
   // Clusters of several sizes.
   auto clusters = make("clusters");
   clusters->SetAutoFlush(10);
   fill(clusters, 0, 25);
   clusters->SetAutoFlush(7);
   fill(clusters, 25, 60);
   clusters->FlushBaskets();
   clusters->SetAutoFlush(50);
   fill(clusters, 60, 100);
   clusters->Write();
   // Copied without decompression, twice; and a part of it.
   auto fast = clusters->CloneTree(-1, "fast");
   fast->SetName("fast");
   fast->CopyEntries(clusters, -1, "fast");
   fast->Write();
   auto part = clusters->CopyTree("x % 3 == 1");
   part->SetName("part");
   part->Write();
   // Offsets made from the counts.
   auto features = new TTree("features", "");
   ROOT::TIOFeatures io;
   io.Set(ROOT::Experimental::EIOFeatures::kGenerateOffsetMap);
   features->SetIOFeatures(io);
   std::vector<float> vf;
   Char_t c[40];
   features->Branch("x", &x, "x/I", 256);
   features->Branch("n", &n, "n/I", 256);
   features->Branch("y", y, "y[n]/F", 256);
   features->Branch("c", c, "c/C", 256);
   features->Branch("vf", &vf, 256);
   for (x = 0; x < 100; ++x) {
      n = x % 4; vf.assign(n, x);
      std::memset(c, 'c', x % 30); c[x % 30] = 0;
      features->Fill();
   }
   features->Write();
   // The same, in part still in memory.
   x = 100; n = 3; vf.assign(n, x); c[0] = 'z'; c[1] = 0;
   features->Fill();
   x = 101; n = 1; vf.assign(n, x); c[0] = 0;
   features->Fill();
   f.WriteTObject(features, "features_kept");
   // One string as long, with its length, as a basket has offsets.
   auto exact = new TTree("exact", "");
   Char_t thousand[1000];
   std::memset(thousand, 'e', 995); thousand[995] = 0;
   exact->Branch("c", thousand, "c/C");
   exact->SetAutoFlush(0);
   exact->Fill();
   f.WriteTObject(exact);
   // A codec to each branch, and what does not get smaller with one.
   auto codecs = new TTree("codecs", "");
   Int_t zlib, lzma, lz4, zstd, raw;
   codecs->Branch("zlib", &zlib, "zlib/I", 512)->SetCompressionSettings(101);
   codecs->Branch("lzma", &lzma, "lzma/I", 512)->SetCompressionSettings(201);
   codecs->Branch("lz4", &lz4, "lz4/I", 512)->SetCompressionSettings(404);
   codecs->Branch("zstd", &zstd, "zstd/I", 512)->SetCompressionSettings(505);
   codecs->Branch("raw", &raw, "raw/I", 512)->SetCompressionSettings(505);
   UInt_t r = 12345;
   for (x = 0; x < 300; ++x) {
      zlib = lzma = lz4 = zstd = x;
      r = r * 1664525u + 1013904223u; raw = r;
      codecs->Fill();
   }
   codecs->Write();
   // A friend, a circular tree, a tree whose branch was dropped.
   auto friends = make("friends");
   fill(friends, 0, 100);
   friends->AddFriend(clusters, "c");
   friends->BuildIndex("x");
   friends->GetUserInfo()->Add(new TNamed("info", "of the user"));
   friends->Write();
   auto circular = make("circular");
   circular->SetCircular(20);
   fill(circular, 0, 100);
   circular->Write();
   auto dropped = make("dropped");
   fill(dropped, 0, 20);
   dropped->GetListOfLeaves()->RemoveAt(0);
   dropped->GetListOfBranches()->RemoveAt(0);
   dropped->GetListOfBranches()->Compress();
   dropped->GetListOfLeaves()->Compress();
   dropped->Write();
   // Cycles, some of them deleted; directories with names of their own.
   for (int k = 1; k <= 4; ++k) TNamed("cycled", TString::Format("%d", k).Data()).Write();
   f.Delete("cycled;2");
   TNamed("gone", TString('g', 500).Data()).Write();
   f.Delete("gone;*");
   auto d = f.mkdir("dir", "a directory");
   d->cd();
   TNamed("cycled", "in dir").Write();
   auto deep = d->mkdir("a")->mkdir("b")->mkdir("c");
   deep->cd();
   TH1D h("h", "", 4, 0, 4); h.SetDirectory(nullptr); h.Fill(1.5); h.Write();
   d->mkdir("empty");
   f.cd();
   TNamed("dir2", "").Write();
   TNamed(TString('n', 300).Data(), "a long name").Write();
   TNamed("été \t name", "letters").Write();
   TNamed("", "no name").Write("");
   TNamed("title", TString('t', 20000).Data()).Write();
   f.Close();
}

void root_odd(const char *prefix)
{
   leaves((std::string(prefix) + "_leaves.root").c_str());
   objects((std::string(prefix) + "_objects.root").c_str());
   layout((std::string(prefix) + "_layout.root").c_str());
}
