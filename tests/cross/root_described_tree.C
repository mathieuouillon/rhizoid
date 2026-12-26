// Writes, with ROOT itself, a tree `events` with all that ROOT keeps beside
// its branches: a title, a weight, aliases, a friend, an index, user
// information, a table of references (`TTree::BranchRef`) and settings of
// its own. Three entries: `run`, `n`, `x[n]` and `label`. The fixture of
// `extended_trees_keep_what_describes_them` in `tests/update.rs`. And, in a
// file of its own, a tree `mapped` of a branch `x`, with a `TMap` in its
// user information, which rhizoid does not write.
//
//   root -l -b -q 'tests/cross/root_described_tree.C("crates/rhizoid-io/tests/data/root_described_tree.root", "crates/rhizoid-io/tests/data/root_mapped_tree.root")'
void root_described_tree(const char *path = "root_described_tree.root",
                         const char *mapped_path = "root_mapped_tree.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   TTree calib("calib", "a friend");
   float gain;
   calib.Branch("gain", &gain, "gain/F");
   for (int e = 0; e < 5; ++e) {
      gain = 1.f + e;
      calib.Fill();
   }
   calib.Write();

   TTree t("events", "a described tree");
   int run, n;
   float x[4];
   char label[16];
   t.Branch("run", &run, "run/I", 16000);
   t.Branch("n", &n, "n/I");
   t.Branch("x", x, "x[n]/F");
   t.Branch("label", label, "label/C");
   t.BranchRef();
   for (int e = 0; e < 3; ++e) {
      run = 10 - e;
      n = e;
      for (int k = 0; k < n; ++k)
         x[k] = e + 0.5f * k;
      snprintf(label, sizeof label, "%s", e == 1 ? "longest" : "abc");
      t.Fill();
   }
   t.SetWeight(2.5);
   t.SetAlias("twice", "2*run");
   t.AddFriend("calib");
   t.BuildIndex("run");
   t.GetUserInfo()->Add(new TNamed("note", "kept by hand"));
   t.GetUserInfo()->Add(new TParameter<double>("lumi", 41.5));
   t.SetMarkerColor(5);
   t.SetEstimate(1234);
   t.SetMaxEntryLoop(99);
   t.GetBranch("run")->SetFillColor(7);
   t.Write();
   f.Close();

   TFile g(mapped_path, "RECREATE");
   g.SetBit(TFile::kReproducible);
   TTree mapped("mapped", "");
   int x1 = 1;
   mapped.Branch("x", &x1, "x/I");
   mapped.Fill();
   auto map = new TMap;
   map->Add(new TObjString("key"), new TObjString("value"));
   mapped.GetUserInfo()->Add(map);
   mapped.Write();
   g.Close();
}
