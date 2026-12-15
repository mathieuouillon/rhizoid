// Pointers to strings that collections hold: ROOT writes a `string*` as the
// string alone, a null one as an empty string, which it reads back as an
// empty string; a `TString*` as a pointer to an object, behind a class tag,
// or null. In a vector, a list, a set, a map (written member by member: its
// values behind one header) and a vector of vectors; and as members, where
// a `string*` is the string behind a header, of an object and of the
// objects of a vector (null and not), which ROOT writes member by member.
// A tree has the same objects, unsplit and split.
// Writes crates/rhizoid-io/tests/data/root_string_pointers.root, compiled
// for its dictionaries:
//
//   root -l -b -q 'tests/cross/root_string_pointers.C+("crates/rhizoid-io/tests/data/root_string_pointers.root")'

#include <TFile.h>
#include <TString.h>
#include <TTree.h>

#include <list>
#include <map>
#include <set>
#include <string>
#include <vector>

struct StringHolder {
   std::string *fName = nullptr;
   TString *fTitle = nullptr;
   ClassDefNV(StringHolder, 1);
};

struct StringHolders {
   std::vector<StringHolder> fHolders;
   ClassDefNV(StringHolders, 1);
};

struct StringPointers {
   std::vector<std::string *> fStrings;
   std::vector<TString *> fTStrings;
   std::list<std::string *> fList;
   std::set<std::string *> fSet;
   std::map<int, std::string *> fMap;
   std::map<std::string *, int> fKeys;
   std::map<int, TString *> fTMap;
   std::vector<std::vector<std::string *>> fNested;
   std::string *fString = nullptr;
   TString *fTString = nullptr;
   int fAfter = 42;
   ClassDefNV(StringPointers, 1);
};

#ifdef __ROOTCLING__
#pragma link C++ class StringHolder+;
#pragma link C++ class StringPointers+;
#pragma link C++ class std::vector<StringHolder>+;
#pragma link C++ class StringHolders+;
#pragma link C++ class std::vector<std::string*>+;
#pragma link C++ class std::vector<TString*>+;
#pragma link C++ class std::list<std::string*>+;
#pragma link C++ class std::set<std::string*>+;
#pragma link C++ class std::map<int,std::string*>+;
#pragma link C++ class std::map<std::string*,int>+;
#pragma link C++ class std::map<int,TString*>+;
#pragma link C++ class std::vector<std::vector<std::string*>>+;
#endif

void root_string_pointers(const char *path)
{
   TFile f(path, "RECREATE");
   f.SetBit(TFile::kReproducible);
   StringPointers full;
   full.fStrings = {new std::string("xy"), nullptr, new std::string("")};
   full.fTStrings = {new TString("ab"), nullptr};
   full.fList = {new std::string("l"), nullptr};
   full.fSet = {new std::string("s")};
   full.fMap = {{1, new std::string("m")}, {2, nullptr}};
   full.fKeys = {{new std::string("k"), 5}};
   full.fTMap = {{3, new TString("t")}, {4, nullptr}};
   full.fNested = {{new std::string("n"), nullptr}, {}};
   full.fString = new std::string("p");
   full.fTString = new TString("q");
   f.WriteObject(&full, "full");
   StringPointers empty;
   f.WriteObject(&empty, "empty");
   StringHolders holders;
   holders.fHolders.resize(2);
   holders.fHolders[0].fName = new std::string("h");
   holders.fHolders[0].fTitle = new TString("i");
   f.WriteObject(&holders, "holders");
   TTree tree("tree", "");
   auto object = &full;
   tree.Branch("whole", &object, 32000, 0);
   tree.Branch("split.", &object, 32000, 99);
   auto held = &holders;
   tree.Branch("holders.", &held, 32000, 99);
   tree.Fill();
   object = &empty;
   held = new StringHolders;
   tree.Fill();
   tree.Write();
   f.Close();
}
