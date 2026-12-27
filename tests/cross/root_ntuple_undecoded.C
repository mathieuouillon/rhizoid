// Writes, with ROOT itself, an RNTuple with a field of lists that ROOT streams
// (`RStreamerField`), each a buffer of its own, with objects of a class the
// file does not describe: the fixture `root_ntuple_undecoded.root` of
// `tests/undecoded_moved.rs`. The classes are those of `root_undecoded_moved.C`.
//
//   cd crates/rhizoid-io/tests/data
//   root -b -q -l '../../../../tests/cross/root_ntuple_undecoded.C+("root_ntuple_undecoded.root")'

#include "root_undecoded_moved.C"

#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>

#include <memory>
#include <string>

void root_ntuple_undecoded(const char *path)
{
   auto model = ROOT::RNTupleModel::Create();
   model->AddField(std::make_unique<ROOT::RStreamerField>("list", "TList"));
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path);
   auto list = writer->GetModel().GetDefaultEntry().GetPtr<TList>("list");
   // The first of each names another class, at the same place. The pair is to
   // the second, and to a string that says its class by that of the first.
   const std::string first(200, 'f');
   for (int e = 0; e < 3; ++e) {
      auto make = [e](const char *name) -> TObject * {
         if (e % 2)
            return new TObjString(name);
         return new TNamed(name, "");
      };
      auto target = make("target");
      list->Add(make(first.c_str()));
      list->Add(target);
      list->Add(new MvPair(target, make("last")));
      writer->Fill();
      list->Clear("nodelete");
   }
}
