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
// - `holding`: a list (one key) of a tree and a `CoHolder`, not described
//   either, that holds another; `held`: the same, the `CoHolder` first.
// - `keeper`: a `CoKeeper`, not described either: a list of a TNamed `kept`
//   and a TRef to it, then a number for each of the two.
// - `pairs`: a tree with a `CoPair`, not described either, of two pointers to
//   TObjStrings in its user info, and a TObjString after it.
// - `known`: a tree with objects of ROOT's own classes in its user info.
// - `referring_alone`: a tree of a branch of TRefs.
// - `strings`: a tree with 60 TObjStrings in its user info, all as long, and a
//   `CoPair` of two pointers to the 51st.
// - `table`: a tree with a `CoTable`, not described either, of the integers
//   0 to 499 in its user info.
// - `owner`: a tree with a `CoKeeper` in its user info whose list holds the
//   `CoKeeper` itself.
// - `no_references`: a tree of branches that could hold TRefs, and hold none:
//   a vector of them, one in a `CoRefs`, a null pointer, and a split vector of
//   `CoItem`.
//
// Run where it is to be, as the file holds its own name:
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_copied_objects.C+("root_copied_objects.root")'

#include <TBranch.h>
#include <TBuffer.h>
#include <TCutG.h>
#include <TF1.h>
#include <TFile.h>
#include <TGraph.h>
#include <TH1.h>
#include <TList.h>
#include <TMacro.h>
#include <TNamed.h>
#include <TObjString.h>
#include <TParameter.h>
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
   std::vector<Double32_t> fD;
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

class CoHolder : public TObject {
public:
   TTree *fTree = nullptr;
   ClassDef(CoHolder, 1)
};

void CoHolder::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      b >> fTree;
      b.CheckByteCount(start, count, CoHolder::IsA());
   } else {
      UInt_t count = b.WriteVersion(CoHolder::IsA(), kTRUE);
      b << fTree;
      b.SetByteCount(count, kTRUE);
   }
}

class CoKeeper : public TObject {
public:
   TList fList;
   ClassDef(CoKeeper, 1)
};

void CoKeeper::Streamer(TBuffer &b)
{
   Int_t n = 0;
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      fList.Streamer(b);
      for (Int_t i = 0; i < fList.GetSize(); ++i)
         b >> n;
      b.CheckByteCount(start, count, CoKeeper::IsA());
   } else {
      UInt_t count = b.WriteVersion(CoKeeper::IsA(), kTRUE);
      fList.Streamer(b);
      for (; n < fList.GetSize(); ++n)
         b << n;
      b.SetByteCount(count, kTRUE);
   }
}

class CoPair : public TObject {
public:
   TObjString *fFirst = nullptr, *fSecond = nullptr;
   ClassDef(CoPair, 1)
};

void CoPair::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      b >> fFirst >> fSecond;
      b.CheckByteCount(start, count, CoPair::IsA());
   } else {
      UInt_t count = b.WriteVersion(CoPair::IsA(), kTRUE);
      b << fFirst << fSecond;
      b.SetByteCount(count, kTRUE);
   }
}

class CoTable : public TObject {
public:
   std::vector<Int_t> fV;
   ClassDef(CoTable, 1)
};

void CoTable::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      Int_t n;
      b.ReadVersion(&start, &count);
      b >> n;
      fV.resize(n);
      for (auto &v : fV)
         b >> v;
      b.CheckByteCount(start, count, CoTable::IsA());
   } else {
      UInt_t count = b.WriteVersion(CoTable::IsA(), kTRUE);
      b << Int_t(fV.size());
      for (auto v : fV)
         b << v;
      b.SetByteCount(count, kTRUE);
   }
}

class CoRefs {
public:
   std::vector<TRef> fRefs;
   TRef *fNone = nullptr;
   virtual ~CoRefs() {}
   ClassDef(CoRefs, 1)
};

