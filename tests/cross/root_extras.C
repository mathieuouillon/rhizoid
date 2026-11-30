// A tree with what ROOT keeps beside its branches: aliases, a friend and an
// index. Writes crates/rhizoid-io/tests/data/root_extras.root:
//
//   root -l -b -q 'tests/cross/root_extras.C("crates/rhizoid-io/tests/data/root_extras.root")'
void root_extras(const char *path = "root_extras.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);

   int run, event;
   float pt, weight;
   TTree calib("calib", "a friend");
   calib.Branch("weight", &weight, "weight/F");
   for (int i = 0; i < 12; ++i) {
      weight = 1.f + 0.25f * i;
      calib.Fill();
   }
   calib.Write();

   TTree t("events", "a tree with extras");
   t.Branch("run", &run, "run/I");
   t.Branch("event", &event, "event/I");
   t.Branch("pt", &pt, "pt/F");
   // Out of order, so that the index is not the entry number.
   for (int i = 0; i < 12; ++i) {
      run = 3 - i / 4;
      event = (i * 7) % 12;
      pt = 10.f + i;
      t.Fill();
   }
   t.SetAlias("pt2", "pt*pt");
   t.SetAlias("heavy", "pt>15");
   t.AddFriend("calib");
   t.AddFriend("other = calib");
   t.BuildIndex("run", "event");
   t.Write();
   f.Close();
}
