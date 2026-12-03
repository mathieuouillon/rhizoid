// Arrays counted by a member (type code 501, kStreamLoop) of what ROOT
// streams otherwise than objects in place: pointers (`T** fX //[fN]`, as
// `TPie::fPieSlices`), each behind a class tag, one null and one a second
// pointer to an object already written; and strings (`TString* fX //[fN]`,
// as ROOT 5's `TFormula::fNames`), without a header each; and pointers to
// strings (`TString** fX //[fN]`), each a string behind a class tag. And a
// TPie.
// Writes crates/rhizoid-io/tests/data/root_pointer_loops.root, compiled
// for its dictionary:
//
//   root -l -b -q 'tests/cross/root_pointer_loops.C+("crates/rhizoid-io/tests/data/root_pointer_loops.root")'

#include <TFile.h>
#include <TNamed.h>
#include <TObject.h>
#include <TPie.h>
#include <TString.h>

class PointerLoops : public TObject {
public:
   Int_t fN;
   TNamed **fNamed;  //[fN]
   TString *fNames;  //[fN]
   TString **fLabels; //[fN]
   Int_t fAfter;
   PointerLoops() : fN(0), fNamed(nullptr), fNames(nullptr), fLabels(nullptr), fAfter(0) {}
   ClassDefOverride(PointerLoops, 1);
};

void root_pointer_loops(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   PointerLoops a;
   a.fN = 4;
   auto first = new TNamed("a", "first");
   a.fNamed = new TNamed *[4]{first, nullptr, new TNamed("c", "third"), first};
   a.fNames = new TString[4]{"p0", "", "slope", "a much longer name"};
   a.fLabels = new TString *[4]{new TString("x"), nullptr, new TString(""), new TString("z")};
   a.fAfter = 42;
   f.WriteObject(&a, "loops");
   Double_t values[] = {1, 2.5, 4};
   Int_t colors[] = {2, 3, 4};
   TPie pie("pie", "a pie", 3, values, colors);
   pie.SetEntryLabel(1, "second");
   pie.Write();
   f.Close();
}
