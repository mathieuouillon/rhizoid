// Writes, with ROOT itself, branches of a class with a hand-written
// streamer (`Hand`, `#pragma link C++ class Hand-;`), which rhizoid cannot
// read: `hand` (an object, split 0) and `hands` (`std::vector<Hand>`, split
// 99, which ROOT keeps unsplit), in tree `none` (no entries), which has
// nothing to decode, and in tree `some` (3 entries). The fixture of the
// `root_empty.root` cases of tests/cases/empty.toml.
//
//   root -b -q -l 'tests/cross/root_empty.C+("crates/rhizoid-io/tests/data/root_empty.root")'

#include <TBuffer.h>
#include <TFile.h>
#include <TTree.h>

#include <vector>

class Hand {
public:
   Int_t fN = 0;
   std::vector<Float_t> fV;
   virtual ~Hand() = default;
   ClassDef(Hand, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class Hand-;
#pragma link C++ class std::vector<Hand>+;
#endif

void Hand::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      b >> fN;
      fV.resize(fN);
      for (auto &x : fV)
         b >> x;
   } else {
      b << fN;
      for (auto x : fV)
         b << x;
   }
}

void root_empty(const char *path)
{
   TFile f(path, "RECREATE", "", 101);
   for (const char *name : {"none", "some"}) {
      auto *hand = new Hand;
      auto *hands = new std::vector<Hand>;
      TTree *t = new TTree(name, name);
      t->Branch("hand", &hand, 32000, 0);
      t->Branch("hands", &hands, 32000, 99);
      const int n = name[0] == 's' ? 3 : 0;
      for (int i = 0; i < n; ++i) {
         hand->fN = i;
         hand->fV.assign(i, i * 0.5f);
         hands->assign(i, *hand);
         t->Fill();
      }
      t->Write();
   }
   f.Close();
}
