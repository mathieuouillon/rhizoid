// Writes, with ROOT itself, an RNTuple of a double stored as 32-bit
// floats (`SetDouble32`), in many small pages: what a read from
// inside a page, widened back to doubles, is read from.
//
//   root -b -q -l 'tests/cross/root_ntuple_pages.C("crates/rhizoid-io/tests/data/root_ntuple_pages.root")'

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <memory>
#include <utility>

void root_ntuple_pages(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   auto f = std::make_unique<ROOT::RField<double>>("x");
   f->SetDouble32();
   model->AddField(std::move(f));
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(0);
   // A few values a page.
   options.SetInitialUnzippedPageSize(64);
   options.SetMaxUnzippedPageSize(64);
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path, options);
   auto x = writer->GetModel().GetDefaultEntry().GetPtr<double>("x");
   for (int i = 0; i < 200; ++i) {
      *x = 0.5 * i;
      writer->Fill();
   }
}
