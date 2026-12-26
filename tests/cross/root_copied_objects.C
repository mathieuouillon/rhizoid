// Writes, with ROOT itself, trees and lists that name other things in their
// file: the fixture `root_copied_objects.root` of `tests/copied_objects.rs`.
//
// - `hits`: a tree of two entries whose branch `hit.` holds a `CoHit` (a
//   `TObject`), split; `to_hit` is a TRef to the first. ROOT writes the
//   number of the object's process in the branch of `fBits`.
// - `values`: a tree of a split `CoValues`: numbers and strings only.
// - `referring`: a list (one key) of a TNamed `named` and a tree `inner`
//   with a branch of TRefs to it.
// - `elsewhere`: a list (one key) of a tree with baskets in `beside.root`;
//   `outer`: a tree with that tree in its user info.
// - `noted`: a tree with a TNamed `note` in its user info; `to_note` and
//   `to_noted` are TRefs to the note and to the tree. Its branch says that
//   its baskets are in the file `<path>`, this one.
// - `hidden`: a tree with a `CoHidden` in its user info, whose streamer the
//   file does not describe; `config`: a `CoHidden` under a key.
//
// Run where it is to be, as the file holds its own name:
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_copied_objects.C+("root_copied_objects.root")'

#include <TBranch.h>
#include <TBuffer.h>
#include <TFile.h>
#include <TList.h>
#include <TNamed.h>
#include <TRef.h>
#include <TString.h>
#include <TSystem.h>
#include <TTree.h>

#include <string>
#include <vector>

class CoHit : public TObject {
public:
   Int_t fN = 0;
   ClassDef(CoHit, 1)
};

class CoValues {
public:
   Int_t fN = 0;
   std::vector<float> fV;
   std::string fS;
   TString fName;
   virtual ~CoValues() {}
   ClassDef(CoValues, 1)
};

class CoHidden : public TObject {
public:
   Int_t fA = 0;
   ClassDef(CoHidden, 1)
};

void CoHidden::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      b >> fA;
      b.CheckByteCount(start, count, CoHidden::IsA());
   } else {
      UInt_t count = b.WriteVersion(CoHidden::IsA(), kTRUE);
      b << fA;
      b.SetByteCount(count, kTRUE);
   }
}

#ifdef __ROOTCLING__
#pragma link C++ class CoHit + ;
#pragma link C++ class CoValues + ;
#pragma link C++ class CoHidden - ;
#endif

static TTree *filled(const char *name)
{
   auto t = new TTree(name, "");
   Int_t x;
   t->Branch("x", &x, "x/I", 1000);
   for (Int_t e = 0; e < 300; ++e) {
      x = 7 * e;
      t->Fill();
   }
   t->ResetBranchAddresses();
   return t;
}

void root_copied_objects(const char *path)
{
   TFile f(path, "RECREATE");

   TTree hits("hits", "");
   auto hit = new CoHit;
   hits.Branch("hit.", &hit, 32000, 99);
   auto first = hit;
   TRef to_hit(first);
   hits.Fill();
   hit = new CoHit;
   hit->fN = 1;
   hits.Fill();
   hits.Write();
   to_hit.Write("to_hit");

   TTree values("values", "");
   auto v = new CoValues;
   values.Branch("v", &v, 32000, 99);
   for (int e = 0; e < 3; ++e) {
      v->fN = e;
      v->fV.assign(e, 0.5f);
      v->fS = v->fName = Form("s%d", e);
      values.Fill();
   }
   values.Write();

   TNamed named("named", "");
   TRef to_named(&named);
   auto inner = new TTree("inner", "");
   inner->Branch("to_named", "TRef", &to_named);
   inner->Fill();
   inner->FlushBaskets();
   TList referring;
   referring.Add(&named);
   referring.Add(inner);
   referring.Write("referring", TObject::kSingleKey);

   auto away = new TTree("away", "");
   Int_t x = 0;
   away->Branch("x", &x, "x/I", 1000)->SetFile("beside.root");
   away->Fill();
   away->FlushBaskets();
   f.cd();
   TList elsewhere;
   elsewhere.Add(away);
   elsewhere.Write("elsewhere", TObject::kSingleKey);
   auto outer = filled("outer");
   outer->GetUserInfo()->Add(away);
   outer->Write();

   auto noted = filled("noted");
   auto note = new TNamed("note", "");
   noted->GetUserInfo()->Add(note);
   TRef to_note(note), to_noted(noted);
   noted->FlushBaskets();
   noted->GetBranch("x")->SetFile(path);
   noted->Write();
   to_note.Write("to_note");
   to_noted.Write("to_noted");

   auto hidden = filled("hidden");
   auto config = new CoHidden;
   config->fA = 42;
   hidden->GetUserInfo()->Add(config);
   hidden->Write();
   config->Write("config");

   referring.Clear("nodelete");
   elsewhere.Clear("nodelete");
   outer->GetUserInfo()->Clear("nodelete");
   gSystem->Unlink("beside.root");
}
