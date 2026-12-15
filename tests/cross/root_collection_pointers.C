// Pointers to collections that collections hold, each behind a class tag, or
// null; and the same in a map and in pairs, which ROOT writes member by
// member: there the collections alone, behind one header. `once` points to
// each collection once, `twice` to one of them twice (a reference, the
// second time): one of ints, and one of pointers to objects, which the
// second pointer points to too. A tree has the same object, unsplit and
// split.
// Writes crates/rhizoid-io/tests/data/root_collection_pointers.root, compiled
// for its dictionaries:
//
//   root -l -b -q 'tests/cross/root_collection_pointers.C+("crates/rhizoid-io/tests/data/root_collection_pointers.root")'

#include <TFile.h>
#include <TObject.h>
#include <TTree.h>

#include <list>
#include <map>
#include <string>
#include <utility>
#include <vector>

using Ints = std::vector<int>;

struct PointedHit {
   int fId = 0;
   virtual ~PointedHit() {}
   ClassDef(PointedHit, 1);
};

struct CollectionPointers {
   std::vector<Ints *> fLists;
   std::vector<std::map<int, Ints *>> fMaps;
   std::list<std::map<int, int> *> fCounts;
   std::vector<std::vector<std::string> *> fNames;
   std::vector<std::vector<Ints> *> fNested;
   std::vector<std::vector<PointedHit> *> fHits;
   std::vector<std::vector<PointedHit *> *> fPointed;
   std::map<int, Ints *> fMap;
   std::vector<std::pair<int, Ints *>> fPairs;
   int fAfter = 42;
   ClassDefNV(CollectionPointers, 1);
};

#ifdef __ROOTCLING__
#pragma link C++ class PointedHit+;
#pragma link C++ class CollectionPointers+;
#pragma link C++ class std::vector<std::vector<int>*>+;
#pragma link C++ class std::map<int,std::vector<int>*>+;
#pragma link C++ class std::vector<std::map<int,std::vector<int>*>>+;
#pragma link C++ class std::map<int,int>+;
#pragma link C++ class std::list<std::map<int,int>*>+;
#pragma link C++ class std::vector<std::vector<std::string>*>+;
#pragma link C++ class std::vector<std::vector<std::vector<int>>*>+;
#pragma link C++ class std::vector<PointedHit>+;
#pragma link C++ class std::vector<std::vector<PointedHit>*>+;
#pragma link C++ class std::vector<PointedHit*>+;
#pragma link C++ class std::vector<std::vector<PointedHit*>*>+;
#pragma link C++ class std::pair<int,std::vector<int>*>+;
#pragma link C++ class std::vector<std::pair<int,std::vector<int>*>>+;
#endif

void root_collection_pointers(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   CollectionPointers once;
   once.fLists = {new Ints{1, 2}, new Ints{3}, nullptr};
   once.fMaps = {{{5, new Ints{4, 5}}, {6, nullptr}}, {}};
   once.fCounts = {new std::map<int, int>{{7, 8}}};
   once.fNames = {new std::vector<std::string>{"ab", "c"}};
   once.fNested = {new std::vector<Ints>{{1}, {2, 3}}};
   PointedHit hit;
   hit.fId = 9;
   once.fHits = {new std::vector<PointedHit>{hit}};
   auto pointed = new PointedHit;
   pointed->fId = 10;
   once.fPointed = {new std::vector<PointedHit *>{pointed, nullptr}};
   once.fMap = {{5, new Ints{1}}, {6, new Ints{2, 3}}};
   once.fPairs = {{7, new Ints{4}}};
   f.WriteObject(&once, "once");
   CollectionPointers twice;
   auto shared = new Ints{1, 2};
   twice.fLists = {shared, new Ints{3}, shared};
   auto hits = new std::vector<PointedHit *>{new PointedHit, pointed};
   twice.fPointed = {hits, hits, nullptr};
   f.WriteObject(&twice, "twice");
   TTree tree("tree", "");
   auto object = &once;
   tree.Branch("whole", &object, 32000, 0);
   tree.Branch("split.", &object, 32000, 99);
   tree.Fill();
   object = &twice;
   tree.Fill();
   tree.Write();
   f.Close();
}
