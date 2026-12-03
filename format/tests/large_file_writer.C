// A real file larger than 2 GB for verify_large_file.py (spec §2.1, §2.2, §10): an uncompressed TTree of
// ~2.2 GB, then a TObjString and a TH1F written after it, so their keys lie beyond 2 000 000 000.
//    root -l -b -q 'format/tests/large_file_writer.C+("big.root")'
#include <TFile.h>
#include <TH1F.h>
#include <TObjString.h>
#include <TTree.h>
#include <cstdio>

void large_file_writer(const char *fname)
{
   TFile f(fname, "RECREATE", "large file", 0); // no compression: the size is the data size
   TTree t("big", "2.2 GB of floats");
   Int_t id = 0;
   Float_t v[1000];
   t.Branch("id", &id, "id/I");
   t.Branch("v", v, "v[1000]/F");
   const Long64_t n = 550000; // 550000 x 4004 bytes = 2.2 GB
   for (Long64_t e = 0; e < n; ++e) {
      id = (Int_t)e;
      for (int k = 0; k < 1000; ++k)
         v[k] = 0.5f * k + (float)(e % 1000);
      t.Fill();
   }
   t.Write();
   TObjString s("written after 2 GB");
   s.Write("late_string");
   TH1F h("late_hist", "after 2 GB", 10, 0, 10);
   for (int i = 0; i < 10; ++i)
      h.SetBinContent(i + 1, i * i);
   h.Write();
   printf("END %lld\n", f.GetEND());
   f.Close();
}
