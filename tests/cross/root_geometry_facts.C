// What ROOT reads of a geometry (`TGeoManager`): the counts and names
// tests/geometry.rs asserts, for the fixture and the corpus's nEXO and
// EDepSim geometries. ROOT adds two matrices of its own as it closes the
// geometry, which the file does not hold: the tests count those it holds.
//
//   root -l -b -q 'tests/cross/root_geometry_facts.C("geometries/uproot-issue510b.root", "EDepSimGeometry")'

#include <TFile.h>
#include <TGeoManager.h>
#include <TGeoNode.h>
#include <TGeoVolume.h>
#include <TList.h>
#include <TObjArray.h>

void placed(TGeoVolume *v, long &n)
{
   for (int i = 0; i < v->GetNdaughters(); ++i) {
      ++n;
      placed(v->GetNode(i)->GetVolume(), n);
   }
}

void root_geometry_facts(const char *path, const char *key)
{
   TFile f(path);
   auto g = (TGeoManager *)f.Get(key);
   printf("volumes %d shapes %d matrices %d materials %d media %d\n",
          g->GetListOfVolumes()->GetEntries(), g->GetListOfShapes()->GetEntries(),
          g->GetListOfMatrices()->GetEntries(), g->GetListOfMaterials()->GetEntries(),
          g->GetListOfMedia()->GetEntries());
   long n = 0;
   placed(g->GetMasterVolume(), n);
   printf("master %s placed %ld\n", g->GetMasterVolume()->GetName(), n);
   for (int i = 0; i < 5 && i < g->GetListOfVolumes()->GetEntries(); ++i) {
      auto v = (TGeoVolume *)g->GetListOfVolumes()->At(i);
      printf("volume %s shape %s %s daughters %d\n", v->GetName(), v->GetShape()->ClassName(),
             v->GetShape()->GetName(), v->GetNdaughters());
   }
}
