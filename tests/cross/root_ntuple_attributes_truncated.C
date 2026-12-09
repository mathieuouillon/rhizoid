// Writes, with ROOT 6.42 itself, an RNTuple with an attribute set whose
// field rhizoid does not write as it is stored: `nt` has an `int x` of 2
// entries; its attribute set "calib" has a `float scale` stored truncated
// to 20 bits (`Real32Trunc`), 0.5 for both. The fixture of
// `attribute_sets_written_otherwise_are_refused` in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_attributes_truncated.C("root_ntuple_attributes_truncated.root")'

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleAttrWriting.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>

void root_ntuple_attributes_truncated(const char *path)
{
   TFile file(path, "RECREATE");
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), "nt", file);
   auto calibModel = ROOT::RNTupleModel::Create();
   auto field = std::make_unique<ROOT::RField<float>>("scale");
   field->SetTruncated(20);
   calibModel->AddField(std::move(field));
   auto scale = calibModel->GetDefaultEntry().GetPtr<float>("scale");
   auto calib = writer->CreateAttributeSet(std::move(calibModel), "calib");
   auto range = calib->BeginRange();
   for (int e = 0; e < 2; ++e) {
      *x = e;
      writer->Fill();
   }
   *scale = 0.5f;
   calib->CommitRange(std::move(range));
}
