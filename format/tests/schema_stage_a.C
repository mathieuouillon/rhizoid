// Test 3, stage A: write SchemaEvent version 1. Run through verify_schema_evolution.C, or alone:
//    root -l -b -q 'format/tests/schema_stage_a.C+("format/tests/build/schema_test.root")'

#include <TFile.h>
#include <TTree.h>
#include <TClass.h>
#include <TList.h>
#include <TParameter.h>
#include <TStreamerInfo.h>
#include <TStreamerElement.h>
#include <Rtypes.h>
#include <cstdio>
#include <memory>

class SchemaEvent {
public:
   int id = 0;
   float energy = 0.f;
   ClassDef(SchemaEvent, 1)
};

int schema_stage_a(const char *fname)
{
   int fails = 0;
   auto check = [&fails](const char *label, bool ok) {
      fails += !ok;
      printf("[%s] A: %s\n", ok ? "PASS" : "FAIL", label);
   };
   {
      std::unique_ptr<TFile> f(TFile::Open(fname, "RECREATE"));
      SchemaEvent ev;
      SchemaEvent *pev = &ev;
      TTree t("events", "SchemaEvent v1");
      t.Branch("ev", &pev, 32000, 99);
      for (int i = 0; i < 5; ++i) {
         ev.id = 100 + i;
         ev.energy = 1.1f * (i + 1);
         t.Fill();
      }
      t.Write();
      ev.id = 7;
      ev.energy = 2.5f;
      f->WriteObject(&ev, "single");
      TParameter<Long64_t> cs("checksum_v1", TClass::GetClass("SchemaEvent")->GetCheckSum());
      cs.Write();
   }

   std::unique_ptr<TFile> f(TFile::Open(fname, "READ"));
   std::unique_ptr<TList> infos(f->GetStreamerInfoList());
   auto *si = static_cast<TStreamerInfo *>(infos->FindObject("SchemaEvent"));
   check("file holds a TStreamerInfo for SchemaEvent", si != nullptr);
   if (!si)
      return fails + 1;
   printf("   StreamerInfo SchemaEvent classversion=%d checksum=0x%08x\n", si->GetClassVersion(), si->GetCheckSum());
   for (auto *obj : *si->GetElements()) {
      auto *el = static_cast<TStreamerElement *>(obj);
      printf("     element %-8s type=%-6s code=%-2d offset=%d\n", el->GetName(), el->GetTypeName(), el->GetType(),
             el->GetOffset());
   }
   check("on-file class version is 1", si->GetClassVersion() == 1);
   check("on-file elements are exactly: int id, float energy",
         si->GetElements()->GetEntries() == 2 && TString(si->GetElement(0)->GetName()) == "id" &&
            TString(si->GetElement(0)->GetTypeName()) == "int" && TString(si->GetElement(1)->GetName()) == "energy" &&
            TString(si->GetElement(1)->GetTypeName()) == "float");
   check("on-file checksum == TClass::GetCheckSum() of the writing process",
         si->GetCheckSum() == TClass::GetClass("SchemaEvent")->GetCheckSum());
   return fails;
}
