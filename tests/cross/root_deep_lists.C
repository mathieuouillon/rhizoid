// Lists in lists, 63 deep (as deep as rhizoid reads on wasm32) and 65.
// Writes crates/rhizoid-io/tests/data/root_deep_lists.root:
//
//   root -l -b -q 'tests/cross/root_deep_lists.C("crates/rhizoid-io/tests/data/root_deep_lists.root")'

#include <TFile.h>
#include <TList.h>

void root_deep_lists(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   for (int levels : {63, 65}) {
      TList *list = nullptr;
      for (int i = 0; i < levels; ++i) {
         auto outer = new TList;
         if (list)
            outer->Add(list);
         list = outer;
      }
      list->Write(Form("deep%d", levels), TObject::kSingleKey);
   }
   f.Close();
}
