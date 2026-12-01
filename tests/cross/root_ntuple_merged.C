// Writes, with ROOT itself, an RNTuple whose equal pages ROOT stores once
// (its default), some of other lengths than others: `b`, a vector of one
// `bool` an entry, in pages of 8 bytes of 64 bits, in clusters of 125
// entries: pages of 64 and of 61 bits are the same 8 bytes. `i` is 0. The
// fixture of `tests/batches_cut.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_merged.C("root_ntuple_merged.root")'

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

void root_ntuple_merged(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   auto b = model->MakeField<std::vector<bool>>("b");
   auto i = model->MakeField<std::int32_t>("i");
   ROOT::RNTupleWriteOptions options;
   options.SetInitialUnzippedPageSize(8);
   options.SetMaxUnzippedPageSize(8);
   auto w = ROOT::RNTupleWriter::Recreate(std::move(model), "n", path, options);
   for (int cluster = 0; cluster < 3; ++cluster) {
      for (int entry = 0; entry < 125; ++entry) {
         b->assign(1, cluster == 1);
         *i = 0;
         w->Fill();
      }
      w->CommitCluster();
   }
}
