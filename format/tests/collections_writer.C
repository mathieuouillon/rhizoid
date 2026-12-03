// Member kinds and collection types not covered elsewhere (spec §6, §14), for verify_collections.py.
//    root -l -b -q 'format/tests/collections_writer.C+("format/tests/build/collections.root")'
#include <TFile.h>
#include <TObject.h>
#include <TString.h>
#include <TUUID.h>
#include <Rtypes.h>
#include <algorithm>
#include <array>
#include <bitset>
#include <cstdio>
#include <deque>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

enum class Small : short { kA = 1, kB = 2, kC = 300 };

struct Leaf {
   int a = 0;
   std::string s;
   Leaf() = default;
   Leaf(int x, const char *y) : a(x), s(y) {}
   ClassDefNV(Leaf, 1)
};

class CollEvent : public TObject {
public:
   std::vector<bool> vb;
   std::bitset<20> bits;
   std::set<int> si;
   std::multiset<std::string> ms;
   std::unordered_set<int> us;
   std::unordered_map<std::string, int> um;
   std::deque<Leaf> dq;
   std::vector<std::vector<Leaf>> vvl;
   std::map<int, std::vector<Leaf>> mvl;
   std::array<int, 3> arr3{{0, 0, 0}};
   Small sm = Small::kA;
   std::unique_ptr<Leaf> up;
   Leaf *ptr = nullptr;
   Leaf *inl = new Leaf(); //->
   Leaf larr[2];
   TString tsa[3];
   Double32_t d32a[2]; //[0,1,10]
   Long64_t l64 = 0;
   TUUID uuid;
   CollEvent() { d32a[0] = d32a[1] = 0; }
   ~CollEvent() override { delete ptr; delete inl; }
   ClassDefOverride(CollEvent, 1)
};

void collections_writer(const char *fname)
{
   TFile f(fname, "RECREATE");
   CollEvent ev;
   ev.vb = {true, false, true, true};
   ev.bits.set(0);
   ev.bits.set(19);
   ev.si = {5, 1, 3};
   ev.ms = {"b", "a", "b"};
   ev.us = {10, 20};
   ev.um = {{"x", 1}, {"y", 2}};
   ev.dq = {Leaf(1, "d1"), Leaf(2, "d2")};
   ev.vvl = {{Leaf(3, "v3")}, {}, {Leaf(4, "v4"), Leaf(5, "v5")}};
   ev.mvl[7] = {Leaf(6, "m6")};
   ev.arr3 = {{7, 8, 9}};
   ev.sm = Small::kC;
   ev.up = std::make_unique<Leaf>(10, "up");
   ev.ptr = new Leaf(11, "ptr");
   ev.inl->a = 12;
   ev.inl->s = "inl";
   ev.larr[0] = Leaf(13, "l0");
   ev.larr[1] = Leaf(14, "l1");
   ev.tsa[0] = "t0";
   ev.tsa[2] = "t2";
   ev.d32a[0] = 0.25;
   ev.d32a[1] = 0.75;
   ev.l64 = -1234567890123LL;
   ev.uuid = TUUID("01234567-89ab-cdef-0123-456789abcdef");
   ev.Write("event");
}

void collections_check(const char *fname)
{
   TFile f(fname);
   auto *ev = f.Get<CollEvent>("event");
   if (!ev) {
      printf("DIGEST missing\n");
      return;
   }
   printf("DIGEST vb=");
   for (bool b : ev->vb)
      printf("%d", b);
   printf(" bits=%s si=", ev->bits.to_string().c_str());
   for (int x : ev->si)
      printf("%d,", x);
   printf(" ms=");
   for (auto &x : ev->ms)
      printf("%s,", x.c_str());
   std::vector<int> us(ev->us.begin(), ev->us.end());
   std::sort(us.begin(), us.end());
   printf(" us=");
   for (int x : us)
      printf("%d,", x);
   std::map<std::string, int> um(ev->um.begin(), ev->um.end());
   printf(" um=");
   for (auto &[k, v] : um)
      printf("%s:%d,", k.c_str(), v);
   printf(" dq=");
   for (auto &l : ev->dq)
      printf("%d%s,", l.a, l.s.c_str());
   printf(" vvl=");
   for (auto &v : ev->vvl) {
      printf("[");
      for (auto &l : v)
         printf("%d%s,", l.a, l.s.c_str());
      printf("]");
   }
   printf(" mvl=");
   for (auto &[k, v] : ev->mvl) {
      printf("%d:[", k);
      for (auto &l : v)
         printf("%d%s,", l.a, l.s.c_str());
      printf("]");
   }
   printf(" arr3=%d,%d,%d sm=%d up=%s ptr=%s inl=%d%s larr=%d%s,%d%s tsa=%s,%s,%s d32a=%g,%g l64=%lld uuid=%s\n",
          ev->arr3[0], ev->arr3[1], ev->arr3[2], (int)ev->sm, ev->up ? (std::to_string(ev->up->a) + ev->up->s).c_str() : "null",
          ev->ptr ? (std::to_string(ev->ptr->a) + ev->ptr->s).c_str() : "null", ev->inl->a, ev->inl->s.c_str(),
          ev->larr[0].a, ev->larr[0].s.c_str(), ev->larr[1].a, ev->larr[1].s.c_str(), ev->tsa[0].Data(),
          ev->tsa[1].Data(), ev->tsa[2].Data(), ev->d32a[0], ev->d32a[1], ev->l64, ev->uuid.AsString());
}
