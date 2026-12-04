// A small geometry (`TGeoManager`): a world box holding a tube twice and a
// box, the tube holding a sphere. Volumes, nodes, shapes, matrices and
// media point to one another (a node to its volume and to the volume it is
// in): ROOT writes the second pointer to an object as a reference to the
// first. Air is a mixture by weight, of no numbers of atoms (a null counted
// array). And a tree of lists, unsplit, each entry holding an object twice,
// and one of pies, whose slices point to their pie: ROOT maps objects entry
// by entry, the entry's own object first. And a circular tree, whose kept
// entries ROOT moves.
// Writes crates/rhizoid-io/tests/data/root_geometry.root:
//
//   root -l -b -q 'tests/cross/root_geometry.C("crates/rhizoid-io/tests/data/root_geometry.root")'

#include <TFile.h>
#include <TGeoManager.h>
#include <TGeoMaterial.h>
#include <TGeoMatrix.h>
#include <TGeoMedium.h>
#include <TGeoVolume.h>
#include <TList.h>
#include <TNamed.h>
#include <TPie.h>
#include <TTree.h>

void root_geometry(const char *path)
{
   auto geo = new TGeoManager("geometry", "a small geometry");
   auto vacuum = new TGeoMedium("Vacuum", 1, new TGeoMaterial("Vacuum", 0, 0, 0));
   auto iron = new TGeoMedium("Iron", 2, new TGeoMaterial("Iron", 55.845, 26, 7.87));
   auto world = geo->MakeBox("World", vacuum, 100, 100, 100);
   geo->SetTopVolume(world);
   auto tube = geo->MakeTube("Tube", iron, 0, 10, 20);
   auto ball = geo->MakeSphere("Ball", vacuum, 0, 5);
   auto mixture = new TGeoMixture("Air", 2, 1.29e-3);
   mixture->AddElement(14.01, 7, 0.7);
   mixture->AddElement(16.00, 8, 0.3);
   auto air = new TGeoMedium("Air", 3, mixture);
   auto box = geo->MakeBox("Box", air, 5, 5, 5);
   tube->AddNode(ball, 1, new TGeoTranslation(0, 0, 10));
   world->AddNode(tube, 1, new TGeoTranslation(-30, 0, 0));
   world->AddNode(tube, 2, new TGeoCombiTrans(30, 0, 0, new TGeoRotation("r", 90, 0, 0)));
   world->AddNode(box, 1);
   geo->CloseGeometry();
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   geo->Write("geometry");
   TTree t("lists", "lists holding an object twice");
   auto list = new TList;
   t.Branch("list", &list, 32000, 0);
   for (int i = 0; i < 3; ++i) {
      list->Clear();
      auto a = new TNamed(Form("a%d", i), "twice");
      list->Add(a);
      list->Add(new TNamed(Form("b%d", i), "once"));
      list->Add(a);
      t.Fill();
   }
   t.Write();
   TTree pies("pies", "pies whose slices point to them");
   Double_t values[] = {1, 2.5, 4};
   auto pie = new TPie("pie", "a pie", 3, values);
   pies.Branch("pie", &pie, 32000, 0);
   for (int i = 0; i < 2; ++i) {
      pie->SetEntryVal(0, i + 1);
      pies.Fill();
   }
   pies.Write();
   // A circular tree keeps its last entries, moved to the start of the
   // basket: their tags count from where they were written
   // (`TBasket::MoveEntries`, `fDisplacement`). Moved once: moved twice,
   // ROOT keeps where an entry was before the last move, and misreads it.
   TTree circular("circular", "lists, the last two of three kept");
   circular.SetCircular(2);
   auto kept = new TList;
   circular.Branch("list", &kept, 32000, 0);
   for (int i = 0; i < 3; ++i) {
      kept->Clear();
      auto a = new TNamed(Form("a%d", i), "twice");
      kept->Add(a);
      kept->Add(a);
      circular.Fill();
   }
   circular.Write();
   f.Close();
}
