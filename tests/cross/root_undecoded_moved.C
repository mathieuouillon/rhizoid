// Writes, with ROOT itself, objects that hold objects of classes whose
// streamers the file does not describe: the fixture `root_undecoded_moved.root`
// of `tests/undecoded_moved.rs`. `look` prints what ROOT reads back, as the
// tests do with decoders of these classes.
//
// - `MvPlain`: a number. `MvPair`: two pointers. `MvNumbers`: doubles.
//   `MvTable`: integers.
// - `MvBare`: a number and two pointers, without a header of its own.
// - `MvBox`, described: an `MvPair` as a member, behind a pointer, in a vector
//   and in an array. `MvHeld`, described: a vector of `MvBare`, a loop of them
//   and a vector of pointers to vectors of them. `MvOwner`, described: a
//   pointer to an `MvPair` that points back to it, and a string.
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_undecoded_moved.C+("root_undecoded_moved.root")'

#include <TBranch.h>
#include <TArrayC.h>
#include <TBuffer.h>
#include <TClass.h>
#include <TFile.h>
#include <TH1.h>
#include <TList.h>
#include <TNamed.h>
#include <TObjString.h>
#include <TStreamerInfo.h>
#include <TTree.h>

#include <cstring>
#include <vector>

class MvPlain : public TObject {
public:
   Int_t fA = 0;
   ClassDef(MvPlain, 1)
};

void MvPlain::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      b >> fA;
      b.CheckByteCount(start, count, MvPlain::IsA());
   } else {
      UInt_t count = b.WriteVersion(MvPlain::IsA(), kTRUE);
      b << fA;
      b.SetByteCount(count, kTRUE);
   }
}

class MvPair : public TObject {
public:
   TObject *fFirst = nullptr, *fSecond = nullptr;
   MvPair() {}
   MvPair(TObject *a, TObject *b) : fFirst(a), fSecond(b) {}
   ClassDef(MvPair, 1)
};

void MvPair::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      b.ReadVersion(&start, &count);
      b >> fFirst >> fSecond;
      b.CheckByteCount(start, count, MvPair::IsA());
   } else {
      UInt_t count = b.WriteVersion(MvPair::IsA(), kTRUE);
      b << fFirst << fSecond;
      b.SetByteCount(count, kTRUE);
   }
}

class MvNumbers : public TObject {
public:
   std::vector<Double_t> fV;
   ClassDef(MvNumbers, 1)
};

void MvNumbers::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      Int_t n;
      b.ReadVersion(&start, &count);
      b >> n;
      fV.resize(n);
      for (auto &v : fV)
         b >> v;
      b.CheckByteCount(start, count, MvNumbers::IsA());
   } else {
      UInt_t count = b.WriteVersion(MvNumbers::IsA(), kTRUE);
      b << Int_t(fV.size());
      for (auto v : fV)
         b << v;
      b.SetByteCount(count, kTRUE);
   }
}

class MvTable : public TObject {
public:
   std::vector<Int_t> fV;
   ClassDef(MvTable, 1)
};

void MvTable::Streamer(TBuffer &b)
{
   if (b.IsReading()) {
      UInt_t start, count;
      Int_t n;
      b.ReadVersion(&start, &count);
      b >> n;
      fV.resize(n);
      for (auto &v : fV)
         b >> v;
      b.CheckByteCount(start, count, MvTable::IsA());
   } else {
      UInt_t count = b.WriteVersion(MvTable::IsA(), kTRUE);
      b << Int_t(fV.size());
      for (auto v : fV)
         b << v;
      b.SetByteCount(count, kTRUE);
   }
}

class MvBare : public TObject {
public:
   Int_t fA = 0;
   TObject *fFirst = nullptr, *fSecond = nullptr;
   MvBare() {}
   MvBare(Int_t n, TObject *a, TObject *b) : fA(n), fFirst(a), fSecond(b) {}
   ClassDef(MvBare, 1)
};

void MvBare::Streamer(TBuffer &b)
{
   if (b.IsReading())
      b >> fA >> fFirst >> fSecond;
   else
      b << fA << fFirst << fSecond;
}

class MvHeld : public TNamed {
public:
   std::vector<MvBare> fMany;
   Int_t fN = 0;
   MvBare *fLoop = nullptr; //[fN]
   std::vector<std::vector<MvBare> *> fTo;
   ClassDef(MvHeld, 1)
};

class MvOwner : public TNamed {
public:
   MvPair *fPair = nullptr;
   TString fAfter;
   ClassDef(MvOwner, 1)
};

class MvBox : public TNamed {
public:
   MvPair fIn;
   MvPair *fTo = nullptr;
   std::vector<MvPair> fMany;
   MvPair fTwo[2];
   ClassDef(MvBox, 1)
};

