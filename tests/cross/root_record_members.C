// Classes with std::atomic, std::bitset, std::unique_ptr and std::optional
// members, and collections, arrays, pairs, tuples and pointers of these and
// of std::variant, compiled with ROOT's dictionary (ACLiC): what ROOT writes for
// them in an RNTuple, and how it reads rhizoid's. The Rust twins are in
// crates/rhizoid-io/tests/record_members.rs.
//
//   root -b -q -l -e 'gSystem->SetBuildDir("/tmp/aclic", true)' \
//        -e '.L tests/cross/root_record_members.C+' \
//        -e 'members_write("root_record_members.root")'
//   ... -e 'members_dump("file.root")'
//
// members_write writes the RNTuple `t` of three entries (fields `counts`,
// `wires`, `owner`, `pointers`, `lists`, `arrays`, `nested`) and, as ROOT
// cannot hold a class with a std::optional member in an RNTuple, only the
// descriptions of `Maybe` and `Maybes`. Nor a map of std::unique_ptr: ROOT
// 6.42 aborts making its field.
//
// members_dump prints what ROOT reads: each class's description in the
// file (version, checksum, and whether it is the dictionary's), each
// field's type version and checksum, sub-fields too, then every entry.

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TArrayC.h>
#include <TClass.h>
#include <TFile.h>
#include <TList.h>
#include <TObject.h>
#include <TStreamerInfo.h>
#include <TSystem.h>

#include <atomic>
#include <bitset>
#include <cstdio>
#include <cstring>
#include <memory>
#include <optional>
#include <string>
#include <tuple>
#include <type_traits>
#include <utility>
#include <variant>
#include <vector>

// ROOT 6.34 has the RNTuple classes in ROOT::Experimental; later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#define ROOT_ID ROOT::Experimental::DescriptorId_t
#else
namespace RNT = ROOT;
#define ROOT_ID ROOT::DescriptorId_t
#endif

class Inner {
public:
   Float_t fX = 0;
   ClassDef(Inner, 3)
};

class Hit : public TObject {
public:
   Int_t fId = 0;
   ClassDefOverride(Hit, 1)
};

class Counts {
public:
   Counts() : fN(0), fOn(false) {}
   std::atomic<Int_t> fN;
   std::atomic<Bool_t> fOn;
   ClassDef(Counts, 2)
};

class Wires {
public:
   std::bitset<70> fWires;
   std::bitset<5> fFew;
   ClassDef(Wires, 3)
};

class Owner {
public:
   std::unique_ptr<Float_t> fTime;
   std::unique_ptr<Inner> fInner;
   Int_t fId = 0;
   ClassDef(Owner, 4)
};

// Pointers to a class deriving from TObject (kObjectP) and to a collection.
class Pointers {
public:
   std::unique_ptr<Hit> fHit;
   std::unique_ptr<std::vector<Int_t> > fIds;
   ClassDef(Pointers, 1)
};

class Maybe {
public:
   std::optional<Int_t> fMaybe;
   std::optional<std::pair<Int_t, Float_t> > fPair;
   ClassDef(Maybe, 2)
};

// Collections of std::unique_ptr (stored as collections of pointers) and
// of std::bitset.
class Lists {
public:
   std::vector<std::unique_ptr<Inner> > fInners;
   std::vector<std::unique_ptr<Float_t> > fTimes;
   std::vector<std::unique_ptr<Hit> > fHits;
   std::vector<std::bitset<4> > fMasks;
   std::vector<std::vector<std::unique_ptr<Float_t> > > fNested;
   ClassDef(Lists, 1)
};

class Arrays {
public:
   Arrays()
   {
      for (int k = 0; k < 3; ++k)
         fCounts[k] = 0;
   }
   std::atomic<Int_t> fCounts[3];
   std::bitset<5> fFlags[2];
   std::variant<Int_t, Float_t> fValues[2];
   ClassDef(Arrays, 2)
};

