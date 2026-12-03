// Stage A of verify_evolution.py (spec §11.1): writes Evo version 1, with an I/O rule in its dictionary.
#include <TFile.h>
#include <Rtypes.h>
#include <cstdio>
#include <list>
#include <map>
#include <vector>

struct EvoPart {
   int id = 0;
   float w = 0;
   virtual ~EvoPart() = default;
   ClassDef(EvoPart, 1)
};

class EvoBase {
public:
   int base_val = 0;
   virtual ~EvoBase() = default;
   ClassDef(EvoBase, 1)
};

class Evo : public EvoBase {
public:
   int i2f = 0;              // int    -> float
   double d2i = 0;           // double -> int (truncation)
   short s2l = 0;            // short  -> Long64_t
   Long64_t l2s = 0;         // Long64_t -> short (narrowing)
   float arr[3] = {0, 0, 0}; // float[3] -> double[3]
   bool b2i = false;         // bool -> int
   std::vector<int> vec2list;            // vector<int> -> list<int>
   std::map<int, float> map2vecpair;     // map -> vector<pair>
   std::vector<double> vd2vd32;          // vector<double> -> vector<Double32_t>
   EvoPart inline2ptr;                   // EvoPart -> EvoPart* (not converted)
   EvoPart inline2arrow;                 // EvoPart -> EvoPart* //-> (converted)
   int removed = 0;                      // absent in v2
   int renamed_old = 0;                  // v2: renamed_new, with a rule in v1's dictionary too
   ClassDef(Evo, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class EvoPart+;
#pragma link C++ class EvoBase+;
#pragma link C++ class Evo+;
#pragma read sourceClass="Evo" targetClass="Evo" version="[1]" source="int renamed_old" target="renamed_old" code="{ renamed_old = onfile.renamed_old * 2; }"
#endif

void evolution_stage_a(const char *fname)
{
   TFile f(fname, "RECREATE");
   Evo e;
   e.base_val = 7;
   e.i2f = 3;
   e.d2i = -2.75;
   e.s2l = -12345;
   e.l2s = 70000; // 70000 mod 2^16 = 4464
   e.arr[0] = 1.5f;
   e.arr[1] = 2.5f;
   e.arr[2] = -0.25f;
   e.b2i = true;
   e.vec2list = {4, 5, 6};
   e.map2vecpair = {{1, 0.5f}, {2, 1.5f}};
   e.vd2vd32 = {0.125, 1e10};
   e.inline2ptr.id = 9;
   e.inline2ptr.w = 2.25f;
   e.inline2arrow.id = 8;
   e.inline2arrow.w = 1.75f;
   e.removed = 99;
   e.renamed_old = 41;
   f.WriteObject(&e, "evo");
   printf("STAGE_A_DONE\n");
}
