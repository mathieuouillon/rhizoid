// Writes, with ROOT itself, an RNTuple of feature flag 0 (nested deferred
// columns, format 1.1): two RNTuples of a `std::vector<float> v` and an
// `int n`, one compressed (its floats split, `SplitReal32`) and one not
// (`Real32`), merged. The merge gives `v._0` the second representation as a
// deferred column in the footer. Entry e of the first holds e floats
// 10 e + k, `n` = e; the second the same, from 100. The fixture of
// `merged_representations_of_items_read` in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_flagged.C("root_ntuple_flagged.root")'

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFileMerger.h>

static void part(const char *path, int compression, int first)
{
   auto model = ROOT::RNTupleModel::Create();
   auto v = model->MakeField<std::vector<float>>("v");
   auto n = model->MakeField<int>("n");
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(compression);
   auto w = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path, options);
   for (int e = 0; e < 3; ++e) {
      *n = first + e;
      v->clear();
      for (int k = 0; k < e; ++k)
         v->push_back(10.f * (first + e) + k);
      w->Fill();
   }
}

void root_ntuple_flagged(const char *path)
{
   part("flagged_a.root", 505, 0);
   part("flagged_b.root", 0, 100);
   TFileMerger merger(kFALSE);
   merger.OutputFile(path, "RECREATE");
   merger.AddFile("flagged_a.root");
   merger.AddFile("flagged_b.root");
   merger.Merge();
   gSystem->Unlink("flagged_a.root");
   gSystem->Unlink("flagged_b.root");
}
