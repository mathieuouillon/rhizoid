// A class with a fixed array of pointers (`T* fX[n]`, as ALICE's
// `AliESDRun::fPHOSMatrix[5]`), some of them null, and a member after it.
// Writes crates/rhizoid-io/tests/data/root_pointer_arrays.root, compiled
// for its dictionary:
//
//   root -l -b -q 'tests/cross/root_pointer_arrays.C+("crates/rhizoid-io/tests/data/root_pointer_arrays.root")'

#include <TFile.h>
#include <TNamed.h>
#include <TObject.h>
#include <TTree.h>

class PointerArrays : public TObject {
public:
   TNamed *fNamed[3];
   Int_t fAfter;
   PointerArrays() : fAfter(0)
   {
      for (auto &p : fNamed)
         p = nullptr;
   }
   ~PointerArrays() override
   {
      for (auto p : fNamed)
         delete p;
   }
   ClassDefOverride(PointerArrays, 1);
};

void root_pointer_arrays(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   PointerArrays a;
   a.fNamed[0] = new TNamed("a", "first");
   a.fNamed[2] = new TNamed("c", "third");
   a.fAfter = 42;
   f.WriteObject(&a, "arrays");
   // The same, a member of a tree's object, not split.
   TTree t("t", "pointer arrays");
   PointerArrays *pa = &a;
   t.Branch("arrays", &pa, 32000, 0);
   for (int i = 0; i < 2; ++i) {
      a.fAfter = 100 + i;
      t.Fill();
   }
   t.Write();
   f.Close();
}
