// Writes, with ROOT itself, `Hit` version 1 with the members of `TObject`
// as its own and no base: the layout a file may have where a later
// program derives `Hit` from `TObject`. One object, key `hit1`. The
// fixture of `tests/bases_as_members.rs`, which refuses to write `Hit`
// with the base beside it; `root_members_as_base.C` writes it with ROOT
// itself, and ROOT then reads `hit1` empty.
//
//   root -b -q -l 'tests/cross/root_flat_hit.C+("crates/rhizoid-io/tests/data/root_flat_hit.root")'

#include <TFile.h>

struct Hit {
   UInt_t fUniqueID;
   UInt_t fBits;
   Int_t fId;
   Float_t fE[3];
   ClassDef(Hit, 1)
};

void root_flat_hit(const char *path)
{
   TFile f(path, "RECREATE");
   Hit h;
   h.fUniqueID = 9;
   h.fBits = 0x03000000;
   h.fId = 42;
   h.fE[0] = 1;
   h.fE[1] = 2;
   h.fE[2] = 3;
   f.WriteObjectAny(&h, "Hit", "hit1");
}
