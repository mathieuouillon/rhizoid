// Writes, with ROOT itself, an RNTuple `t` of an `int x` and no entry: its
// footer links to no cluster group (format 1.1.0.1 forbids a group of no
// cluster). The fixture of `groups_of_no_cluster_are_not_written` in
// `crates/rhizoid-io/src/ntuple/write.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_empty.C("root_ntuple_empty.root")'

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <memory>
#include <utility>

void root_ntuple_empty(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   model->MakeField<int>("x");
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(101);
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "t", path, options);
}
