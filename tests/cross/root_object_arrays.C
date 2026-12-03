// Writes, with ROOT itself, fixed arrays of objects in the elements of a
// split TClonesArray, as Delphes's `Jet::TrimmedP4[5]`: ROOT gives the
// array a branch of its own and streams the objects of each element one
// after another, each with its header. The fixture of
// `tests/object_arrays.rs`, which checks every value.
//
//   root -b -q -l 'tests/cross/root_object_arrays.C+("crates/rhizoid-io/tests/data/root_object_arrays.root")'

#include <TClonesArray.h>
#include <TFile.h>
#include <TLorentzVector.h>
#include <TNamed.h>
#include <TObject.h>
#include <TTree.h>

class ArrayJet : public TObject {
public:
   Float_t fPT = 0;
   TLorentzVector fP4[3];
   TNamed fTags[2];
   ClassDef(ArrayJet, 1)
};

// Entry e has e % 4 jets; jet j of entry e: fPT = 10e + j, fP4[k] =
// (e, j, k, 100e + 10j + k), fTags[k] named "e.j.k", titled "t".
void root_object_arrays(const char *path)
{
   TFile f(path, "RECREATE");
   TTree t("t", "fixed arrays of objects in a split TClonesArray");
   auto *jets = new TClonesArray("ArrayJet");
   t.Branch("jets", &jets, 32000, 99);
   for (int e = 0; e < 6; ++e) {
      jets->Clear();
      for (int j = 0; j < e % 4; ++j) {
         auto *jet = static_cast<ArrayJet *>(jets->ConstructedAt(j));
         jet->fPT = 10 * e + j;
         for (int k = 0; k < 3; ++k)
            jet->fP4[k].SetPxPyPzE(e, j, k, 100 * e + 10 * j + k);
         for (int k = 0; k < 2; ++k) {
            jet->fTags[k].SetName(Form("%d.%d.%d", e, j, k));
            jet->fTags[k].SetTitle("t");
         }
      }
      t.Fill();
   }
   t.Write();
}