class Nested {
public:
   std::unique_ptr<std::unique_ptr<Inner> > fTwice;
   std::unique_ptr<std::atomic<Int_t> > fCount;
   std::unique_ptr<std::bitset<8> > fFlags;
   std::unique_ptr<std::variant<Int_t, Float_t> > fValue;
   std::variant<Int_t, Float_t> fPlain;
   std::pair<Int_t, std::unique_ptr<Inner> > fPair;
   std::tuple<Int_t, Float_t, std::unique_ptr<Float_t> > fTuple;
   std::unique_ptr<std::vector<std::unique_ptr<Inner> > > fList;
   ClassDef(Nested, 3)
};

class Maybes {
public:
   std::vector<std::optional<Int_t> > fList;
   std::optional<std::unique_ptr<Inner> > fOwned;
   std::optional<std::bitset<8> > fFlags;
   std::optional<Int_t> fArray[2];
   std::unique_ptr<std::optional<Int_t> > fPointer;
   std::optional<std::variant<Int_t, Float_t> > fValue;
   ClassDef(Maybes, 1)
};

// Each field under `id`, with its type version and checksum.
template <typename D>
static void fields(const D &desc, ROOT_ID id, const std::string &prefix)
{
   for (const auto &field : desc.GetFieldIterable(id)) {
      auto sum = field.GetTypeChecksum();
      std::string name = prefix + field.GetFieldName();
      printf("FIELD %s %s version %u checksum %s\n", name.c_str(), field.GetTypeName().c_str(),
             field.GetTypeVersion(), sum ? Form("0x%08x", *sum) : "none");
      fields(desc, field.GetId(), name + ".");
   }
}

// A descriptor, returned by reference or by pointer.
template <typename D>
static const auto &deref(const D &d)
{
   if constexpr (std::is_pointer_v<D>)
      return *d;
   else
      return d;
}

// Entry i of `lists`, `arrays` and `nested`: some pointers null.
static void fill(Lists &l, Arrays &a, Nested &n, int i)
{
   l.fInners.clear();
   l.fTimes.clear();
   l.fHits.clear();
   l.fMasks.clear();
   l.fNested.clear();
   for (int k = 0; k < i + 1; ++k) {
      Inner *inner = nullptr;
      if ((k + i) % 2 == 0) {
         inner = new Inner();
         inner->fX = 0.5f * k + i;
      }
      l.fInners.emplace_back(inner);
      l.fTimes.emplace_back(k == 1 ? nullptr : new Float_t(2.0f * k - i));
      Hit *hit = new Hit();
      hit->fId = 20 * i + k;
      l.fHits.emplace_back(hit);
      l.fMasks.push_back(std::bitset<4>((unsigned long)(3 * k + i)));
   }
   l.fNested.resize(i);
   for (int k = 0; k < i; ++k)
      l.fNested[k].emplace_back(new Float_t(0.25f * (k + 1)));
   for (int k = 0; k < 3; ++k)
      a.fCounts[k] = 10 * i + k;
   a.fFlags[0] = std::bitset<5>((unsigned long)(i + 5));
   a.fFlags[1] = std::bitset<5>((unsigned long)(31 - i));
   if (i % 2 == 0)
      a.fValues[0] = (Int_t)(i - 1);
   else
      a.fValues[0] = (Float_t)(0.5f * i);
   a.fValues[1] = (Float_t)(1.5f * i);
   if (i == 1) {
      n.fTwice.reset();
   } else {
      n.fTwice.reset(new std::unique_ptr<Inner>(i == 2 ? new Inner() : nullptr));
      if (*n.fTwice)
         (*n.fTwice)->fX = 4.5f;
   }
   n.fCount.reset(i == 0 ? nullptr : new std::atomic<Int_t>(-i));
   n.fFlags.reset(new std::bitset<8>((unsigned long)(40 + i)));
   if (i == 2)
      n.fValue.reset();
   else
      n.fValue.reset(new std::variant<Int_t, Float_t>((Float_t)(0.75f + i)));
   n.fPlain = (Int_t)(7 * i);
   n.fPair.first = i;
   n.fPair.second.reset(i == 0 ? nullptr : new Inner());
   if (n.fPair.second)
      n.fPair.second->fX = -1.0f * i;
   std::get<0>(n.fTuple) = 3 - i;
   std::get<1>(n.fTuple) = 0.125f * i;
   std::get<2>(n.fTuple).reset(i == 1 ? nullptr : new Float_t(9.0f + i));
   n.fList.reset(new std::vector<std::unique_ptr<Inner> >());
   for (int k = 0; k < i; ++k) {
      n.fList->emplace_back(new Inner());
      n.fList->back()->fX = 1.0f * k;
   }
}

