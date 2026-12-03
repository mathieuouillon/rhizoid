// A small geometry (`TGeoManager`): a world box holding a tube twice and a
// box, the tube holding a sphere. Volumes, nodes, shapes, matrices and
// media point to one another (a node to its volume and to the volume it is
// in): ROOT writes the second pointer to an object as a reference to the
// first. And a tree of lists, unsplit, each entry holding an object twice:
// ROOT maps objects entry by entry.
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
   auto box = geo->MakeBox("Box", iron, 5, 5, 5);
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
   f.Close();
}
