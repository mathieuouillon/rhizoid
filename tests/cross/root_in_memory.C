// Writes, with ROOT itself, a tree filled in memory (no directory) and then
// saved whole, as uproot-issue187's: every basket is in the tree object
// (`fBaskets`), with no position (`fBasketSeek` 0), `fWriteBasket` counting
// those filled. Tree `memory`: `x` (i), `y` (i / 2.), `v` (i % 4 floats),
// 1000 entries in baskets of 256 bytes. Its cases are in
// tests/cases/root_in_memory.toml, from ROOT's own reading below.
//
//   root -b -q -l 'tests/cross/root_in_memory.C("root_in_memory.root")'

#include <TFile.h>
#include <TTree.h>

#include <cstdio>
#include <vector>

void root_in_memory(const char *path)
{
   Int_t x;
   Double_t y;
   std::vector<float> v;
   TTree t("memory", "memory");
   t.SetDirectory(nullptr);
   t.Branch("x", &x, "x/I", 256);
   t.Branch("y", &y, "y/D", 256);
   t.Branch("v", &v, 256);
   for (x = 0; x < 1000; ++x) {
      y = x / 2.;
      v.assign(x % 4, x * 0.25f);
      t.Fill();
   }
   TFile f(path, "RECREATE", "", 101);
   f.cd();
   t.Write();
   f.Close();

   // ROOT's own reading: count and sum of each branch.
   TFile in(path);
   auto *r = in.Get<TTree>("memory");
   Int_t rx;
   Double_t ry;
   std::vector<float> *rv = nullptr;
   r->SetBranchAddress("x", &rx);
   r->SetBranchAddress("y", &ry);
   r->SetBranchAddress("v", &rv);
   double sx = 0, sy = 0, sv = 0;
   long nv = 0;
   for (Long64_t i = 0; i < r->GetEntries(); ++i) {
      r->GetEntry(i);
      sx += rx;
      sy += ry;
      for (float e : *rv)
         sv += e;
      nv += rv->size();
   }
   auto *b = r->GetBranch("x");
   std::printf("entries %lld; x: writebasket %d seek0 %lld kept %d\n", r->GetEntries(),
               b->GetWriteBasket(), b->GetBasketSeek(0), b->GetListOfBaskets()->GetEntries());
   std::printf("x %lld %.17g\ny %lld %.17g\nv %ld %.17g\n", r->GetEntries(), sx, r->GetEntries(), sy,
               nv, sv);
}
