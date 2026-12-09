// Classes of one std::atomic, std::bitset, std::unique_ptr or std::optional
// member (and a few of several), and of collections, pairs, tuples, arrays,
// optional values and pointers of these and of std::variant (N*), compiled with ROOT's dictionary (ACLiC):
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
#include <tuple>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <variant>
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

// Collections of these: rootcling makes no dictionary of a collection of
// items it cannot copy, as stored (a std::unique_ptr item as a pointer):
// std::vector<std::atomic<int> >, std::vector<std::pair<int,
// std::unique_ptr<Inner> > >, std::vector<std::optional<std::unique_ptr<
// Inner> > >; nor of an array of std::unique_ptr (std::unique_ptr<Inner>
// fM[2]). It does of an array of collections of std::unique_ptr
// (std::vector<std::unique_ptr<Inner> > fM[2]), hashed without the deleter
// ('vector<unique_ptr<Inner> >'): rhizoid gives that no version.
struct N1 { std::vector<std::unique_ptr<Inner> > fM; ClassDef(N1, 2) };
struct N2 { std::vector<std::unique_ptr<float> > fM; ClassDef(N2, 2) };
struct N3 { std::vector<std::unique_ptr<Long64_t> > fM; ClassDef(N3, 2) };
struct N4 { std::vector<std::unique_ptr<bool> > fM; ClassDef(N4, 2) };
struct N5 { std::vector<std::unique_ptr<Hit> > fM; ClassDef(N5, 2) };
struct N6 { std::vector<std::unique_ptr<std::string> > fM; ClassDef(N6, 2) };
struct N7 { std::vector<std::unique_ptr<std::vector<int> > > fM; ClassDef(N7, 2) };
struct N8 { std::vector<std::unique_ptr<std::unique_ptr<Inner> > > fM; ClassDef(N8, 2) };
struct N9 { std::vector<std::vector<std::unique_ptr<float> > > fM; ClassDef(N9, 2) };
struct N10 { std::vector<std::bitset<8> > fM; ClassDef(N10, 2) };
struct N11 { std::vector<std::optional<int> > fM; ClassDef(N11, 2) };
struct N12 { std::vector<std::variant<int, float> > fM; ClassDef(N12, 2) };
struct N13 { std::vector<std::unique_ptr<std::variant<int, float> > > fM; ClassDef(N13, 2) };
struct N14 { std::set<std::unique_ptr<float> > fM; ClassDef(N14, 2) };
struct N15 { std::set<std::optional<int> > fM; ClassDef(N15, 2) };
struct N16 { std::unordered_set<std::optional<int> > fM; ClassDef(N16, 2) };
struct N17 { std::map<int, std::unique_ptr<Inner> > fM; ClassDef(N17, 2) };
struct N18 { std::map<std::string, std::unique_ptr<std::string> > fM; ClassDef(N18, 2) };
struct N19 { std::map<int, std::bitset<4> > fM; ClassDef(N19, 2) };
struct N20 { std::unordered_map<int, std::optional<float> > fM; ClassDef(N20, 2) };
// Pairs and tuples of these.
struct N21 { std::pair<int, std::unique_ptr<Inner> > fM; ClassDef(N21, 2) };
struct N22 { std::pair<std::unique_ptr<float>, int> fM; ClassDef(N22, 2) };
struct N23 { std::pair<std::optional<int>, std::bitset<3> > fM; ClassDef(N23, 2) };
struct N24 { std::tuple<int, std::optional<float>, std::bitset<3> > fM; ClassDef(N24, 2) };
struct N25 { std::tuple<int, float, std::unique_ptr<Inner> > fM; ClassDef(N25, 2) };
// Arrays of these.
struct N26 { std::atomic<bool> fA[2]; std::atomic<double> fB[2]; std::bitset<70> fC[3]; ClassDef(N26, 2) };
struct N27 { std::optional<int> fM[2]; ClassDef(N27, 2) };
struct N28 { std::variant<int, float> fM[2]; ClassDef(N28, 2) };
struct N29 { std::optional<std::string> fM[2]; std::optional<std::bitset<3> > fN; ClassDef(N29, 2) };
// Optional values and pointers of these, and of a std::variant.
struct N30 { std::optional<std::unique_ptr<Inner> > fM; ClassDef(N30, 2) };
struct N31 { std::optional<std::bitset<8> > fM; ClassDef(N31, 2) };
struct N32 { std::optional<std::atomic<int> > fM; ClassDef(N32, 2) };
struct N33 { std::optional<std::optional<int> > fM; ClassDef(N33, 2) };
struct N34 { std::optional<std::variant<int, float> > fM; ClassDef(N34, 2) };
struct N35 { std::optional<std::vector<std::unique_ptr<Inner> > > fM; ClassDef(N35, 2) };
struct N36 { std::unique_ptr<std::optional<int> > fM; ClassDef(N36, 2) };
struct N37 { std::unique_ptr<std::bitset<8> > fM; ClassDef(N37, 2) };
struct N38 { std::unique_ptr<std::atomic<int> > fM; ClassDef(N38, 2) };
struct N39 { std::unique_ptr<std::unique_ptr<Inner> > fM; ClassDef(N39, 2) };
struct N40 { std::unique_ptr<std::variant<int, float> > fM; ClassDef(N40, 2) };
struct N41 { std::unique_ptr<std::vector<std::unique_ptr<Inner> > > fM; ClassDef(N41, 2) };
struct N42 { std::unique_ptr<std::tuple<int, float, double> > fM; ClassDef(N42, 2) };
struct N43 { std::variant<int, float> fM; ClassDef(N43, 2) };
// A collection of std::atomic behind a pointer or in an optional value,
// which rootcling makes no collection proxy for; arrays of collections and
// of pairs.
struct N44 { std::unique_ptr<std::vector<std::atomic<int> > > fM; ClassDef(N44, 2) };
struct N45 { std::optional<std::vector<std::atomic<int> > > fM; ClassDef(N45, 2) };
struct N46 { std::vector<std::bitset<8> > fM[2]; ClassDef(N46, 2) };
struct N47 { std::pair<std::optional<int>, int> fM[2]; ClassDef(N47, 2) };
struct N48 { std::map<int, std::optional<float> > fM[2]; ClassDef(N48, 2) };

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
   while ((e = (TStreamerElement *)next())) {
      printf("  ELEMENT %s %s type %d '%s' size %d", e->ClassName(), e->GetName(), e->GetType(), e->GetTypeName(),
             e->GetSize());
      if (e->GetArrayLength())
         printf(" length %d", e->GetArrayLength());
      if (e->IsA() == TStreamerSTL::Class())
         printf(" stl %d of %d", ((TStreamerSTL *)e)->GetSTLtype(), ((TStreamerSTL *)e)->GetCtype());
      printf("\n");
   }
}

void root_record_checksums()
{
   const char *classes[] = {"CAB", "CAC", "CAUC", "CAS", "CAUS", "CAI", "CAUI", "CAL", "CAUL", "CAF", "CAD", "CAI32", "CAI64", "CAI8", "CB1", "CB64", "CB65", "CB128", "CUF", "CUL", "CUIn", "CUS", "CUV", "CUVV", "CUP", "CUB", "COI", "COL", "COIn", "COS", "COV", "COB", "CMix", "CArr", "D1", "D2", "D3", "D4", "D5", "D6", "D7"};
   char name[8];
   for (unsigned i = 0; i < sizeof(classes) / sizeof(classes[0]); ++i)
      one(classes[i]);
   for (int i = 1; i <= 48; ++i) {
      snprintf(name, sizeof(name), "N%d", i);
      one(name);
   }
}
