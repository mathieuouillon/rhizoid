// Writes, with ROOT itself, references whose objects are in friend trees.
// Tree `t` of `<path>` has a TBranchRef and two friends, which have one
// each: `same`, in the same file, and `hits` (aliased `h`), in
// `<path>_friend.root`, named relative to `<path>`'s directory. At entry e:
// `hits` holds `hits`, a split TClonesArray of the TNamed "hit e:k" for k
// up to e; `same` holds `same`, an unsplit TNamed "same e"; `t` holds
// `own`, an unsplit TNamed "own e", the TRefs `to_hit` (to the last hit),
// `to_same` and `to_own`, and the TRefArray `all` (the hits of even k,
// `same` and `own`). The fixture of `references_*_friend*` in
// `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_friend_references.C("crates/rhizoid-io/tests/data/root_friend_references.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TNamed.h>
#include <TRef.h>
#include <TRefArray.h>
#include <TString.h>
#include <TSystem.h>
#include <TTree.h>

void root_friend_references(const char *path)
{
   // From the file's own directory, which the friend's file is named in.
   TString cwd = gSystem->WorkingDirectory();
   TString name = gSystem->BaseName(path);
   TString other = name;
   other.ReplaceAll(".root", "_friend.root");
   gSystem->ChangeDirectory(gSystem->GetDirName(path));
   TFile f(name, "RECREATE", "", 0);
   TFile g(other, "RECREATE", "", 0);

   g.cd();
   TTree hits("hits", "the hits");
   TClonesArray array("TNamed");
   hits.Branch("hits", &array);
   hits.BranchRef();

   f.cd();
   TTree same("same", "in the same file");
   TNamed *in_same = 0;
   same.Branch("same", &in_same, 32000, 0);
   same.BranchRef();

   TTree t("t", "references to objects of its friends");
   TNamed *own = 0;
   TRef to_hit, to_same, to_own;
   TRefArray all;
   t.Branch("own", &own, 32000, 0);
   t.Branch("to_hit", "TRef", &to_hit);
   t.Branch("to_same", "TRef", &to_same);
   t.Branch("to_own", "TRef", &to_own);
   t.Branch("all", "TRefArray", &all);
   t.BranchRef();

   for (int e = 0; e < 3; ++e) {
      array.Clear();
      all.Clear();
      for (int k = 0; k <= e; ++k) {
         TNamed *h = new (array[k]) TNamed(Form("hit %d:%d", e, k), "");
         if (k % 2 == 0)
            all.Add(h);
         to_hit = h;
      }
      in_same = new TNamed(Form("same %d", e), "");
      own = new TNamed(Form("own %d", e), "");
      to_same = in_same;
      to_own = own;
      all.Add(in_same);
      all.Add(own);
      hits.Fill();
      same.Fill();
      t.Fill();
   }
   t.AddFriend(&hits, "h");
   t.AddFriend(&same);
   g.cd();
   hits.Write();
   f.cd();
   same.Write();
   t.Write();
   gSystem->ChangeDirectory(cwd);
}
