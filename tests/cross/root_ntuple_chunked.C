// Writes, with ROOT itself, an RNTuple of keys of at most 1 KiB, its pages
// and its header larger: each is in several keys, the first naming the
// others at its end (`RNTupleFileWriter::WriteBlob`). `x` holds, at entry
// e, 1000 floats e + k / 1000, uncompressed, in pages of 4 KiB; `n` is e;
// 40 more fields `f0`…`f39`, each e, make the header over 1 KiB.
// The fixture of `blobs_in_several_keys_read` in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_chunked.C("root_ntuple_chunked.root")'

#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

void root_ntuple_chunked(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<std::vector<float>>("x");
   auto n = model->MakeField<int>("n");
   std::vector<std::shared_ptr<int>> more;
   for (int i = 0; i < 40; ++i)
      more.push_back(model->MakeField<int>(Form("f%d", i)));
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(0);
   options.SetInitialUnzippedPageSize(4096);
   options.SetMaxUnzippedPageSize(4096);
   ROOT::Internal::RNTupleWriteOptionsManip::SetMaxKeySize(options, 1024);
   auto w = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path, options);
   for (int e = 0; e < 4; ++e) {
      *n = e;
      for (auto &f : more)
         *f = e;
      x->clear();
      for (int k = 0; k < 1000; ++k)
         x->push_back(e + k / 1000.f);
      w->Fill();
   }
}
