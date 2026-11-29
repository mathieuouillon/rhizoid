// Writes, with ROOT itself, an RNTuple of the composed types: records (with
// a base class), pairs and tuples, variants, optionals, maps, nested
// collections and arrays, bitsets, atomics, enums, a field stored by a
// streamer, and projected fields (cardinalities and a member of a
// collection), in two clusters. The fixture of `tests/rntuple.rs`.
//
//   root -b -q -l -e '.L tests/cross/root_ntuple_types.C+' \
//        -e 'ntuple_types("root_ntuple_types.root")'

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TROOT.h>

#include <array>
#include <atomic>
#include <bitset>
#include <cstdint>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <tuple>
#include <utility>
#include <variant>
#include <vector>

// ROOT 6.34 has the RNTuple classes in ROOT::Experimental; later versions
// in ROOT.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif

struct TypesPoint {
   float x = 0;
   int n = 0;
};

struct TypesBase {
   int id = 0;
};

struct TypesChild : public TypesBase {
   std::vector<TypesPoint> points;
   std::array<double, 2> ab{};
};

enum TypesColor : short { kTypesRed = 1, kTypesBlue = 300 };

#ifdef __ROOTCLING__
#pragma link C++ class TypesPoint + ;
#pragma link C++ class TypesBase + ;
#pragma link C++ class TypesChild + ;
#pragma link C++ enum TypesColor + ;
#endif

void ntuple_types(const char *path)
{
   auto model = RNT::RNTupleModel::Create();
   auto point = model->MakeField<TypesPoint>("point");
   auto child = model->MakeField<TypesChild>("child");
   auto pair = model->MakeField<std::pair<int, std::string>>("pair");
   auto tup = model->MakeField<std::tuple<int, float, bool>>("tup");
   auto arr = model->MakeField<std::array<float, 3>>("arr");
   auto arr2 = model->MakeField<std::array<std::array<int, 2>, 2>>("arr2");
   auto arrs = model->MakeField<std::array<std::string, 2>>("arrs");
   auto vv = model->MakeField<std::vector<std::vector<int>>>("vv");
   auto vs = model->MakeField<std::vector<std::string>>("vs");
   auto vp = model->MakeField<std::vector<TypesPoint>>("vp");
   auto var = model->MakeField<std::variant<int, std::string, TypesPoint>>("var");
   auto opt = model->MakeField<std::optional<float>>("opt");
   auto map = model->MakeField<std::map<std::string, int>>("map");
   auto atomic = model->MakeField<std::atomic<int>>("atomic");
   auto bits = model->MakeField<std::bitset<12>>("bits");
   auto color = model->MakeField<TypesColor>("color");
   model->AddField(std::make_unique<RNT::RStreamerField>("blob", "TypesPoint"));
   auto create = [](const char *name, const char *type) { return RNT::RFieldBase::Create(name, type).Unwrap(); };
   auto of_vp = [](const std::string &) { return std::string("vp"); };
   model->AddProjectedField(create("size32", "ROOT::RNTupleCardinality<std::uint32_t>"), of_vp);
   model->AddProjectedField(create("size64", "ROOT::RNTupleCardinality<std::uint64_t>"), of_vp);
   model->AddProjectedField(create("xs", "std::vector<float>"),
                            [](const std::string &name) { return std::string(name == "xs" ? "vp" : "vp._0.x"); });

   auto writer = RNT::RNTupleWriter::Recreate(std::move(model), "nt", path);
   for (int i = 0; i < 6; ++i) {
      *point = {0.5f * i, i};
      child->id = 100 + i;
      child->points.assign(i % 3, TypesPoint{1.0f * i, -i});
      child->ab = {0.25 * i, -1.0 * i};
      *pair = {i, "p" + std::to_string(i)};
      *tup = {10 * i, 0.5f * i, i % 2 == 1};
      *arr = {1.0f * i, 2.0f * i, 3.0f * i};
      *arr2 = {{{i, i + 1}, {i + 2, i + 3}}};
      *arrs = {std::string(i % 3, 'a'), "b"};
      vv->clear();
      for (int j = 0; j < i % 3; ++j)
         vv->emplace_back(j + 1, 10 * i + j);
      vs->assign(i % 2, "s" + std::to_string(i));
      vp->clear();
      for (int j = 0; j < i % 4; ++j)
         vp->push_back({0.5f * j, 10 * i + j});
      if (i % 3 == 0)
         *var = i;
      else if (i % 3 == 1)
         *var = std::string("v" + std::to_string(i));
      else
         *var = TypesPoint{0.5f, i};
      if (i % 2 == 0)
         *opt = 1.5f * i;
      else
         opt->reset();
      map->clear();
      for (int j = 0; j < i % 3; ++j)
         (*map)["k" + std::to_string(j)] = i + j;
      *atomic = 7 * i;
      *bits = std::bitset<12>(0x801u + i);
      *color = i % 2 ? kTypesBlue : kTypesRed;
      writer->Fill();
      if (i == 2)
         writer->CommitCluster();
   }
}
