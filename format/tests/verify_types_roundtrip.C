// Test 2: write and read back every major data category, asserting equality or the documented precision.
//
// Must be compiled with ACLiC so rootcling generates a real dictionary for RTEvent:
//    root -l -b -q 'format/tests/verify_types_roundtrip.C+'
// Writes format/tests/build/types_roundtrip.root (+ types_rntuple.root). The exit status is the number of
// failed checks.

#include <TFile.h>
#include <TTree.h>
#include <TH1D.h>
#include <TH2F.h>
#include <TGraphErrors.h>
#include <TF1.h>
#include <TCanvas.h>
#include <TList.h>
#include <TClonesArray.h>
#include <TObjArray.h>
#include <TObjString.h>
#include <TParameter.h>
#include <TMacro.h>
#include <TClass.h>
#include <TStreamerInfo.h>
#include <TStreamerElement.h>
#include <TVirtualStreamerInfo.h>
#include <TSystem.h>
#include <TROOT.h>
#include <TString.h>
#include <Rtypes.h>
#include <ROOT/RVersion.hxx>
#include <ROOT/RVec.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <ROOT/RNTupleReader.hxx>

#include <cmath>
#include <cstdio>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <vector>

#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT; // RNTupleModel/Writer/Reader left ROOT::Experimental in 6.36
#else
namespace RNT = ROOT::Experimental;
#endif

namespace {
int gFails = 0;
void check(const char *label, bool ok, const TString &detail = "")
{
   if (!ok)
      ++gFails;
   printf("[%s] %s%s%s%s\n", ok ? "PASS" : "FAIL", label, detail.IsNull() ? "" : "  (", detail.Data(),
          detail.IsNull() ? "" : ")");
}
} // namespace

// A non-TObject class with a dictionary (ClassDef) covering primitives, reduced precision, arrays and STL.
struct RTEvent {
   Int_t fInt = 0;
   Long64_t fLong = 0;
   Double_t fDouble = 0;
   Double32_t fD32Plain = 0;  // no range: written as a 32-bit float
   Double32_t fD32Range = 0;  //[0,100,10] 10-bit unsigned integer over [0,100]
   Double32_t fD32Mant = 0;   //[0,0,10] float with a 10-bit mantissa
   Float16_t fF16 = 0;        // default: 12-bit mantissa
   Float16_t fF16Range = 0;   //[-1,1,8] 8-bit unsigned integer over [-1,1]
   Int_t fFixed[3] = {0, 0, 0};
   Int_t fN = 0;
   Double_t *fVar = nullptr;  //[fN] variable-length array
   Int_t fTransient = 0;      //! not written
   std::vector<double> fVec;
   std::map<std::string, int> fMap;
   ROOT::VecOps::RVec<float> fRVec;

   RTEvent() = default;
   RTEvent(const RTEvent &) = delete;
   RTEvent &operator=(const RTEvent &) = delete;
   virtual ~RTEvent() { delete[] fVar; }
   void SetVar(std::vector<double> v)
   {
      delete[] fVar;
      fN = v.size();
      fVar = new Double_t[fN];
      for (int i = 0; i < fN; ++i)
         fVar[i] = v[i];
   }
   ClassDef(RTEvent, 1)
};

// A class deliberately hidden from rootcling, so it has no dictionary.
int WriteWithoutDictionary(TFile &f);
#ifndef __ROOTCLING__
struct NoDictionary {
   int fA = 1;
};
int WriteWithoutDictionary(TFile &f)
{
   NoDictionary nd;
   return f.WriteObject(&nd, "nodict");
}
#endif

