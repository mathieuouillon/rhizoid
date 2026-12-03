// Tree index, entry lists and a chain for verify_tree_extras.py (spec §7.6).
//    root -l -b -q 'format/tests/tree_extras_writer.C("out.root")'
#include <TChain.h>
#include <TEntryList.h>
#include <TFile.h>
#include <TTree.h>
#include <TTreeIndex.h>
#include <cstdio>

void tree_extras_writer(const char *fname)
{
   TFile f(fname, "RECREATE");
   TTree t("indexed", "tree with an index");
   Int_t run = 0, event = 0;
   t.Branch("run", &run, "run/I");
   t.Branch("event", &event, "event/I");
   for (int i = 0; i < 40; ++i) {
      run = 3 - i % 4;           // not sorted
      event = 1000 - 7 * i;
      t.Fill();
   }
   t.BuildIndex("run", "event");
   t.Write();
   // Entry lists: a sparse one (list blocks), a dense one (bit blocks), one spanning several blocks.
   TEntryList sparse("sparse", "few entries", &t);
   for (Long64_t e : {3, 17, 18, 39})
      sparse.Enter(e);
   sparse.Write();
   TEntryList dense("dense", "many entries", &t);
   for (Long64_t e = 0; e < 40; e += 2)
      dense.Enter(e);
   for (Long64_t e = 100; e < 5000; e += 3)
      dense.Enter(e);
   dense.Write();
   TEntryList multi("multi", "several blocks");
   multi.SetTree("indexed", fname);
   for (Long64_t e : {5, 64005, 128010, 200000})
      multi.Enter(e);
   multi.Write();
   TChain ch("indexed", "a chain");
   ch.Add(fname);
   ch.Add("other_file.root/indexed");
   ch.Write("chain");
   f.Close();
}

void tree_extras_dump(const char *fname)
{
   TFile f(fname);
   auto *t = f.Get<TTree>("indexed");
   for (int r = 0; r < 4; ++r)
      for (int e : {1000, 993, 986, 979, 300, 727})
         printf("INDEX %d %d %lld\n", r, e, t->GetEntryNumberWithIndex(r, e));
   for (const char *n : {"sparse", "dense", "multi"}) {
      auto *l = f.Get<TEntryList>(n);
      printf("LIST %s %lld", n, l->GetN());
      for (Long64_t i = 0; i < l->GetN(); ++i)
         printf(" %lld", l->GetEntry(i));
      printf("\n");
   }
   auto *ch = f.Get<TChain>("chain");
   printf("CHAIN %s %d", ch->GetName(), ch->GetListOfFiles()->GetEntries());
   for (auto *o : *ch->GetListOfFiles())
      printf(" %s|%s", o->GetName(), o->GetTitle());
   printf("\n");
}
