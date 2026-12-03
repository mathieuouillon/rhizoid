// For each key name given, read the object from two files and compare ROOT's own re-serialization of both
// (TBufferFile::WriteObjectAny). Equal bytes mean ROOT sees identical objects. Used by verify_generic_codec.py.
//    root -l -b -q 'compare_objects.C("a.root","b.root","name1,name2")'
#include <TFile.h>
#include <TKey.h>
#include <TClass.h>
#include <TBufferFile.h>
#include <TString.h>
#include <TObjArray.h>
#include <TObjString.h>
#include <cstdio>
#include <cstring>

int compare_objects(const char *a, const char *b, const char *names)
{
   TFile fa(a), fb(b);
   if (fb.IsZombie() || fb.TestBit(TFile::kRecovered)) {
      printf("RESULT\tfile\tbad\n");
      return 1;
   }
   int bad = 0;
   std::unique_ptr<TObjArray> list(TString(names).Tokenize(","));
   for (auto *o : *list) {
      const char *name = static_cast<TObjString *>(o)->GetString().Data();
      TKey *ka = fa.GetKey(name), *kb = fb.GetKey(name);
      if (!ka || !kb) {
         printf("RESULT\t%s\tmissing\n", name);
         ++bad;
         continue;
      }
      TClass *cl = TClass::GetClass(ka->GetClassName());
      void *oa = ka->ReadObjectAny(cl), *ob = kb->ReadObjectAny(cl);
      TBufferFile ba(TBuffer::kWrite), bb(TBuffer::kWrite);
      ba.WriteObjectAny(oa, cl);
      bb.WriteObjectAny(ob, cl);
      bool same = oa && ob && ba.Length() == bb.Length() && memcmp(ba.Buffer(), bb.Buffer(), ba.Length()) == 0;
      printf("RESULT\t%s\t%s\t%d\n", name, same ? "same" : "different", ba.Length());
      bad += !same;
   }
   return bad;
}