namespace {
const double kPi = 3.14159265358979323846;

void FillEvent(RTEvent &e)
{
   e.fInt = -123456;
   e.fLong = 1234567890123LL;
   e.fDouble = kPi;
   e.fD32Plain = kPi;
   e.fD32Range = 42.123456789;
   e.fD32Mant = kPi;
   e.fF16 = static_cast<Float16_t>(kPi);
   e.fF16Range = 0.3333333f;
   e.fFixed[0] = 7;
   e.fFixed[1] = 8;
   e.fFixed[2] = 9;
   e.SetVar({1.5, 2.5, 3.5, 4.5});
   e.fTransient = 99;
   e.fVec = {0.1, 0.2, 0.3};
   e.fMap = {{"alpha", 1}, {"beta", 2}};
   e.fRVec = {1.f, 2.f, 3.f};
}

void CheckEvent(const char *where, const RTEvent &e)
{
   TString w(where);
   check(w + ": Int_t exact", e.fInt == -123456, TString::Format("%d", e.fInt));
   check(w + ": Long64_t exact", e.fLong == 1234567890123LL, TString::Format("%lld", e.fLong));
   check(w + ": Double_t bit-exact", e.fDouble == kPi, TString::Format("%.17g", e.fDouble));
   check(w + ": Double32_t (no range) == (double)(float)x", e.fD32Plain == (double)(float)kPi && e.fD32Plain != kPi,
         TString::Format("%.17g", e.fD32Plain));
   const double rangeTol = 100.0 / (1 << 10);
   check(w + ": Double32_t [0,100,10] within range/2^10, not exact",
         std::abs(e.fD32Range - 42.123456789) <= rangeTol && e.fD32Range != 42.123456789,
         TString::Format("%.10g, |err|=%.3g <= %.3g", e.fD32Range, std::abs(e.fD32Range - 42.123456789), rangeTol));
   check(w + ": Double32_t [0,0,10] relative error <= 2^-10, not exact",
         std::abs(e.fD32Mant - kPi) / kPi <= std::ldexp(1., -10) && e.fD32Mant != (double)(float)kPi,
         TString::Format("%.10g", e.fD32Mant));
   check(w + ": Float16_t (default 12-bit mantissa) relative error <= 2^-12, not exact",
         std::abs(e.fF16 - (float)kPi) / kPi <= std::ldexp(1., -12) && e.fF16 != (float)kPi,
         TString::Format("%.9g", (double)e.fF16));
   check(w + ": Float16_t [-1,1,8] within 2/2^8", std::abs(e.fF16Range - 0.3333333f) <= 2.0 / (1 << 8),
         TString::Format("%.9g", (double)e.fF16Range));
   check(w + ": fixed array Int_t[3]", e.fFixed[0] == 7 && e.fFixed[1] == 8 && e.fFixed[2] == 9);
   check(w + ": variable array //[fN]",
         e.fN == 4 && e.fVar && e.fVar[0] == 1.5 && e.fVar[3] == 4.5, TString::Format("fN=%d", e.fN));
   check(w + ": transient //! member not restored", e.fTransient == 0, TString::Format("%d", e.fTransient));
   check(w + ": std::vector<double>", e.fVec == std::vector<double>{0.1, 0.2, 0.3});
   check(w + ": std::map<std::string,int>", e.fMap.size() == 2 && e.fMap.at("alpha") == 1 && e.fMap.at("beta") == 2);
   check(w + ": ROOT::VecOps::RVec<float>", e.fRVec.size() == 3 && e.fRVec[2] == 3.f);
}
} // namespace

