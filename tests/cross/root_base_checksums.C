// Classes with a base, compiled with ROOT's dictionary (ACLiC): the
// checksum and version of each base that ROOT says in the description of
// the class (TStreamerBase::fBaseCheckSum, fBaseVersion). The Rust twins
// are in crates/rhizoid-io/tests/base_checksums.rs.
//
//   root -b -q -l -e 'gSystem->SetBuildDir("/tmp/aclic", true)' \
//        -e '.L tests/cross/root_base_checksums.C+' \
//        -e 'bases_write("root_base_checksums.root")'
//   ... -e 'bases_dump("file.root")'
//
// bases_write writes one object of each class under a key: `derived`
// (a class with a user base, itself with a base) and `tagged` (a class
// deriving from TObject).
//
// bases_dump prints, for each class's description in the file, its
// version and checksum, then each element: its name and type, and for a
// base its version and checksum; then the objects as ROOT reads them.

#include <TClass.h>
#include <TFile.h>
#include <TList.h>
#include <TObject.h>
#include <TStreamerElement.h>
#include <TStreamerInfo.h>

#include <cstdio>
#include <cstring>

class Core {
public:
   Short_t fR = 0;
   ClassDef(Core, 5)
};

class Base : public Core {
public:
   Int_t fA = 0;
   ClassDef(Base, 2)
};

class Derived : public Base {
public:
   Float_t fB = 0;
   ClassDef(Derived, 1)
};

class Tagged : public TObject {
public:
   Int_t fId = 0;
   ClassDefOverride(Tagged, 1)
};

void bases_write(const char *path)
{
   TFile f(path, "RECREATE");
   Derived d;
   d.fR = 3;
   d.fA = 7;
   d.fB = 1.5;
   f.WriteObject(&d, "derived");
   Tagged t;
   t.fId = 42;
   f.WriteObject(&t, "tagged");
   f.Close();
}

void bases_dump(const char *path)
{
   setvbuf(stdout, nullptr, _IOLBF, 0);
   TFile f(path);
   const char *classes[] = {"Core", "Base", "Derived", "Tagged"};
   for (size_t c = 0; c < sizeof(classes) / sizeof(classes[0]); ++c) {
      TClass *cl = TClass::GetClass(classes[c]);
      TIter next(f.GetStreamerInfoList());
      TObject *o;
      while ((o = next())) {
         if (strcmp(o->GetName(), classes[c]) != 0)
            continue;
         TStreamerInfo *info = (TStreamerInfo *)o;
         printf("INFO %s version %d checksum 0x%08x %s\n", classes[c], info->GetClassVersion(),
                info->GetCheckSum(), info->GetCheckSum() == cl->GetCheckSum() ? "dictionary's" : "other");
         TIter elements(info->GetElements());
         TStreamerElement *el;
         while ((el = (TStreamerElement *)elements())) {
            if (el->IsA() == TStreamerBase::Class()) {
               TStreamerBase *base = (TStreamerBase *)el;
               TClass *bcl = TClass::GetClass(base->GetName());
               printf("  BASE %s type %d version %d checksum 0x%08x %s\n", base->GetName(), base->GetType(),
                      base->GetBaseVersion(), base->GetBaseCheckSum(),
                      bcl && base->GetBaseCheckSum() == bcl->GetCheckSum() ? "dictionary's" : "other");
            } else {
               printf("  MEMBER %s %s type %d\n", el->GetName(), el->GetTypeName(), el->GetType());
            }
         }
      }
   }
   Derived *d = nullptr;
   f.GetObject("derived", d);
   if (d)
      printf("derived %d %d %g\n", d->fR, d->fA, d->fB);
   Tagged *t = nullptr;
   f.GetObject("tagged", t);
   if (t)
      printf("tagged %d\n", t->fId);
}
