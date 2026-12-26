// Fills a tree in the file at `path`, new or already there, saves it with
// AutoSave("SaveSelf"), fills it further, and ends as a killed job does:
// the file is not closed, though its header and its keys were written.

#include <unistd.h>

#include "TFile.h"
#include "TTree.h"

void root_save_self(const char *path)
{
   auto f = new TFile(path, "UPDATE");
   auto t = new TTree("t", "t");
   double x = 0;
   t->Branch("x", &x);
   for (int i = 0; i < 20000; ++i) {
      if (i == 10000)
         t->AutoSave("SaveSelf");
      x = i;
      t->Fill();
   }
   _exit(0);
}
