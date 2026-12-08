// What ROOT reads of a name that has several cycles (`tests/cycles.rs`).
//
//   root -b -q -l 'tests/cross/root_newest_cycle.C("file.root", "d")'
//
// prints, for the root directory and for directory `d`, every key in the
// order ROOT lists them (`KEYS path n;2 n;1 m;1`), and for each name the
// title of the TNamed that `Get(name)` returns (`GET path/name title`).
// Plain C++, for the ROOT versions the tests run with (6.34 in CI).

#include <TDirectory.h>
#include <TFile.h>
#include <TKey.h>
#include <TNamed.h>
#include <TSystem.h>

#include <cstdio>
#include <set>
#include <string>

static void show(TDirectory *d, const std::string &path)
{
   std::string keys = "KEYS " + path;
   std::set<std::string> names;
   TIter next(d->GetListOfKeys());
   TKey *key;
   while ((key = static_cast<TKey *>(next()))) {
      keys += " " + std::string(key->GetName()) + ";" + std::to_string(key->GetCycle());
      if (std::string(key->GetClassName()) == "TNamed")
         names.insert(key->GetName());
   }
   printf("%s\n", keys.c_str());
   for (std::set<std::string>::const_iterator n = names.begin(); n != names.end(); ++n) {
      TNamed *named = dynamic_cast<TNamed *>(d->Get(n->c_str()));
      printf("GET %s/%s %s\n", path.c_str(), n->c_str(), named ? named->GetTitle() : "NONE");
   }
}

void root_newest_cycle(const char *path, const char *sub)
{
   TFile *f = TFile::Open(path);
   if (!f || f->IsZombie()) {
      printf("FILE error cannot-open\n");
      gSystem->Exit(1);
   }
   show(f, "");
   TDirectory *d = f->GetDirectory(sub);
   if (!d) {
      printf("NODIR %s\n", sub);
      gSystem->Exit(1);
   }
   show(d, sub);
   f->Close();
}
