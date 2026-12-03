// Stage B of verify_evolution.py (spec §11.1): reads the file of stage A with Evo version 2, which has new
// member types, a removed member, an added member and a renamed member, and NO rule in its own dictionary.
#include <TFile.h>
#include <Rtypes.h>
#include <cstdio>
#include <list>
#include <map>
#include <utility>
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
   float i2f = 0;
   int d2i = 0;
   Long64_t s2l = 0;
   short l2s = 0;
   double arr[3] = {0, 0, 0};
   int b2i = 0;
   std::list<int> vec2list;
   std::vector<std::pair<int, float>> map2vecpair;
   std::vector<Double32_t> vd2vd32;
   EvoPart *inline2ptr = nullptr;
   EvoPart *inline2arrow = nullptr; //->
   int added = -1;           // absent on file: keeps its default
   int renamed_new = -1;     // the file has renamed_old; no rule here
   int renamed_old = -1;     // still present under the old name: copied
   ClassDef(Evo, 2)
};

#ifdef __ROOTCLING__
#pragma link C++ class EvoPart+;
#pragma link C++ class EvoBase+;
#pragma link C++ class Evo+;
#endif

void evolution_stage_b(const char *fname)
{
   TFile f(fname);
   auto *e = f.Get<Evo>("evo");
   if (!e) {
      printf("RESULT none\n");
      return;
   }
   printf("RESULT base_val=%d i2f=%g d2i=%d s2l=%lld l2s=%d arr=%g,%g,%g b2i=%d", e->base_val, e->i2f, e->d2i,
          (long long)e->s2l, e->l2s, e->arr[0], e->arr[1], e->arr[2], e->b2i);
   printf(" vec2list=");
   for (int x : e->vec2list)
      printf("%d,", x);
   printf(" map2vecpair=");
   for (auto &p : e->map2vecpair)
      printf("%d:%g,", p.first, p.second);
   printf(" vd2vd32=");
   for (double x : e->vd2vd32)
      printf("%g,", x);
   printf(" inline2ptr=%s", e->inline2ptr ? Form("%d/%g", e->inline2ptr->id, e->inline2ptr->w) : "null");
   printf(" inline2arrow=%s", e->inline2arrow ? Form("%d/%g", e->inline2arrow->id, e->inline2arrow->w) : "null");
   printf(" added=%d renamed_new=%d renamed_old=%d\n", e->added, e->renamed_new, e->renamed_old);
}
