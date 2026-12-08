// Writes, with ROOT 6.42 itself, two files to merge with
// `root_ntuple_attributes.root` (`root_ntuple_attributes.C`), whose `nt`
// has an `int x` and an attribute set "runs" of a `std::string tag` and an
// `int run`. The fixtures of `attribute_sets_are_merged` and
// `attribute_sets_of_other_fields_are_refused` in `tests/rntuple.rs`.
//
// `two`: `nt` of 4 entries, x 10 to 13; "runs" gives "third" and 3 to
// entries 0 to 3; a second set, "calib", of a `float scale`, gives 0.5 to
// entries 1 and 2.
// `other`: `nt` of 2 entries, x 20 and 21; its "runs" has an `int run`
// only, 4 for both.
//
//   root -b -q -l 'tests/cross/root_ntuple_attributes_merge.C("root_ntuple_attributes_two.root", "root_ntuple_attributes_other.root")'

#include <ROOT/RNTupleAttrWriting.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>

void write_two(const char *path)
{
   TFile file(path, "RECREATE");
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), "nt", file);
   auto runsModel = ROOT::RNTupleModel::Create();
   auto tag = runsModel->MakeField<std::string>("tag");
   auto run = runsModel->MakeField<int>("run");
   auto runs = writer->CreateAttributeSet(std::move(runsModel), "runs");
   auto calibModel = ROOT::RNTupleModel::Create();
   auto scale = calibModel->MakeField<float>("scale");
   auto calib = writer->CreateAttributeSet(std::move(calibModel), "calib");
   auto whole = runs->BeginRange();
   *x = 10;
   writer->Fill();
   auto middle = calib->BeginRange();
   for (int e = 11; e <= 12; ++e) {
      *x = e;
      writer->Fill();
   }
   *scale = 0.5f;
   calib->CommitRange(std::move(middle));
   *x = 13;
   writer->Fill();
   *tag = "third";
   *run = 3;
   runs->CommitRange(std::move(whole));
}

void write_other(const char *path)
{
   TFile file(path, "RECREATE");
   auto model = ROOT::RNTupleModel::Create();
   auto x = model->MakeField<int>("x");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), "nt", file);
   auto runsModel = ROOT::RNTupleModel::Create();
   auto run = runsModel->MakeField<int>("run");
   auto runs = writer->CreateAttributeSet(std::move(runsModel), "runs");
   auto range = runs->BeginRange();
   for (int e = 20; e <= 21; ++e) {
      *x = e;
      writer->Fill();
   }
   *run = 4;
   runs->CommitRange(std::move(range));
}

void root_ntuple_attributes_merge(const char *two, const char *other)
{
   write_two(two);
   write_other(other);
}
