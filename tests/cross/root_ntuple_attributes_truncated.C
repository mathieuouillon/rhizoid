// Writes, with ROOT 6.42 itself, an RNTuple with an attribute set whose
// field rhizoid does not write as it is stored: `nt` has an `int x` of 2
// entries; its attribute set "calib" has a `float scale` stored truncated
// to 20 bits (`Real32Trunc`), 0.5 for both. With `other`, "calib" has an
// `int run` too, 1: the same set of other fields. The fixtures of
// `attribute_sets_of_the_same_fields_are_copied` and
// `attribute_sets_written_otherwise_are_refused` in `tests/rntuple.rs`.
// It needs ROOT 6.42 or later, the first with attribute sets.
//
//   root -b -q -l 'tests/cross/root_ntuple_attributes_truncated.C("root_ntuple_attributes_truncated.root")'
//   root -b -q -l 'tests/cross/root_ntuple_attributes_truncated.C("root_ntuple_attributes_truncated_other.root", true)'

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleAttrWriting.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>

void root_ntuple_attributes_truncated(const char *path, bool other = false)
{
   TFile file(path, "RECREATE");
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), "nt", file);
   auto calibModel = ROOT::RNTupleModel::Create();
   auto field = std::make_unique<ROOT::RField<float>>("scale");
   field->SetTruncated(20);
   calibModel->AddField(std::move(field));
   if (other)
      *calibModel->MakeField<int>("run") = 1;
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
