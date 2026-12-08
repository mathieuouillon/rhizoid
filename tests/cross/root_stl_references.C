// Writes, with ROOT itself, a reference to an object in an STL collection:
// the key `v`, a std::vector<TNamed*> of `a` and `b`, and the key `ref`, a
// TRef to `b`. The fixture of `references_find_objects_in_stl_collections`
// in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_stl_references.C("root_stl_references.root")'

#include <TFile.h>
#include <TInterpreter.h>
#include <TNamed.h>
#include <TRef.h>
#include <vector>
void root_stl_references(const char *path) {
   // The collection's proxy: a dictionary, made where the macro runs.
   gInterpreter->GenerateDictionary("vector<TNamed*>", "TNamed.h;vector");
   TFile f(path, "RECREATE", "", 0);
   TNamed a("a", "first"), b("b", "second");
   std::vector<TNamed *> v{&a, &b};
   TRef rb(&b);
   f.WriteObject(&v, "v");
   f.WriteTObject(&rb, "ref");
}
