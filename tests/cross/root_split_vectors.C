// A split std::vector of objects with a std::vector member.
// Writes crates/rhizoid-io/tests/data/root_split_vectors.root:
//
//   root -l -b -q 'tests/cross/root_split_vectors.C+("crates/rhizoid-io/tests/data/root_split_vectors.root")'
#include <TFile.h>
#include <TTree.h>

#include <vector>

struct Cluster {
   int id;
   std::vector<float> cells;
};

#ifdef __CLING__
#pragma link C++ class Cluster+;
#pragma link C++ class std::vector<Cluster>+;
#endif

void root_split_vectors(const char *path = "root_split_vectors.root")
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   TTree t("t", "vectors in split objects");
   std::vector<Cluster> clusters;
   t.Branch("clusters", &clusters);
   for (int i = 0; i < 5; ++i) {
      clusters.clear();
      for (int k = 0; k < i; ++k)
         clusters.push_back({10 * i + k, std::vector<float>(k, 0.5f * i)});
      t.Fill();
   }
   t.Write();
}
