// Writes, with ROOT itself (6.40 or earlier: 6.42 refuses to), an RNTuple `t`
// of arrays and bitsets of no item, which format 1.1.0.2 forbids: `a`, a
// `std::array<float, 0>`; `b`, a `std::bitset<0>`; `s`, a `NoItems` (such an
// array, then an `int x`); `v`, a vector of them; `w`, a variant of one or an
// int; and `x`, an int. ROOT stores the array and the bitset without the
// repetitive flag: only the names of their types say what they are. Entry i of
// 4, in two clusters of 2, has x = i, s.x = 100 + i, two items in `v` of
// x = 10 i and 10 i + 1, and in `w` a `NoItems` of x = 1000 + i. The
// fixture of `fields_of_no_item_are_refused_by_name` in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_no_items.C("root_ntuple_no_items.root")'

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <array>
#include <bitset>
#include <memory>
#include <utility>
#include <variant>
#include <vector>

struct NoItems {
   std::array<float, 0> a;
   int x;
};

void root_ntuple_no_items(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   model->MakeField<std::array<float, 0>>("a");
   model->MakeField<std::bitset<0>>("b");
   auto s = model->MakeField<NoItems>("s");
   auto v = model->MakeField<std::vector<NoItems>>("v");
   auto w = model->MakeField<std::variant<NoItems, int>>("w");
   auto x = model->MakeField<int>("x");
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(101);
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "t", path, options);
   for (int i = 0; i < 4; ++i) {
      *x = i;
      s->x = 100 + i;
      v->clear();
      for (int k = 0; k < 2; ++k) {
         NoItems item;
         item.x = 10 * i + k;
         v->push_back(item);
      }
      NoItems held;
      held.x = 1000 + i;
      *w = held;
      writer->Fill();
      if (i == 1)
         writer->CommitCluster();
   }
}
