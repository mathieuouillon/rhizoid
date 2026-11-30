// A leaf list whose arrays are counted by a leaf of another branch.
// Writes crates/rhizoid-io/tests/data/root_outside_count.root:
//
//   root -l -b -q 'tests/cross/root_outside_count.C("crates/rhizoid-io/tests/data/root_outside_count.root")'
//
// ROOT fills the leaves of a list from one buffer, and takes an array of
// variable length to be one value long when it places the next leaf: `y`
// is filled from one float after the start of `x`. What matters here is
// what is stored: `id`, then `n` floats, then `n` floats.
void root_outside_count(const char *path = "root_outside_count.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   const int most = 4;
   int n;
   struct {
      int id;
      float x[most];
      float y[most];
   } hit;
   TTree t("t", "counted from outside");
   t.Branch("n", &n, "n/I");
   // The counter's range, which ROOT checks the arrays against.
   static_cast<TLeafI *>(t.GetLeaf("n"))->SetMaximum(most);
   t.Branch("hit", &hit, "id/I:x[n]/F:y[n]/F");
   for (int i = 0; i < 9; ++i) {
      n = i % (most + 1);
      hit.id = 100 + i;
      for (int k = 0; k < most; ++k) {
         hit.x[k] = i + 0.25f * k;
         hit.y[k] = -i - 0.5f * k;
      }
      t.Fill();
   }
   t.Write();
   f.Close();
}
