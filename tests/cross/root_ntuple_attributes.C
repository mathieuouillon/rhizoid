// Writes, with ROOT itself, an RNTuple with an attribute set (format 1.0.1;
// ROOT 6.42 warns that they are experimental): `nt` has an `int x`, e at
// entry e, of 6 entries; its attribute set "runs" has a `std::string tag`
// and an `int run`, "first" and 1 for entries 0 to 2, "second" and 2 for
// entries 3 to 5. The fixture of `attribute_sets_read` in
// `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_attributes.C("root_ntuple_attributes.root")'

#include <ROOT/RNTupleAttrWriting.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>

void root_ntuple_attributes(const char *path)
{
   TFile file(path, "RECREATE");
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), "nt", file);
   auto attrModel = ROOT::RNTupleModel::Create();
   auto tag = attrModel->MakeField<std::string>("tag");
   auto run = attrModel->MakeField<int>("run");
   auto runs = writer->CreateAttributeSet(std::move(attrModel), "runs");
   for (int r = 1; r <= 2; ++r) {
      auto range = runs->BeginRange();
      for (int e = 0; e < 3; ++e) {
         *x = 3 * (r - 1) + e;
         writer->Fill();
      }
      *tag = r == 1 ? "first" : "second";
      *run = r;
      runs->CommitRange(std::move(range));
   }
}
