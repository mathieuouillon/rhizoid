// Classes of one std::atomic, std::bitset, std::unique_ptr or std::optional
// member (and a few of several), compiled with ROOT's dictionary (ACLiC):
// what ROOT says of each, its checksum (TClass::GetCheckSum, which an
// RNTuple field names it with), the true type name it hashes for each
// member, and the elements of the description it builds. The unit tests
// record_members_* of crates/rhizoid-io/src/class.rs compare with it.
//
//   root -b -q -l -e 'gSystem->SetBuildDir("/tmp/aclic", true)' \
//        -e '.x tests/cross/root_record_checksums.C+'

#include <atomic>
#include <bitset>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <utility>
#include <vector>

#include <TClass.h>
#include <TDataMember.h>
#include <TList.h>
#include <TObject.h>
#include <TStreamerElement.h>
#include <TStreamerInfo.h>

struct Inner { float fX; ClassDef(Inner, 3) };
struct CAB { std::atomic<bool> fM; ClassDef(CAB, 2) };
struct CAC { std::atomic<Char_t> fM; ClassDef(CAC, 2) };
struct CAUC { std::atomic<UChar_t> fM; ClassDef(CAUC, 2) };
struct CAS { std::atomic<Short_t> fM; ClassDef(CAS, 2) };
struct CAUS { std::atomic<UShort_t> fM; ClassDef(CAUS, 2) };
struct CAI { std::atomic<Int_t> fM; ClassDef(CAI, 2) };
struct CAUI { std::atomic<UInt_t> fM; ClassDef(CAUI, 2) };
struct CAL { std::atomic<Long64_t> fM; ClassDef(CAL, 2) };
struct CAUL { std::atomic<ULong64_t> fM; ClassDef(CAUL, 2) };
struct CAF { std::atomic<Float_t> fM; ClassDef(CAF, 2) };
struct CAD { std::atomic<Double_t> fM; ClassDef(CAD, 2) };
struct CAI32 { std::atomic<std::int32_t> fM; ClassDef(CAI32, 2) };
struct CAI64 { std::atomic<std::int64_t> fM; ClassDef(CAI64, 2) };
struct CAI8 { std::atomic<std::int8_t> fM; ClassDef(CAI8, 2) };
struct CB1 { std::bitset<1> fM; ClassDef(CB1, 2) };
struct CB64 { std::bitset<64> fM; ClassDef(CB64, 2) };
struct CB65 { std::bitset<65> fM; ClassDef(CB65, 2) };
struct CB128 { std::bitset<128> fM; ClassDef(CB128, 2) };
struct CUF { std::unique_ptr<float> fM; ClassDef(CUF, 2) };
struct CUL { std::unique_ptr<Long64_t> fM; ClassDef(CUL, 2) };
struct CUIn { std::unique_ptr<Inner> fM; ClassDef(CUIn, 2) };
struct CUS { std::unique_ptr<std::string> fM; ClassDef(CUS, 2) };
struct CUV { std::unique_ptr<std::vector<float> > fM; ClassDef(CUV, 2) };
struct CUVV { std::unique_ptr<std::vector<std::vector<int> > > fM; ClassDef(CUVV, 2) };
struct CUP { std::unique_ptr<std::pair<int,float> > fM; ClassDef(CUP, 2) };
struct CUB { std::unique_ptr<bool> fM; ClassDef(CUB, 2) };
struct COI { std::optional<int> fM; ClassDef(COI, 2) };
struct COL { std::optional<Long64_t> fM; ClassDef(COL, 2) };
struct COIn { std::optional<Inner> fM; ClassDef(COIn, 2) };
struct COS { std::optional<std::string> fM; ClassDef(COS, 2) };
struct COV { std::optional<std::vector<float> > fM; ClassDef(COV, 2) };
struct COB { std::optional<bool> fM; ClassDef(COB, 2) };
struct CMix { Int_t fA; std::atomic<Int_t> fB; std::bitset<12> fC; std::unique_ptr<Inner> fD; std::unique_ptr<float> fE; Float_t fF; ClassDef(CMix, 7) };
struct CArr { std::atomic<Int_t> fA[3]; ClassDef(CArr, 1) };
struct Hit : public TObject { int fId; ClassDef(Hit, 1) };
struct D1 { std::unique_ptr<Hit> fM; ClassDef(D1, 2) };
struct D2 { std::unique_ptr<std::map<int,float> > fM; ClassDef(D2, 2) };
struct D3 { std::unique_ptr<std::set<int> > fM; ClassDef(D3, 2) };
struct D4 { std::optional<std::pair<int,float> > fM; ClassDef(D4, 2) };
struct D5 : public TObject { std::atomic<int> fA; std::bitset<3> fB; ClassDef(D5, 4) };
struct D6 { std::bitset<8> fB[2]; ClassDef(D6, 1) };
struct D7 { std::unique_ptr<std::string> fS; std::unique_ptr<std::vector<std::string> > fV; ClassDef(D7, 1) };

static void one(const char *name)
{
   TClass *c = TClass::GetClass(name);
   printf("CLASS %s version %d checksum 0x%08x\n", name, c->GetClassVersion(), c->GetCheckSum());
   TIter members(c->GetListOfDataMembers());
   TDataMember *m;
   while ((m = (TDataMember *)members()))
      if (strcmp(m->GetName(), "fgIsA") != 0)
         printf("  MEMBER %s hashed as '%s'\n", m->GetName(), m->GetTrueTypeName());
   TStreamerInfo *info = (TStreamerInfo *)c->GetStreamerInfo();
   TIter next(info->GetElements());
   TStreamerElement *e;
   while ((e = (TStreamerElement *)next()))
      printf("  ELEMENT %s %s type %d '%s' size %d\n", e->ClassName(), e->GetName(), e->GetType(), e->GetTypeName(),
             e->GetSize());
}

void root_record_checksums()
{
   const char *classes[] = {"CAB", "CAC", "CAUC", "CAS", "CAUS", "CAI", "CAUI", "CAL", "CAUL", "CAF", "CAD", "CAI32", "CAI64", "CAI8", "CB1", "CB64", "CB65", "CB128", "CUF", "CUL", "CUIn", "CUS", "CUV", "CUVV", "CUP", "CUB", "COI", "COL", "COIn", "COS", "COV", "COB", "CMix", "CArr", "D1", "D2", "D3", "D4", "D5", "D6", "D7"};
   for (unsigned i = 0; i < sizeof(classes) / sizeof(classes[0]); ++i)
      one(classes[i]);
}
