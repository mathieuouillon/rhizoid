// Writes, with ROOT itself, trees on shared baskets that are not plain
// `TTree`s under two keys. A fixture of `tests/remove.rs`.
//
// `n` and `n2` are one `TNtuple` (`x`, 7 e), under two names. `before` and
// `after` are one tree (`x`, 7 e): `after` was written once the branch was
// told that its baskets are in the file `<path>`, this one. The tree `l`
// (`x`, 7 e) is under its own key, in the list `list` (one key), and in the
// user's list of the tree `info` (`x`, 7 e).
//
// Run where it is to be, as the file holds its own name:
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_shared_trees.C("root_shared_trees.root")'

#include <TFile.h>
#include <TList.h>
#include <TNtuple.h>
#include <TTree.h>

static TTree *filled(TTree *t)
{
   Int_t x;
   t->Branch("x", &x, "x/I", 1000);
   for (Int_t e = 0; e < 1000; ++e) {
      x = 7 * e;
      t->Fill();
   }
   t->ResetBranchAddresses();
   return t;
}

void root_shared_trees(const char *path)
{
   TFile f(path, "RECREATE", "", 101);
   auto n = new TNtuple("n", "n", "x", 1000);
   for (Int_t e = 0; e < 1000; ++e)
      n->Fill(7 * e);
   n->Write();
   n->Write("n2");

   auto t = filled(new TTree("t", "t"));
   t->Write("before");
   t->GetBranch("x")->SetFile(path);
   t->Write("after");

   auto l = filled(new TTree("l", "l"));
   l->Write();
   TList list;
   list.Add(l);
   list.Write("list", TObject::kSingleKey);
   auto info = filled(new TTree("info", "info"));
   info->GetUserInfo()->Add(l);
   info->Write();
   info->GetUserInfo()->Remove(l);
   list.Clear("nodelete");
   f.Close();
}
