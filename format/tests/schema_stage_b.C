// Test 3, stage B: read version-1 data with SchemaEvent version 2. Run through verify_schema_evolution.C.
//
// Changes from v1 -> v2:
//   id      (int)   -> renamed to eventId          : needs an I/O rule (#pragma read)
//   energy  (float) -> double                      : automatic schema evolution
//   pt      (new)   -> keeps its default -1.0      : automatic schema evolution
//   energyMeV (new) -> computed from onfile.energy : I/O rule

#include <TFile.h>
#include <TTree.h>
#include <TClass.h>
#include <TList.h>
#include <TParameter.h>
#include <TStreamerInfo.h>
#include <TStreamerElement.h>
#include <TSchemaRuleSet.h>
#include <TObjArray.h>
#include <Rtypes.h>
#include <cmath>
#include <cstdio>
#include <memory>

class SchemaEvent {
public:
   int eventId = -1;
   double energy = 0.;
   double pt = -1.0;
   double energyMeV = 0.;
   ClassDef(SchemaEvent, 2)
};

#ifdef __ROOTCLING__
#pragma read sourceClass = "SchemaEvent" version = "[1]" targetClass = "SchemaEvent" source = "int id" \
   target = "eventId" code = "{ eventId = onfile.id; }"
#pragma read sourceClass = "SchemaEvent" version = "[1]" targetClass = "SchemaEvent" source = "float energy" \
   target = "energyMeV" code = "{ energyMeV = 1000. * onfile.energy; }"
#endif

int schema_stage_b(const char *fname)
{
   int fails = 0;
   auto check = [&fails](const char *label, bool ok, double a = 0, double b = 0) {
      fails += !ok;
      printf("[%s] B: %s", ok ? "PASS" : "FAIL", label);
      if (a != 0 || b != 0)
         printf("  (%.9g vs %.9g)", a, b);
      printf("\n");
   };
   TClass *cl = TClass::GetClass("SchemaEvent");
   check("in-memory class version is 2", cl->GetClassVersion() == 2);
   const auto *rules = cl->GetSchemaRules();
   int nrules = rules ? rules->GetRules()->GetEntries() : 0;
   printf("   I/O rules registered for SchemaEvent: %d\n", nrules);
   check("both #pragma read rules are in the dictionary", nrules == 2);

   std::unique_ptr<TFile> f(TFile::Open(fname, "READ"));
   std::unique_ptr<TList> infos(f->GetStreamerInfoList());
   auto *onfile = static_cast<TStreamerInfo *>(infos->FindObject("SchemaEvent"));
   auto *inmem = static_cast<TStreamerInfo *>(cl->GetStreamerInfo());
   std::unique_ptr<TParameter<Long64_t>> cs(f->Get<TParameter<Long64_t>>("checksum_v1"));
   printf("   on-file v%d checksum=0x%08x, in-memory v%d checksum=0x%08x\n", onfile->GetClassVersion(),
          onfile->GetCheckSum(), inmem->GetClassVersion(), inmem->GetCheckSum());
   check("on-file checksum equals the one recorded by stage A", cs && onfile->GetCheckSum() == (UInt_t)cs->GetVal());
   check("layout change is visible: v1 and v2 checksums differ", onfile->GetCheckSum() != cl->GetCheckSum());
   check("in-memory v2 StreamerInfo has 4 elements", inmem->GetElements()->GetEntries() == 4);

   std::unique_ptr<SchemaEvent> single(f->Get<SchemaEvent>("single"));
   check("key 'single' reads as v2", single != nullptr);
   if (single) {
      check("rule renamed id -> eventId", single->eventId == 7, single->eventId, 7);
      check("float energy -> double energy (exact widening)", single->energy == (double)2.5f, single->energy, 2.5);
      check("new member pt keeps its default -1.0", single->pt == -1.0, single->pt, -1.0);
      check("rule computed energyMeV = 1000*energy", single->energyMeV == 2500., single->energyMeV, 2500.);
   }

   auto *t = f->Get<TTree>("events");
   SchemaEvent *pev = nullptr;
   t->SetBranchAddress("ev", &pev);
   bool allOk = t->GetEntries() == 5;
   for (Long64_t i = 0; allOk && i < t->GetEntries(); ++i) {
      t->GetEntry(i);
      const float e = 1.1f * (i + 1);
      allOk = pev->eventId == 100 + i && pev->energy == (double)e && pev->pt == -1.0 &&
              std::abs(pev->energyMeV - 1000. * e) < 1e-9;
      if (!allOk)
         printf("   entry %lld: eventId=%d energy=%.9g pt=%g energyMeV=%.9g\n", i, pev->eventId, pev->energy, pev->pt,
                pev->energyMeV);
   }
   check("split TTree branch: all 5 entries evolved (rename, widen, default, derived)", allOk);
   t->ResetBranchAddresses();
   delete pev;
   return fails;
}
