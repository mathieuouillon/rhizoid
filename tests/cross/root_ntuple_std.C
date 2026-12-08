// Writes, with ROOT itself, an RNTuple of std::atomic, std::bitset and
// std::unique_ptr fields: bitsets of fewer, more and twice 64 bits, null
// pointers, and bitsets in a vector. The file is a fixture (zlib level 1,
// as rhizoid writes by default).
//
//   root -b -q -l 'tests/cross/root_ntuple_std.C("root_ntuple_std.root")'
//
// With a second argument, reads the RNTuple of that name instead, with
// ROOT's checks on (page checksums) and the fields' own C++ types, and
// prints each field's name, type and columns, then every entry, field by
// field.
//
//   root -b -q -l 'tests/cross/root_ntuple_std.C("file.root", "t")'
//
// Plain C++ (no lambdas or initializer lists): cling hangs on them when
// cargo test runs it.

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>
#include <TROOT.h>

#include <atomic>
#include <bitset>
#include <cstdint>
#include <cstdio>
#include <memory>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

// ROOT 6.34 has the RNTuple classes in ROOT::Experimental; later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif

// A descriptor, returned by reference or by pointer.
template <typename D>
static const auto &deref(const D &d)
{
   if constexpr (std::is_pointer_v<D>)
      return *d;
   else
      return d;
}

// Bit k of entry i's bitsets.
static bool wide_bit(int i, int k)
{
   return (k + i) % 3 == 0;
}
static bool words_bit(int i, int k)
{
   return (k * 5 + i) % 11 < 3;
}

// The fields under `id`, depth first: name, type, repetitions, structure
// and column types.
template <typename Desc, typename Id>
static void fields(const Desc &desc, Id id, const std::string &prefix)
{
   for (const auto &f : desc.GetFieldIterable(id)) {
      std::string name = prefix + f.GetFieldName();
      printf("FIELD %s %s rep %llu role %d columns", name.c_str(), f.GetTypeName().c_str(),
             static_cast<unsigned long long>(f.GetNRepetitions()), static_cast<int>(f.GetStructure()));
      for (auto c : f.GetLogicalColumnIds())
         printf(" %d", static_cast<int>(desc.GetColumnDescriptor(c).GetType()));
      printf("\n");
      fields(desc, f.GetId(), name + ".");
   }
}

static void dump(const char *path, const char *name)
{
   setvbuf(stdout, nullptr, _IOLBF, 0);
   auto reader = RNT::RNTupleReader::Open(name, path);
   const auto &desc = deref(reader->GetDescriptor());
   printf("NTUPLE entries %llu\n", static_cast<unsigned long long>(reader->GetNEntries()));
   fields(desc, desc.GetFieldZeroId(), "");
   auto count = reader->GetView<std::atomic<std::int32_t>>("count");
   auto on = reader->GetView<std::atomic<bool>>("on");
   auto flags = reader->GetView<std::bitset<12>>("flags");
   auto wide = reader->GetView<std::bitset<70>>("wide");
   auto words = reader->GetView<std::bitset<128>>("words");
   auto hit = reader->GetView<std::unique_ptr<float>>("hit");
   auto label = reader->GetView<std::unique_ptr<std::string>>("label");
   auto sets = reader->GetView<std::vector<std::bitset<5>>>("sets");
   auto hits = reader->GetView<std::unique_ptr<std::vector<float>>>("hits");
   for (auto i : reader->GetEntryRange()) {
      long long e = i;
      printf("%lld count %d\n", e, static_cast<int>(count(i).load()));
      printf("%lld on %d\n", e, static_cast<int>(on(i).load()));
      printf("%lld flags %s\n", e, flags(i).to_string().c_str());
      printf("%lld wide %s\n", e, wide(i).to_string().c_str());
      printf("%lld words %s\n", e, words(i).to_string().c_str());
      if (hit(i))
         printf("%lld hit %.9g\n", e, *hit(i));
      else
         printf("%lld hit null\n", e);
      if (label(i))
         printf("%lld label %s\n", e, label(i)->c_str());
      else
         printf("%lld label null\n", e);
      printf("%lld sets", e);
      for (const auto &s : sets(i))
         printf(" %s", s.to_string().c_str());
      if (hits(i)) {
         printf("\n%lld hits [", e);
         for (float v : *hits(i))
            printf(" %.9g", v);
         printf(" ]\n");
      } else {
         printf("\n%lld hits null\n", e);
      }
   }
}

void root_ntuple_std(const char *path, const char *dump_name = nullptr)
{
   if (dump_name) {
      dump(path, dump_name);
      return;
   }
   auto model = RNT::RNTupleModel::Create();
   auto count = model->MakeField<std::atomic<std::int32_t>>("count");
   auto on = model->MakeField<std::atomic<bool>>("on");
   auto flags = model->MakeField<std::bitset<12>>("flags");
   auto wide = model->MakeField<std::bitset<70>>("wide");
   auto words = model->MakeField<std::bitset<128>>("words");
   auto hit = model->MakeField<std::unique_ptr<float>>("hit");
   auto label = model->MakeField<std::unique_ptr<std::string>>("label");
   auto sets = model->MakeField<std::vector<std::bitset<5>>>("sets");
   auto hits = model->MakeField<std::unique_ptr<std::vector<float>>>("hits");
   RNT::RNTupleWriteOptions options;
   options.SetCompression(101);
   auto file = std::unique_ptr<TFile>(TFile::Open(path, "RECREATE"));
   auto writer = RNT::RNTupleWriter::Append(std::move(model), "t", *file, options);
   for (int i = 0; i < 20; ++i) {
      count->store(7 * i - 50);
      on->store(i % 2 == 1);
      *flags = std::bitset<12>(0x801u + i);
      wide->reset();
      for (int k = 0; k < 70; ++k)
         wide->set(k, wide_bit(i, k));
      words->reset();
      for (int k = 0; k < 128; ++k)
         words->set(k, words_bit(i, k));
      if (i % 3 == 1)
         hit->reset();
      else
         *hit = std::make_unique<float>(0.5f * i);
      if (i % 4 == 0)
         label->reset();
      else
         *label = std::make_unique<std::string>("n" + std::to_string(i));
      sets->clear();
      for (int j = 0; j < i % 3; ++j)
         sets->push_back(std::bitset<5>(i + j));
      if (i % 2 == 0) {
         hits->reset();
      } else {
         *hits = std::make_unique<std::vector<float>>();
         for (int j = 0; j < (i / 2) % 3; ++j)
            (*hits)->push_back(0.25f * (i + j));
      }
      writer->Fill();
   }
   writer.reset();
}
