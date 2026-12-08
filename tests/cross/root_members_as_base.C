// Writes, with ROOT itself, `Hit` version 2 deriving from `TObject` (the
// layout rhizoid refuses to write there) into a copy of
// `root_flat_hit.root`, whose `Hit` version 1 has `TObject`'s members as
// its own. `tests/bases_as_members.rs` runs it (with `RHIZOID_ROOT`) and
// reads the file with ROOT without the class's dictionary: `hit2` is read
// right, `hit1` empty.
//
//   root -b -q -l -e 'gSystem->SetBuildDir("/tmp/aclic", true)' \
//     -e '.L tests/cross/root_members_as_base.C+' \
//     -e 'members_as_base_write("copy_of_root_flat_hit.root")'

#include <TFile.h>
#include <TObject.h>

class Hit : public TObject {
public:
   Int_t fId;
   Float_t fE[3];
   Short_t fCharge;
   ClassDefOverride(Hit, 2)
};

void members_as_base_write(const char *path)
{
   TFile f(path, "UPDATE");
   Hit h;
   h.SetUniqueID(7);
   h.fId = 70;
   h.fE[0] = 1;
   h.fE[1] = 2;
   h.fE[2] = 3;
   h.fCharge = -1;
   f.WriteObjectAny(&h, "Hit", "hit2");
}
