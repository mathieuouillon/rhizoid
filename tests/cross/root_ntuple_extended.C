// Writes, with ROOT itself, an RNTuple whose schema is extended: `x`, an
// int, from the first entry; then, from entry `start` on, `late` (an int),
// `late_v` (a vector of floats) and `late_a` (an array of two ints), added
// by a model update (the footer's schema extension). Eight entries in two
// clusters of four. Entry i has x = i, late = 10 i + 1, late_v = i floats
// of value i, late_a = {i, -i}; the entries before `start` read them as
// zeros and empty. With `start` 8, the fields are added after the last
// entry: no page list has their columns. The fixtures of `tests/merge.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_extended.C("root_ntuple_extended.root", 6)'
//   root -b -q -l 'tests/cross/root_ntuple_extended.C("root_ntuple_extended_early.root", 2)'
//   root -b -q -l 'tests/cross/root_ntuple_extended.C("root_ntuple_extended_first.root", 0)'
//   root -b -q -l 'tests/cross/root_ntuple_extended.C("root_ntuple_extended_last.root", 8)'

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <array>
#include <memory>
#include <utility>
#include <vector>

// ROOT 6.34 has the RNTuple classes in ROOT::Experimental.
#if ROOT_VERSION_CODE < ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT::Experimental;
#else
namespace RNT = ROOT;
#endif

void root_ntuple_extended(const char *path, int start)
{
   auto model = RNT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = RNT::RNTupleWriter::Recreate(std::move(model), "nt", path);
   std::shared_ptr<int> late;
   std::shared_ptr<std::vector<float>> late_v;
   std::shared_ptr<std::array<int, 2>> late_a;
   for (int i = 0; i <= 8; ++i) {
      if (i == 4)
         writer->CommitCluster();
      if (i == 8 && start == 8)
         writer->CommitCluster(true);
      if (i == start) {
         auto updater = writer->CreateModelUpdater();
         updater->BeginUpdate();
         updater->AddField(std::make_unique<RNT::RField<int>>("late"));
         updater->AddField(std::make_unique<RNT::RField<std::vector<float>>>("late_v"));
         updater->AddField(std::make_unique<RNT::RField<std::array<int, 2>>>("late_a"));
         updater->CommitUpdate();
         auto &entry = writer->GetModel().GetDefaultEntry();
         late = entry.GetPtr<int>("late");
         late_v = entry.GetPtr<std::vector<float>>("late_v");
         late_a = entry.GetPtr<std::array<int, 2>>("late_a");
      }
      if (i == 8)
         break;
      *x = i;
      if (late) {
         *late = 10 * i + 1;
         late_v->assign(i, float(i));
         (*late_a)[0] = i;
         (*late_a)[1] = -i;
      }
      writer->Fill();
   }
}