void members_write(const char *path)
{
   auto model = RNT::RNTupleModel::Create();
   auto counts = model->MakeField<Counts>("counts");
   auto wires = model->MakeField<Wires>("wires");
   auto owner = model->MakeField<Owner>("owner");
   auto pointers = model->MakeField<Pointers>("pointers");
   auto lists = model->MakeField<Lists>("lists");
   auto arrays = model->MakeField<Arrays>("arrays");
   auto nested = model->MakeField<Nested>("nested");
   {
      auto writer = RNT::RNTupleWriter::Recreate(std::move(model), "t", path);
      for (int i = 0; i < 3; ++i) {
         counts->fN = 7 * i - 5;
         counts->fOn = i % 2 == 1;
         for (int k = 0; k < 70; ++k)
            wires->fWires[k] = (k + i) % 3 == 0;
         for (int k = 0; k < 5; ++k)
            wires->fFew[k] = (k * 2 + i) % 5 < 2;
         if (i == 1)
            owner->fTime.reset();
         else
            owner->fTime.reset(new Float_t(1.5f * i));
         if (i == 0) {
            owner->fInner.reset();
         } else {
            owner->fInner.reset(new Inner());
            owner->fInner->fX = 0.25f * i;
         }
         owner->fId = 100 + i;
         if (i == 2) {
            pointers->fHit.reset();
         } else {
            pointers->fHit.reset(new Hit());
            pointers->fHit->fId = 10 + i;
         }
         pointers->fIds.reset(new std::vector<Int_t>(i, 7));
         fill(*lists, *arrays, *nested, i);
         writer->Fill();
      }
   }
   // Their descriptions alone, not those of the C++ library's classes that
   // ForceWriteInfo would add: marked for the file's StreamerInfo record.
   TFile f(path, "UPDATE");
   TArrayC *index = f.GetClassIndex();
   const char *alone[] = {"Maybe", "Maybes"};
   for (int c = 0; c < 2; ++c) {
      TVirtualStreamerInfo *info = TClass::GetClass(alone[c])->GetStreamerInfo();
      if (info->GetNumber() >= index->GetSize()) {
         fprintf(stderr, "members_write: no room for the description of %s\n", alone[c]);
         gSystem->Exit(1);
      }
      index->fArray[info->GetNumber()] = 2;
   }
   index->fArray[0] = 1;
}

// A value of a std::variant<Int_t, Float_t>.
static std::string either(const std::variant<Int_t, Float_t> &v)
{
   if (v.index() == 0)
      return Form("i%d", std::get<0>(v));
   return Form("f%g", std::get<1>(v));
}

