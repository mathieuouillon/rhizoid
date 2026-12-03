// Writes, with ROOT itself, fixed arrays of collections of classes in an
// object, which ROOT streams member by member: one header and one version
// of the items' class for the whole array, then each collection's size and
// members. The fixture of `tests/member_wise_arrays.rs`, which checks
// every value.
//
//   root -l -b -q 'tests/cross/root_member_wise_arrays.C+("crates/rhizoid-io/tests/data/root_member_wise_arrays.root")'
#include <TFile.h>
#include <TObject.h>

#include <string>
#include <vector>

struct ArrHit {
   int id = 0;
   float e = 0;
   std::string label;
   ClassDef(ArrHit, 3)
};

class ArrEvent : public TObject {
public:
   std::vector<ArrHit> hits[3];
   std::vector<ArrHit> one;
   ClassDef(ArrEvent, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class ArrHit+;
#pragma link C++ class ArrEvent+;
#pragma link C++ class std::vector<ArrHit>+;
#endif

// hits[k] holds k hits: hit j of hits[k] has id 10k + j, e = k + j / 4,
// label "k.j"; `one` holds one hit of id 99.
void root_member_wise_arrays(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   ArrEvent ev;
   for (int k = 0; k < 3; ++k)
      for (int j = 0; j < k; ++j) {
         ArrHit h;
         h.id = 10 * k + j;
         h.e = k + j / 4.f;
         h.label = std::to_string(k) + "." + std::to_string(j);
         ev.hits[k].push_back(h);
      }
   ArrHit h;
   h.id = 99;
   h.e = 9.5f;
   h.label = "one";
   ev.one.push_back(h);
   f.WriteObject(&ev, "event");
}