class CoItem {
public:
   TRef fRef;
   virtual ~CoItem() {}
   ClassDef(CoItem, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class CoHit + ;
#pragma link C++ class CoValues + ;
#pragma link C++ class CoHidden - ;
#pragma link C++ class CoHolder - ;
#pragma link C++ class CoKeeper - ;
#pragma link C++ class CoPair - ;
#pragma link C++ class CoTable - ;
#pragma link C++ class CoRefs + ;
#pragma link C++ class CoItem + ;
#pragma link C++ class std::vector<TRef> + ;
#pragma link C++ class std::vector<CoItem> + ;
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
      v->fD.assign(e, 0.25);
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

   auto beside = filled("beside");
   CoHolder holder;
   holder.fTree = filled("within");
   TList holding, held;
   holding.Add(beside);
   holding.Add(&holder);
   holding.Write("holding", TObject::kSingleKey);
   held.Add(&holder);
   held.Add(beside);
   held.Write("held", TObject::kSingleKey);

   CoKeeper keeper;
   TNamed kept("kept", "");
   TRef to_kept(&kept);
   keeper.fList.Add(&kept);
   keeper.fList.Add(&to_kept);
   keeper.Write("keeper");
   keeper.fList.Clear("nodelete");

   auto pairs = filled("pairs");
   auto pair = new CoPair;
   pair->fFirst = new TObjString("first");
   pair->fSecond = new TObjString("second");
   pairs->GetUserInfo()->Add(pair);
   pairs->GetUserInfo()->Add(new TObjString("third"));
   pairs->Write();

   auto known = filled("known");
   auto info = known->GetUserInfo();
   info->Add(new TNamed("a", "named"));
   info->Add(new TObjString("string"));
   info->Add(new TParameter<double>("parameter", 1.5));
   auto h = new TH1F("h", "", 10, 0, 10);
   h->SetDirectory(nullptr);
   auto function = new TF1("function", "gaus", 0, 10);
   function->SetParameters(1, 2, 3);
   h->GetListOfFunctions()->Add(function->Clone());
   info->Add(h);
   double xy[3] = {1, 2, 3};
   info->Add(new TGraph(3, xy, xy));
   info->Add(function);
   auto list = new TList;
   list->Add(new TNamed("inside", ""));
   info->Add(list);
   auto macro = new TMacro("macro");
   macro->AddLine("{ }");
   macro->AddLine("{ ; }");
   info->Add(macro);
   info->Add(new TCutG("cut", 3, xy, xy));
   known->Write();
   info->Clear("nodelete");

   auto alone = new TTree("referring_alone", "");
   alone->Branch("to_named", "TRef", &to_named);
   alone->Fill();
   alone->Write();

   auto strings = filled("strings");
   auto same = new CoPair;
   for (int i = 0; i < 60; ++i) {
      auto s = new TObjString(Form("s%03d__", i));
      strings->GetUserInfo()->Add(s);
      if (i == 50)
         same->fFirst = same->fSecond = s;
   }
   strings->GetUserInfo()->Add(same);
   strings->Write();

   auto table = filled("table");
   auto integers = new CoTable;
   for (int i = 0; i < 500; ++i)
      integers->fV.push_back(i);
   table->GetUserInfo()->Add(integers);
   table->Write();

   auto owner = filled("owner");
   CoKeeper itself;
   itself.fList.Add(&itself);
   owner->GetUserInfo()->Add(&itself);
   owner->Write();
   owner->GetUserInfo()->Clear("nodelete");
   itself.fList.Clear("nodelete");

   auto no_references = new TTree("no_references", "");
   std::vector<TRef> refs;
   CoRefs in_class;
   std::vector<CoItem> items;
   no_references->Branch("refs", &refs);
   no_references->Branch("in_class.", &in_class);
   no_references->Branch("items", &items);
   for (int e = 0; e < 3; ++e)
      no_references->Fill();
   no_references->Write();

   referring.Clear("nodelete");
   elsewhere.Clear("nodelete");
   holding.Clear("nodelete");
   held.Clear("nodelete");
   outer->GetUserInfo()->Clear("nodelete");
   gSystem->Unlink("beside.root");
}
