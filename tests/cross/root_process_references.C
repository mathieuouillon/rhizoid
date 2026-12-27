// Writes, with ROOT itself, objects whose references name objects of the
// same file: the TNamed `obj<tag>`, `other<tag>`, a TRef `ref<tag>` to the
// first, a TRefArray `refs<tag>` of both, and the list `list<tag>`, in one
// key, of a TNamed `in<tag>` and a TRef to it; and `plain<tag>`, which
// nothing refers to. Each fixture is written by a ROOT process of its own,
// so that their processes (`TProcessID`s) differ, while the numbers of the
// objects in them are the same. The fixtures of `tests/copied_objects.rs`.
//
//   root -b -q -l 'tests/cross/root_process_references.C("root_process_references_1.root", 1)'
//   root -b -q -l 'tests/cross/root_process_references.C("root_process_references_2.root", 2)'

#include <TFile.h>
#include <TList.h>
#include <TNamed.h>
#include <TRef.h>
#include <TRefArray.h>

void root_process_references(const char *path, int tag)
{
   TFile f(path, "RECREATE");
   TNamed obj(Form("obj%d", tag), "first"), other(Form("other%d", tag), "second");
   TNamed in(Form("in%d", tag), "in a list"), plain(Form("plain%d", tag), "");
   TRef ref(&obj), to_in(&in);
   TRefArray refs;
   refs.Add(&obj);
   refs.Add(&other);
   TList list;
   list.Add(&in);
   list.Add(&to_in);
   obj.Write();
   other.Write();
   plain.Write();
   f.WriteTObject(&ref, Form("ref%d", tag));
   f.WriteTObject(&refs, Form("refs%d", tag));
   list.Write(Form("list%d", tag), TObject::kSingleKey);
   list.Clear("nodelete");
}
