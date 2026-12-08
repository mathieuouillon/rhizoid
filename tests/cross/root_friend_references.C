// Writes, with ROOT itself, references whose objects are in friend trees.
// Tree `t` of `<path>` has a TBranchRef and four friends: `hits` (aliased
// `h`), in `<path>_friend.root`, named relative to `<path>`'s directory,
// whose first process ID is another process's, so that the objects of this
// session are ProcessID1 there and ProcessID0 in `<path>`; then, in the
// same file, `same`, `plain` (without a TBranchRef) and `short` (of 2
// entries). At entry e: `hits` holds `hits`, a split TClonesArray of the
// TNamed "hit e:k" for k up to e, and `extra`, an unsplit TNamed "extra e";
// `same` holds `same`, an unsplit TNamed "same e"; `plain` holds `x`, an
// int; `short` holds `short`, an unsplit TNamed "short e", in entries 0
// and 1; `t` holds `own`, an unsplit TNamed "own e", the TRefs `to_hit`
// (to the last hit), `to_extra`, `to_same`, `to_short` (none at entry 2)
// and `to_own`, and the TRefArray `all` (the hits of even k, `same` and
// `own`). The fixture of `references_*_friend*` in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_friend_references.C("crates/rhizoid-io/tests/data/root_friend_references.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TNamed.h>
#include <TProcessID.h>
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
   // Another process first: this session's is ProcessID1 in `g`.
   g.WriteProcessID(TProcessID::AddProcessID());

   g.cd();
   TTree hits("hits", "the hits");
   TClonesArray array("TNamed");
   TNamed *extra = 0;
   hits.Branch("hits", &array);
   hits.Branch("extra", &extra, 32000, 0);
   hits.BranchRef();

   f.cd();
   TTree same("same", "in the same file");
   TNamed *in_same = 0;
   same.Branch("same", &in_same, 32000, 0);
   same.BranchRef();

   TTree plain("plain", "no table of references");
   Int_t x = 0;
   plain.Branch("x", &x, "x/I");

   TTree shorter("short", "fewer entries");
   TNamed *in_short = 0;
   shorter.Branch("short", &in_short, 32000, 0);
   shorter.BranchRef();

   TTree t("t", "references to objects of its friends");
   TNamed *own = 0;
   TRef to_hit, to_extra, to_same, to_short, to_own;
   TRefArray all;
   t.Branch("own", &own, 32000, 0);
   t.Branch("to_hit", "TRef", &to_hit);
   t.Branch("to_extra", "TRef", &to_extra);
   t.Branch("to_same", "TRef", &to_same);
   t.Branch("to_short", "TRef", &to_short);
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
      extra = new TNamed(Form("extra %d", e), "");
      in_same = new TNamed(Form("same %d", e), "");
      own = new TNamed(Form("own %d", e), "");
      to_extra = extra;
      to_same = in_same;
      to_own = own;
      to_short = (TObject *)0;
      if (e < 2) {
         in_short = new TNamed(Form("short %d", e), "");
         to_short = in_short;
      }
      all.Add(in_same);
      all.Add(own);
      x = e;
      hits.Fill();
      same.Fill();
      plain.Fill();
      if (e < 2)
         shorter.Fill();
      t.Fill();
   }
   t.AddFriend(&hits, "h");
   t.AddFriend(&same);
   t.AddFriend(&plain);
   t.AddFriend(&shorter);
   g.cd();
   hits.Write();
   f.cd();
   same.Write();
   plain.Write();
   shorter.Write();
   t.Write();
   gSystem->ChangeDirectory(cwd);
}
