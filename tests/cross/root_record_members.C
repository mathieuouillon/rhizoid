// Classes with std::atomic, std::bitset, std::unique_ptr and std::optional
// members, compiled with ROOT's dictionary (ACLiC): what ROOT writes for
// them in an RNTuple, and how it reads rhizoid's. The Rust twins are in
// crates/rhizoid-io/tests/record_members.rs.
//
//   root -b -q -l -e 'gSystem->SetBuildDir("/tmp/aclic", true)' \
//        -e '.L tests/cross/root_record_members.C+' \
//        -e 'members_write("root_record_members.root")'
//   ... -e 'members_dump("file.root")'
//
// members_write writes the RNTuple `t` of three entries (fields `counts`,
// `wires`, `owner`, `pointers`) and, as ROOT cannot hold a class with a
// std::optional member in an RNTuple, only the description of `Maybe`.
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
#include <type_traits>
#include <utility>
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

void members_write(const char *path)
{
   auto model = RNT::RNTupleModel::Create();
   auto counts = model->MakeField<Counts>("counts");
   auto wires = model->MakeField<Wires>("wires");
   auto owner = model->MakeField<Owner>("owner");
   auto pointers = model->MakeField<Pointers>("pointers");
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
         writer->Fill();
      }
   }
   // Its description alone, not those of the C++ library's classes that
   // ForceWriteInfo would add: marked for the file's StreamerInfo record.
   TVirtualStreamerInfo *maybe = TClass::GetClass("Maybe")->GetStreamerInfo();
   TFile f(path, "UPDATE");
   TArrayC *index = f.GetClassIndex();
   if (maybe->GetNumber() >= index->GetSize()) {
      fprintf(stderr, "members_write: no room for the description of Maybe\n");
      gSystem->Exit(1);
   }
   index->fArray[maybe->GetNumber()] = 2;
   index->fArray[0] = 1;
}

void members_dump(const char *path)
{
   setvbuf(stdout, nullptr, _IOLBF, 0);
   {
      TFile f(path);
      const char *classes[] = {"Inner", "Hit", "Counts", "Wires", "Owner", "Pointers", "Maybe"};
      for (int c = 0; c < 7; ++c) {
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
   }
}
