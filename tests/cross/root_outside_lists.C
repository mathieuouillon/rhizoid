// Leaf lists counted by leaves of other leaf lists. Writes
// crates/rhizoid-io/tests/data/root_outside_lists.root:
//
//   root -l -b -q 'tests/cross/root_outside_lists.C("crates/rhizoid-io/tests/data/root_outside_lists.root")'
//
// `m` and `j` are leaves of a list whose own array is counted from
// outside, which rhizoid takes no counts from: arrays of one such counter
// are worked out from each entry's length (`hit`); of two, they cannot be
// (`hit2`). A counter that is a leaf of a list of its own reads with that
// list (`hit3`), alone or after other leaves (`hit4`).
void root_outside_lists(const char *path = "root_outside_lists.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   const int most = 4;
   int k;
   struct {
      int m, j;
      float w[most];
   } other;
   struct {
      int id;
      float x[most];
      float y[most];
   } one;
   struct {
      float x[most];
      float y[most];
   } two;
   struct {
      int a, c;
   } pair;
   float v[most];
   struct {
      int id;
      float z[most];
   } four;
   // ROOT places each leaf after a counted array by the counter's value
   // when the branch is made: set, so that the file is the same each time.
   k = other.m = other.j = pair.c = most;
   TTree t("t", "counted by leaves of lists");
   t.Branch("k", &k, "k/I");
   static_cast<TLeafI *>(t.GetLeaf("k"))->SetMaximum(most);
   t.Branch("other", &other, "m/I:j/I:w[k]/F");
   static_cast<TLeafI *>(t.GetLeaf("other", "m"))->SetMaximum(most);
   static_cast<TLeafI *>(t.GetLeaf("other", "j"))->SetMaximum(most);
   t.Branch("hit", &one, "id/I:x[m]/F:y[m]/F");
   t.Branch("hit2", &two, "x[m]/F:y[j]/F");
   t.Branch("pair", &pair, "a/I:c/I");
   static_cast<TLeafI *>(t.GetLeaf("pair", "c"))->SetMaximum(most);
   t.Branch("hit3", v, "v[c]/F");
   t.Branch("hit4", &four, "id/I:z[c]/F");
   for (int i = 0; i < 5; ++i) {
      k = i % 3;
      other.m = i % (most + 1);
      other.j = (i + 1) % (most + 1);
      one.id = four.id = i;
      pair.a = 10 * i;
      pair.c = (i + 2) % (most + 1);
      for (int q = 0; q < most; ++q)
         other.w[q] = one.x[q] = one.y[q] = two.x[q] = two.y[q] = v[q] = four.z[q] =
            i + 0.5f * q;
      t.Fill();
   }
   t.Write();
   f.Close();
}
