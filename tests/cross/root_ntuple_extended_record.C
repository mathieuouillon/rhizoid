// Writes, with ROOT itself (6.40 or later: format 1.0.1.2), an RNTuple `nt`
// whose schema extension adds sub-fields to a record of its header: `r`, an
// untyped record of a `float pt`, gains an `int n` and a
// `std::vector<float> vec` after two entries, in two clusters (one entry,
// then four). Entry i has pt = i + 1, n = 10 i and vec = i - 1 floats
// 10 i + k from its third entry; the two before read n = 0 and vec empty.
// The fixture of `record_fields_added_later_read` in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_extended_record.C("root_ntuple_extended_record.root")'

#include <ROOT/REntry.hxx>
#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <memory>
#include <utility>
#include <vector>

void root_ntuple_extended_record(const char *path)
{
   auto model = ROOT::RNTupleModel::CreateBare();
   std::vector<std::unique_ptr<ROOT::RFieldBase>> items;
   items.emplace_back(std::make_unique<ROOT::RField<float>>("pt"));
   model->AddField(std::make_unique<ROOT::RRecordField>("r", std::move(items)));
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(101);
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path, options);

   const auto *record = static_cast<const ROOT::RRecordField *>(&writer->GetModel().GetConstField("r"));
   auto entry = writer->CreateEntry();
   auto *base = static_cast<unsigned char *>(entry->GetPtr<void>("r").get());
   auto *pt = reinterpret_cast<float *>(base + record->GetOffsets()[0]);
   *pt = 1;
   writer->Fill(*entry);
   writer->CommitCluster();
   *pt = 2;
   writer->Fill(*entry);

   auto updater = writer->CreateModelUpdater();
   updater->BeginUpdate();
   updater->AddField(std::make_unique<ROOT::RField<int>>("n"), "r");
   updater->AddField(std::make_unique<ROOT::RField<std::vector<float>>>("vec"), "r");
   updater->CommitUpdate();

   record = static_cast<const ROOT::RRecordField *>(&writer->GetModel().GetConstField("r"));
   entry = writer->CreateEntry();
   base = static_cast<unsigned char *>(entry->GetPtr<void>("r").get());
   pt = reinterpret_cast<float *>(base + record->GetOffsets()[0]);
   auto *n = reinterpret_cast<int *>(base + record->GetOffsets()[1]);
   auto *vec = reinterpret_cast<std::vector<float> *>(base + record->GetOffsets()[2]);
   for (int i = 2; i < 5; ++i) {
      *pt = i + 1;
      *n = 10 * i;
      vec->clear();
      for (int k = 0; k < i - 1; ++k)
         vec->push_back(10.0f * i + k);
      writer->Fill(*entry);
   }
}