#ifdef __ROOTCLING__
#pragma link C++ class MvPlain - ;
#pragma link C++ class MvPair - ;
#pragma link C++ class MvNumbers - ;
#pragma link C++ class MvTable - ;
#pragma link C++ class MvBare - ;
#pragma link C++ class std::vector<MvPair> + ;
#pragma link C++ class std::vector<MvBare> + ;
#pragma link C++ class std::vector<std::vector<MvBare> *> + ;
#pragma link C++ class MvBox + ;
#pragma link C++ class MvHeld + ;
#pragma link C++ class MvOwner + ;
#pragma link C++ function look;
#endif

static TObjString *S(const char *s) { return new TObjString(s); }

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

static void put(const char *name, std::vector<TObject *> items)
{
   TList l;
   for (auto i : items)
      l.Add(i);
   l.Write(name, TObject::kSingleKey);
   l.Clear("nodelete");
}

static void put_tree(const char *name, std::vector<TObject *> items)
{
   auto t = filled(name);
   for (auto i : items)
      t->GetUserInfo()->Add(i);
   t->Write();
   t->GetUserInfo()->Clear("nodelete");
}

static MvPlain *plain(int n)
{
   auto p = new MvPlain;
   p->fA = n;
   return p;
}

void root_undecoded_moved(const char *path)
{
   TFile f(path, "RECREATE");
   // Names nothing by its place.
   put("plain", {S("before"), plain(42)});
   put("alone", {new TNamed("before", ""), new MvPair(S("one"), nullptr)});
   // Its second string says the class its first one names.
   put("within", {new TNamed("before", ""), new MvPair(S("one"), S("two"))});
   // Its string says the class that an object before it names.
   put("tag", {S("before"), new MvPair(S("one"), nullptr)});
   // It points to an object before it.
   auto n = new TNamed("target", "");
   put("object", {n, new MvPair(n, n)});
   // The same among others as long: moved by one's length, another is there.
   std::vector<TObject *> many;
   for (int i = 0; i < 20; ++i)
      many.push_back(S(Form("s%03d", i)));
   many.push_back(new MvPair(many[10], many[11]));
   put("many", many);
   // `a` says a class that the pair before it names.
   auto b = S("b");
   put("grows", {new MvPair(S("one"), nullptr), S("a"), b, new MvPair(b, nullptr)});

   // The same pair twice, and a pair with a string that is after it too.
   auto p = new MvPair(S("one"), S("two"));
   put("twice", {p, new TNamed("between", ""), p});
   auto o = S("one");
   put("inside", {new MvPair(o, nullptr), o});

   TH1F h("histogram", "short", 4, 0, 4);
   h.SetDirectory(nullptr);
   h.Fill(1);
   h.GetListOfFunctions()->Add(new MvPair(S("one"), S("two")));
   h.Write();

   MvBox box;
   box.SetName("box");
   box.fIn = MvPair(S("in"), S("in2"));
   box.fTo = new MvPair(S("to"), nullptr);
   box.fMany.emplace_back(S("many"), nullptr);
   box.fTwo[0] = MvPair(S("two0"), nullptr);
   box.fTwo[1] = MvPair(S("two1"), nullptr);
   box.Write("box");

   MvHeld held;
   held.SetName("held");
   held.fMany.emplace_back(1, S("m0"), S("m1"));
   held.fMany.emplace_back(2, S("m2"), nullptr);
   held.fN = 2;
   held.fLoop = new MvBare[2];
   held.fLoop[0] = MvBare(3, S("l0"), nullptr);
   held.fLoop[1] = MvBare(4, S("l1"), S("l2"));
   held.fTo.push_back(new std::vector<MvBare>{MvBare(5, S("t0"), S("t1"))});
   held.fTo.push_back(new std::vector<MvBare>{MvBare(6, S("t2"), nullptr)});
   held.Write("held");

   // Its integers are the places of all that is before them.
   auto table = new MvTable;
   for (int i = 0; i < 500; ++i)
      table->fV.push_back(i);
   put("table", {S("before"), table});
   // The second one says its class by its place, and has no byte count.
   put("bare", {new MvPair(new MvBare(1, nullptr, nullptr), new MvBare(2, nullptr, nullptr))});
   auto owner = new MvOwner;
   owner->SetName("owner");
   owner->fPair = new MvPair(owner, nullptr);
   owner->fAfter = "after";
   put("owner", {owner});
   // It points to itself.
   auto self = new MvPair;
   self->fFirst = self;
   put("self", {self});

   MvPair whole(S("one"), S("two"));
   whole.Write("whole");

   put_tree("t_plain", {S("before"), plain(42)});
   put_tree("t_alone", {new TNamed("before", ""), new MvPair(S("one"), nullptr)});
   put_tree("t_within", {new MvPair(S("one"), S("two"))});
   put_tree("t_tag", {S("before"), new MvPair(S("one"), nullptr)});
   auto m = new TNamed("target", "");
   put_tree("t_object", {m, new MvPair(m, m)});
   put_tree("t_many", many);
   // It points to a branch of its tree, and to the list it is in.
   auto t = filled("t_own");
   auto info = t->GetUserInfo();
   info->Add(new MvPair(t->GetBranch("x"), info));
   t->Write();
   info->Clear("nodelete");

   // One box an entry, whole.
   TTree rows("rows", "");
   auto one = new MvBox;
   rows.Branch("box", &one, 32000, 0);
   for (int e = 0; e < 3; ++e) {
      one = new MvBox;
      one->SetName(Form("row%d", e));
      one->fIn = MvPair(S(Form("in%d", e)), S("in"));
      one->fTo = new MvPair(S("to"), S("to2"));
      one->fTwo[0] = MvPair(S("two0"), nullptr);
      one->fTwo[1] = MvPair(one->fTo, nullptr);
      rows.Fill();
   }
   rows.Write();
   // The branch has the classes of the members of a box described too, though
   // their streamers are not what ROOT would make of them.
   for (auto c : {MvPair::Class(), MvBare::Class()})
      f.GetClassIndex()->fArray[c->GetStreamerInfo()->GetNumber()] = 0;
}