int verify_types_roundtrip()
{
   TString dir = gSystem->GetDirName(__FILE__);
   TString build = dir + "/build";
   gSystem->mkdir(build, true);
   TString fname = build + "/types_roundtrip.root";
   TString nname = build + "/types_rntuple.root";
   printf("ROOT %s, writing %s\n", gROOT->GetVersion(), fname.Data());

   // ---------------------------------------------------------------- write
   {
      auto f = std::unique_ptr<TFile>(TFile::Open(fname, "RECREATE"));
      RTEvent ev;
      FillEvent(ev);
      check("RTEvent has a compiled dictionary", TClass::GetClass("RTEvent")->HasDictionary());
      f->WriteObject(&ev, "event");

      TTree t("tree", "RTEvent split 99");
      RTEvent *pev = &ev;
      t.Branch("ev", &pev, 32000, 99);
      t.Fill();
      t.Write();

      TH1D h1("h1d", "TH1D", 50, -3, 3);
      TH2F h2("h2f", "TH2F", 10, 0, 1, 10, 0, 1);
      for (int i = 0; i < 1000; ++i) {
         h1.Fill(std::sin(i * 0.37) * 3);
         h2.Fill((i % 10) / 10.0 + 0.05, (i % 7) / 7.0 + 0.05, 0.5);
      }
      h1.Write();
      h2.Write();
      TGraphErrors g(3);
      for (int i = 0; i < 3; ++i) {
         g.SetPoint(i, i, i * i);
         g.SetPointError(i, 0.1, 0.2 * i);
      }
      g.SetName("gr");
      g.Write();
      TF1 fn("fgaus", "gaus", -3, 3);
      fn.SetParameters(2.0, 0.5, 1.2);
      fn.Write();
      TCanvas c("canvas", "canvas", 400, 300);
      h1.Draw();
      c.Write();
      TClonesArray ca("TObjString", 3);
      for (int i = 0; i < 3; ++i)
         new (ca[i]) TObjString(TString::Format("clone%d", i));
      f->WriteObject(&ca, "clones");
      TObjArray oa;
      oa.SetOwner(true);
      oa.Add(new TObjString("a"));
      oa.Add(new TObjString("b"));
      f->WriteObject(&oa, "objarray");
      TParameter<int> pi("pint", 17);
      pi.Write();
      TMacro m("macro", "a macro");
      m.AddLine("void macro() { printf(\"hi\\n\"); }");
      m.Write();
      TObjString s("a TObjString payload");
      f->WriteObject(&s, "str");

      // Negative cases, see section "Negative verification" below.
      int nd = WriteWithoutDictionary(*f);
      check("class without dictionary: TFile::WriteObject returns 0 (nothing written)", nd == 0,
            TString::Format("returned %d", nd));
      std::optional<double> opt = 2.5;
      int no = f->WriteObjectAny(&opt, "std::optional<double>", "optional");
      printf("[INFO] classic I/O WriteObjectAny(std::optional<double>) returned %d bytes (no error raised)\n", no);
   }

   // ---------------------------------------------------------------- read
   {
      auto f = std::unique_ptr<TFile>(TFile::Open(fname, "READ"));
      std::unique_ptr<RTEvent> ev(f->Get<RTEvent>("event"));
      check("RTEvent read back from its key", ev != nullptr);
      if (ev)
         CheckEvent("key", *ev);

      auto *t = f->Get<TTree>("tree");
      RTEvent *pev = nullptr;
      t->SetBranchAddress("ev", &pev);
      t->GetEntry(0);
      check("RTEvent branch is split into sub-branches", t->GetListOfLeaves()->GetEntries() > 10,
            TString::Format("%d leaves", t->GetListOfLeaves()->GetEntries()));
      CheckEvent("tree", *pev);
      t->ResetBranchAddresses();
      delete pev;

      // On-file schema of the reduced-precision members.
      auto *si = static_cast<TStreamerInfo *>(TClass::GetClass("RTEvent")->GetStreamerInfo(1));
      auto *eR = si->GetElement(si->GetElements()->IndexOf(si->GetElements()->FindObject("fD32Range")));
      auto *eF = si->GetElement(si->GetElements()->IndexOf(si->GetElements()->FindObject("fF16")));
      check("TStreamerElement fD32Range: type kDouble32 (9), range [0,100] with a factor",
            eR->GetType() == TVirtualStreamerInfo::kDouble32 && eR->GetXmin() == 0 && eR->GetXmax() == 100 &&
               eR->GetFactor() > 0,
            TString::Format("type=%d xmin=%g xmax=%g factor=%g", eR->GetType(), eR->GetXmin(), eR->GetXmax(),
                            eR->GetFactor()));
      check("TStreamerElement fF16: type kFloat16 (19)", eF->GetType() == TVirtualStreamerInfo::kFloat16,
            TString::Format("type=%d", eF->GetType()));

      std::unique_ptr<TH1D> h1(f->Get<TH1D>("h1d"));
      TH1D ref1("ref1", "", 50, -3, 3);
      ref1.SetDirectory(nullptr);
      for (int i = 0; i < 1000; ++i)
         ref1.Fill(std::sin(i * 0.37) * 3);
      bool same = h1 && h1->GetEntries() == ref1.GetEntries();
      for (int b = 0; same && b <= 51; ++b)
         same = h1->GetBinContent(b) == ref1.GetBinContent(b);
      check("TH1D: entries and all bins (incl. under/overflow) identical", same);
      std::unique_ptr<TH2F> h2(f->Get<TH2F>("h2f"));
      check("TH2F: integral 500 (1000 x weight 0.5)", h2 && h2->Integral() == 500.,
            TString::Format("%g", h2 ? h2->Integral() : -1));
      std::unique_ptr<TGraphErrors> g(f->Get<TGraphErrors>("gr"));
      check("TGraphErrors: 3 points, y[2]=4, ey[2]=0.4",
            g && g->GetN() == 3 && g->GetY()[2] == 4. && std::abs(g->GetEY()[2] - 0.4) < 1e-15);
      std::unique_ptr<TF1> fn(f->Get<TF1>("fgaus"));
      TF1 reff("reff", "gaus", -3, 3);
      reff.SetParameters(2.0, 0.5, 1.2);
      check("TF1 (gaus): Eval(0.7) identical after read", fn && fn->Eval(0.7) == reff.Eval(0.7),
            TString::Format("%.17g", fn ? fn->Eval(0.7) : -1.));
      std::unique_ptr<TCanvas> c(f->Get<TCanvas>("canvas"));
      check("TCanvas: list of primitives contains the drawn TH1D",
            c && c->GetListOfPrimitives()->FindObject("h1d") != nullptr);
      std::unique_ptr<TClonesArray> ca(f->Get<TClonesArray>("clones"));
      check("TClonesArray of TObjString: 3 entries, [2]=='clone2'",
            ca && ca->GetEntries() == 3 && TString(((TObjString *)ca->At(2))->GetString()) == "clone2");
      std::unique_ptr<TObjArray> oa(f->Get<TObjArray>("objarray"));
      check("TObjArray: 2 entries, [1]=='b'", oa && oa->GetEntries() == 2 &&
                                                  TString(((TObjString *)oa->At(1))->GetString()) == "b");
      if (oa)
         oa->SetOwner(true);
      std::unique_ptr<TParameter<int>> pi(f->Get<TParameter<int>>("pint"));
      check("TParameter<int> == 17", pi && pi->GetVal() == 17);
      std::unique_ptr<TMacro> m(f->Get<TMacro>("macro"));
      check("TMacro: one source line restored", m && m->GetListOfLines()->GetEntries() == 1);
      std::unique_ptr<TObjString> s(f->Get<TObjString>("str"));
      check("TObjString payload", s && s->GetString() == "a TObjString payload");

      // Negative verification.
      check("class without dictionary: no key was created", f->GetListOfKeys()->FindObject("nodict") == nullptr);
      auto *opt = static_cast<std::optional<double> *>(f->GetObjectChecked("optional", "std::optional<double>"));
      bool lost = !opt || !opt->has_value() || **opt != 2.5;
      check("std::optional<double> via classic I/O does NOT round-trip (documented as unsupported)", lost,
            opt ? TString::Format("has_value=%d value=%g", opt->has_value(), opt->has_value() ? **opt : 0.)
                : TString("null"));
   }

   // ---------------------------------------------------------------- RNTuple: std::optional is supported there
   {
      auto model = RNT::RNTupleModel::Create();
      auto o = model->MakeField<std::optional<double>>("o");
      auto v = model->MakeField<ROOT::VecOps::RVec<float>>("v");
      auto w = RNT::RNTupleWriter::Recreate(std::move(model), "opt", nname.Data());
      for (int i = 0; i < 4; ++i) {
         *o = (i % 2) ? std::optional<double>(i * 1.5) : std::nullopt;
         *v = ROOT::VecOps::RVec<float>(i, 0.5f);
         w->Fill();
      }
   }
   {
      auto r = RNT::RNTupleReader::Open("opt", nname.Data());
      auto vo = r->GetView<std::optional<double>>("o");
      auto vv = r->GetView<ROOT::VecOps::RVec<float>>("v");
      bool ok = r->GetNEntries() == 4;
      for (unsigned i = 0; ok && i < 4; ++i) {
         auto val = vo(i);
         ok = (i % 2) ? (val.has_value() && *val == i * 1.5) : !val.has_value();
         ok = ok && vv(i).size() == i;
      }
      check("RNTuple: std::optional<double> and RVec<float> round-trip (engaged and empty values)", ok);
   }

   printf("\n%d failure(s)\n", gFails);
   return gFails;
}
