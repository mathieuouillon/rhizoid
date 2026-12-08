// ROOT writes `Hit` version 2 with the members of its `TObject` as its own
// (the layout rhizoid refuses to write) into a copy of `root_user.root`,
// whose `Hit` version 1 derives from `TObject`. `tests/bases_as_members.rs`
// runs it (with `RHIZOID_ROOT`) and reads the file with ROOT without the
// class's dictionary: the `Hit` of version 1 in `ev0` is read empty.
//
//   root -b -q -l -e '.L tests/cross/root_base_as_members.C+' \
//     -e 'base_as_members_write("copy_of_root_user.root")'

#include <TFile.h>

struct Hit {
   UInt_t fUniqueID;
   UInt_t fBits;
   Int_t fId;
   Float_t fE[3];
   Short_t fCharge;
   ClassDef(Hit, 2)
};

void base_as_members_write(const char *path)
{
   TFile f(path, "UPDATE");
   Hit h;
   h.fUniqueID = 7;
   h.fBits = 0x03000000;
   h.fId = 70;
   h.fE[0] = 1;
   h.fE[1] = 2;
   h.fE[2] = 3;
   h.fCharge = -1;
   f.WriteObjectAny(&h, "Hit", "hit2");
}