static void say(TObject *o, TList *l)
{
   if (!o)
      printf(" null");
   else
      printf(" %s:%s%s", o->ClassName(), o->GetName(), l && l->IndexOf(o) >= 0 ? Form("(#%d)", l->IndexOf(o)) : "");
}

template <class T>
static void values(const char *what, const std::vector<T> &v)
{
   ULong64_t all = 0;
   for (Double_t x : v) {
      ULong64_t bits;
      memcpy(&bits, &x, sizeof bits);
      all = all * 31 + bits;
   }
   printf(" %s %zu %llu", what, v.size(), all);
}

static void item(TObject *o, TList *l)
{
   printf("SAYS");
   if (auto p = dynamic_cast<MvPair *>(o)) {
      printf(" pair");
      say(p->fFirst, l);
      say(p->fSecond, l);
   } else if (auto e = dynamic_cast<MvBare *>(o)) {
      printf(" bare %d", e->fA);
      say(e->fFirst, l);
      say(e->fSecond, l);
   } else if (auto a = dynamic_cast<MvPlain *>(o)) {
      printf(" plain %d", a->fA);
   } else if (auto d = dynamic_cast<MvNumbers *>(o)) {
      values("numbers", d->fV);
   } else if (auto i = dynamic_cast<MvTable *>(o)) {
      values("table", i->fV);
   } else {
      say(o, nullptr);
   }
   if (auto w = dynamic_cast<MvOwner *>(o)) {
      printf(" %s", w->fAfter.Data());
      say(w->fPair ? w->fPair->fFirst : nullptr, l);
   }
   printf("\n");
}

/// Prints what is undecoded in the object `key` of the file, or in its list.
void look(const char *path, const char *key)
{
   TFile f(path);
   auto o = f.Get(key);
   printf("\nLOOK\n");
   if (!o)
      printf("SAYS nothing read\n");
   TList *l = dynamic_cast<TList *>(o);
   if (auto t = dynamic_cast<TTree *>(o)) {
      l = t->GetUserInfo();
      Int_t x = 0;
      Long64_t good = 0;
      t->SetBranchStatus("*", 0);
      t->SetBranchStatus("x", 1);
      t->SetBranchAddress("x", &x);
      for (Long64_t e = 0; e < 300; ++e) {
         t->GetEntry(e);
         good += x == 7 * e;
      }
      printf("SAYS rows %lld\n", good);
   }
   if (auto h = dynamic_cast<TH1 *>(o))
      l = h->GetListOfFunctions();
   if (auto b = dynamic_cast<MvBox *>(o)) {
      item(&b->fIn, nullptr);
      item(b->fTo, nullptr);
      for (auto &p : b->fMany)
         item(&p, nullptr);
      item(&b->fTwo[0], nullptr);
      item(&b->fTwo[1], nullptr);
   } else if (auto h = dynamic_cast<MvHeld *>(o)) {
      for (auto &p : h->fMany)
         item(&p, nullptr);
      for (int i = 0; i < h->fN; ++i)
         item(&h->fLoop[i], nullptr);
      for (auto v : h->fTo)
         for (auto &p : *v)
            item(&p, nullptr);
   } else if (l) {
      for (int i = 0; i < l->GetSize(); ++i)
         item(l->At(i), l);
   } else if (o) {
      item(o, nullptr);
   }
   fflush(stdout);
}
