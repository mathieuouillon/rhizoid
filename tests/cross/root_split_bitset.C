// Writes, with ROOT itself, a split collection whose items have a
// `std::bitset` member named `fBits`, as their `TObject`'s: two branches
// `hits.fBits`, the second the member's. The fixture of
// `members_named_as_their_objects_bits_read` in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_split_bitset.C+("crates/rhizoid-io/tests/data/root_split_bitset.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TObject.h>
#include <TTree.h>

#include <bitset>

class BitsHit : public TObject {
public:
   Float_t fE = 0;
   std::bitset<16> fBits;
   Int_t fId = 0;
   ClassDef(BitsHit, 1)
};

void root_split_bitset(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   TTree t("t", "");
   TClonesArray hits("BitsHit");
   t.Branch("hits", &hits, 32000, 99);
   // Entry e has e hits; hit k has energy 10 e + k, id k, and bit k set.
   for (int e = 0; e < 4; ++e) {
      hits.Clear();
      for (int k = 0; k < e; ++k) {
         auto *h = new (hits[k]) BitsHit;
         h->fE = 10 * e + k;
         h->fId = k;
         h->fBits.set(k);
      }
      t.Fill();
   }
   t.Write();
}