void members_dump(const char *path)
{
   setvbuf(stdout, nullptr, _IOLBF, 0);
   {
      TFile f(path);
      const char *classes[] = {"Inner", "Hit", "Counts", "Wires", "Owner", "Pointers",
                               "Maybe", "Lists", "Arrays", "Nested", "Maybes"};
      for (int c = 0; c < 11; ++c) {
         TClass *cl = TClass::GetClass(classes[c]);
         TIter next(f.GetStreamerInfoList());
         TObject *o;
         while ((o = next())) {
            if (strcmp(o->GetName(), classes[c]) != 0)
               continue;
            TStreamerInfo *info = (TStreamerInfo *)o;
            printf("INFO %s version %d checksum 0x%08x %s\n", classes[c], info->GetClassVersion(),
                   info->GetCheckSum(), info->GetCheckSum() == cl->GetCheckSum() ? "dictionary's" : "other");
         }
      }
   }
   auto reader = RNT::RNTupleReader::Open("t", path);
   const auto &desc = deref(reader->GetDescriptor());
   fields(desc, desc.GetFieldZeroId(), "");
   auto counts = reader->GetView<Counts>("counts");
   auto wires = reader->GetView<Wires>("wires");
   auto owner = reader->GetView<Owner>("owner");
   auto pointers = reader->GetView<Pointers>("pointers");
   auto lists = reader->GetView<Lists>("lists");
   auto arrays = reader->GetView<Arrays>("arrays");
   auto nested = reader->GetView<Nested>("nested");
   for (auto i : reader->GetEntryRange()) {
      const Counts &c = counts(i);
      const Wires &w = wires(i);
      const Owner &o = owner(i);
      const Pointers &p = pointers(i);
      printf("%llu counts %d %d\n", (unsigned long long)i, (int)c.fN, (int)c.fOn);
      printf("%llu wires %s %s\n", (unsigned long long)i, w.fWires.to_string().c_str(), w.fFew.to_string().c_str());
      printf("%llu owner %s %s %d\n", (unsigned long long)i, o.fTime ? Form("%g", *o.fTime) : "null",
             o.fInner ? Form("%g", o.fInner->fX) : "null", o.fId);
      printf("%llu pointers %s %s\n", (unsigned long long)i, p.fHit ? Form("%d", p.fHit->fId) : "null",
             p.fIds ? Form("%zu", p.fIds->size()) : "null");
      const Lists &l = lists(i);
      printf("%llu lists |%zu", (unsigned long long)i, l.fInners.size());
      for (size_t k = 0; k < l.fInners.size(); ++k)
         printf(" %s", l.fInners[k] ? Form("%g", l.fInners[k]->fX) : "null");
      printf(" |%zu", l.fTimes.size());
      for (size_t k = 0; k < l.fTimes.size(); ++k)
         printf(" %s", l.fTimes[k] ? Form("%g", *l.fTimes[k]) : "null");
      printf(" |%zu", l.fHits.size());
      for (size_t k = 0; k < l.fHits.size(); ++k)
         printf(" %s", l.fHits[k] ? Form("%d", l.fHits[k]->fId) : "null");
      printf(" |%zu", l.fMasks.size());
      for (size_t k = 0; k < l.fMasks.size(); ++k)
         printf(" %s", l.fMasks[k].to_string().c_str());
      printf(" |%zu", l.fNested.size());
      for (size_t k = 0; k < l.fNested.size(); ++k)
         for (size_t j = 0; j < l.fNested[k].size(); ++j)
            printf(" %s", l.fNested[k][j] ? Form("%g", *l.fNested[k][j]) : "null");
      printf("\n");
      const Arrays &a = arrays(i);
      printf("%llu arrays %d %d %d %s %s %s %s\n", (unsigned long long)i, (int)a.fCounts[0], (int)a.fCounts[1],
             (int)a.fCounts[2], a.fFlags[0].to_string().c_str(), a.fFlags[1].to_string().c_str(),
             either(a.fValues[0]).c_str(), either(a.fValues[1]).c_str());
      const Nested &n = nested(i);
      printf("%llu nested", (unsigned long long)i);
      printf(" %s", n.fTwice ? (*n.fTwice ? Form("%g", (*n.fTwice)->fX) : "null") : "unset");
      printf(" %s", n.fCount ? Form("%d", (int)*n.fCount) : "null");
      printf(" %s", n.fFlags ? n.fFlags->to_string().c_str() : "null");
      printf(" %s", n.fValue ? either(*n.fValue).c_str() : "null");
      printf(" %s %d", either(n.fPlain).c_str(), n.fPair.first);
      printf(" %s", n.fPair.second ? Form("%g", n.fPair.second->fX) : "null");
      printf(" %d %g", std::get<0>(n.fTuple), std::get<1>(n.fTuple));
      printf(" %s", std::get<2>(n.fTuple) ? Form("%g", *std::get<2>(n.fTuple)) : "null");
      if (n.fList) {
         printf(" |%zu", n.fList->size());
         for (size_t k = 0; k < n.fList->size(); ++k)
            printf(" %s", (*n.fList)[k] ? Form("%g", (*n.fList)[k]->fX) : "null");
      }
      printf("\n");
   }
}
