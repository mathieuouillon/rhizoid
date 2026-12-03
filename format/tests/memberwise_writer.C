// Writes objects whose STL members are stored member-wise (spec §6.5 / §14), for verify_memberwise.py.
//    root -l -b -q 'format/tests/memberwise_writer.C+("format/tests/build/memberwise.root")'
// Also usable to read a file back and print a digest: memberwise_check(path).
#include <TFile.h>
#include <TObject.h>
#include <Rtypes.h>
#include <cstdio>
#include <list>
#include <map>
#include <string>
#include <utility>
#include <vector>

struct HitBase {
   short layer = 0;
   virtual ~HitBase() = default;
   ClassDef(HitBase, 1)
};

struct Hit : public HitBase {
   int id = 0;
   float energy = 0.f;
   Double32_t charge = 0; //[0,10,8]
   std::vector<double> samples;
   std::string label;
   ClassDef(Hit, 3)
};

class MwEvent : public TObject {
public:
   std::vector<Hit> hits;
   std::vector<Hit> empty;
   std::map<int, Hit> byId;
   std::vector<std::pair<int, std::string>> tags;
   std::list<Hit> hitList;
   std::vector<Hit> pair2[2];
   ClassDef(MwEvent, 1)
};

namespace {
Hit makeHit(int i)
{
   Hit h;
   h.layer = short(10 + i);
   h.id = 100 + i;
   h.energy = 1.5f * i;
   h.charge = 0.5 * i;
   h.samples.assign(i, 0.25 * i);
   h.label = "hit" + std::to_string(i);
   return h;
}
} // namespace

void memberwise_writer(const char *fname)
{
   TFile f(fname, "RECREATE");
   MwEvent ev;
   for (int i = 0; i < 3; ++i)
      ev.hits.push_back(makeHit(i));
   ev.byId[7] = makeHit(7);
   ev.byId[2] = makeHit(2);
   ev.tags = {{1, "one"}, {2, "two"}};
   ev.hitList.push_back(makeHit(4));
   ev.pair2[0].push_back(makeHit(5));
   ev.pair2[1].push_back(makeHit(6));
   ev.pair2[1].push_back(makeHit(8));
   ev.Write("event");
}

// Digest used by the test to compare ROOT's view with the codec's.
void memberwise_check(const char *fname, const char *name = "event")
{
   TFile f(fname);
   auto *ev = f.Get<MwEvent>(name);
   if (!ev) {
      printf("DIGEST missing\n");
      return;
   }
   printf("DIGEST hits=%zu", ev->hits.size());
   for (auto &h : ev->hits)
      printf(" [%d %d %g %g %zu %s]", h.layer, h.id, h.energy, h.charge, h.samples.size(), h.label.c_str());
   printf(" empty=%zu byId=%zu", ev->empty.size(), ev->byId.size());
   for (auto &[k, h] : ev->byId)
      printf(" {%d:%d %s}", k, h.id, h.label.c_str());
   printf(" tags=%zu", ev->tags.size());
   for (auto &[k, s] : ev->tags)
      printf(" (%d %s)", k, s.c_str());
   printf(" list=%zu", ev->hitList.size());
   for (auto &h : ev->hitList)
      printf(" <%d>", h.id);
   printf(" arr=%zu/%zu", ev->pair2[0].size(), ev->pair2[1].size());
   for (auto &v : ev->pair2)
      for (auto &h : v)
         printf(" #%d", h.id);
   printf("\n");
}
