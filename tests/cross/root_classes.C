// Writes, with ROOT itself, one object of each common ROOT class that
// rhizoid has no model of, twice:
//
// - `<prefix>.root` with their descriptions, as ROOT writes them: where
//   rhizoid's built-in descriptions come from (`regenerate_builtin` in
//   `src/streamer/mod.rs`);
// - `<prefix>_bare.root` without them, as some writers and old files have
//   it: rhizoid reads its objects by its built-in descriptions.
//
// `tests/classes.rs` reads both, and checks every value.
//
//   root -b -q -l 'tests/cross/root_classes.C+("crates/rhizoid-io/tests/data/root_classes")'

#include <TArrayC.h>
#include <TArrayL.h>
#include <TBits.h>
#include <TClass.h>
#include <TDatime.h>
#include <TFile.h>
#include <TLorentzVector.h>
#include <TMap.h>
#include <TMatrixD.h>
#include <TMatrixDSym.h>
#include <TMatrixF.h>
#include <TObjString.h>
#include <TParameter.h>
#include <TRotation.h>
#include <TStreamerInfo.h>
#include <TTimeStamp.h>
#include <TTree.h>
#include <TVector2.h>
#include <TVector3.h>
#include <TVectorD.h>
#include <TVectorF.h>

// The objects; with `bare`, the file keeps none of their descriptions.
void write(const char *path, bool bare)
{
   TFile f(path, "RECREATE", "", 0);
   TLorentzVector p4(1.5, -2.5, 3.5, 10.0);
   f.WriteObject(&p4, "p4");
   TVector3 v3(0.25, 0.5, -0.75);
   f.WriteObject(&v3, "v3");
   TVector2 v2(4.0, -8.0);
   f.WriteObject(&v2, "v2");
   TRotation rot;
   rot.RotateZ(0.5);
   f.WriteObject(&rot, "rot");
   TDatime when(2026, 12, 2, 9, 30, 15);
   f.WriteObject(&when, "when");
   TTimeStamp stamp(2026, 12, 2, 9, 30, 15, 123456789, true, 0);
   f.WriteObject(&stamp, "stamp");
   TBits bits(20);
   bits.SetBitNumber(3);
   bits.SetBitNumber(17);
   f.WriteObject(&bits, "bits");
   TParameter<double> pd("pd", 2.75);
   f.WriteObject(&pd, "pd");
   TParameter<int> pi("pi", -7);
   f.WriteObject(&pi, "pi");
   TParameter<Long64_t> pl("pl", 1LL << 40);
   f.WriteObject(&pl, "pl");
   TVectorD vd(3);
   vd[0] = 1;
   vd[1] = 2;
   vd[2] = 3;
   f.WriteObject(&vd, "vd");
   TVectorF vf(2);
   vf[0] = 0.5;
   vf[1] = -0.5;
   f.WriteObject(&vf, "vf");
   TMatrixD md(2, 3);
   for (int i = 0; i < 2; ++i)
      for (int j = 0; j < 3; ++j)
         md(i, j) = 10 * i + j;
   f.WriteObject(&md, "md");
   TMatrixF mf(2, 2);
   mf(0, 0) = 1;
   mf(1, 1) = -1;
   f.WriteObject(&mf, "mf");
   TMatrixDSym ms(2);
   ms(0, 0) = 1;
   ms(0, 1) = ms(1, 0) = 0.5;
   ms(1, 1) = 2;
   f.WriteObject(&ms, "ms");
   TArrayL al(3);
   al[0] = -1;
   al[1] = 0;
   al[2] = 1;
   f.WriteObject(&al, "al");
   TMap map;
   map.Add(new TObjString("a"), new TObjString("alpha"));
   map.SetOwnerKeyValue();
   f.WriteObject(&map, "map");
   // A tree of objects, not split.
   TTree t("t", "objects");
   TLorentzVector tp4, *ptp4 = &tp4;
   t.Branch("p4", &ptp4, 32000, 0);
   for (int e = 0; e < 3; ++e) {
      tp4.SetPxPyPzE(e, -e, 2 * e, 10 + e);
      t.Fill();
   }
   t.Write();
   if (bare) {
      // What WriteStreamerInfo writes, at Close: only the classes this
      // index has.
      for (const char *c : {"TLorentzVector", "TVector3", "TVector2", "TRotation", "TDatime",
                            "TTimeStamp", "TBits", "TParameter<double>", "TParameter<int>",
                            "TParameter<Long64_t>", "TVectorT<double>", "TVectorT<float>",
                            "TMatrixT<double>", "TMatrixT<float>", "TMatrixTSym<double>",
                            "TMatrixTBase<double>", "TMatrixTBase<float>", "TArrayL", "TMap"}) {
         TClass *cl = TClass::GetClass(c);
         TVirtualStreamerInfo *info = cl ? cl->GetStreamerInfo() : nullptr;
         if (info && info->GetNumber() < f.GetClassIndex()->GetSize())
            f.GetClassIndex()->fArray[info->GetNumber()] = 0;
      }
   }
}

void root_classes(const char *prefix)
{
   write(Form("%s.root", prefix), false);
   write(Form("%s_bare.root", prefix), true);
}
