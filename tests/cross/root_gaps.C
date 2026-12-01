// Writes, with ROOT itself, what is stored as nothing: empty C strings, in a
// branch (`c`) and at the end of a leaf list (`ll`) of the tree `strings`,
// and in `gap` a branch made after the tree was filled (`late`, in no
// basket). The fixture of `tests/gaps.rs`.
//
//   root -b -q -l 'tests/cross/root_gaps.C("root_gaps.root")'

#include <TFile.h>
#include <TTree.h>

#include <cstring>

struct List {
   Int_t id;
   Char_t name[16];
};

void root_gaps(const char *path)
{
   TFile f(path, "RECREATE", "", 101);
   Int_t x;
   Float_t late = 3.5;
   Char_t c[400];
   List ll;
   TTree strings("strings", "strings"), gap("gap", "gap");
   strings.Branch("c", c, "c/C", 4000);
   strings.Branch("ll", &ll, "id/I:name/C", 4000);
   gap.Branch("x", &x, "x/I", 4000);
   for (x = 0; x < 100; ++x) {
      const int n = x % 3 == 0 ? 0 : x % 3 == 1 ? 150 : 300;
      std::memset(c, 'c', n);
      c[n] = 0;
      ll.id = x;
      std::memset(ll.name, 'l', x % 4);
      ll.name[x % 4] = 0;
      strings.Fill();
      gap.Fill();
   }
   gap.Branch("late", &late, "late/F", 4000);
   strings.Write();
   gap.Write();
   f.Close();
}
