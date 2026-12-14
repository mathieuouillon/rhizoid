// Writes, with ROOT itself (6.42 or later: the SoA field of format 1.0.2),
// an RNTuple `nt` of a collection stored from a struct of arrays: `points`,
// of class `SoaPoints` (two `ROOT::RVec<float>`), marked as the SoA layout of
// `SoaPoint` (two floats). On disk it is a `std::vector<SoaPoint>` with the
// field's SoA flag set and the type name `SoaPoints`. Entry e has `id` = e
// and e points, point i at (10 e + i, -i). The fixture of `soa_collections_read`
// in `tests/rntuple.rs`.
//
//   root -b -q -l 'tests/cross/root_ntuple_soa.C("root_ntuple_soa.root")'

#include <ROOT/REntry.hxx>
#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <ROOT/RVec.hxx>
#include <TClass.h>
#include <TDictAttributeMap.h>

#include <memory>
#include <utility>

struct SoaPoints {
   ROOT::RVec<float> fX;
   ROOT::RVec<float> fY;
};

struct SoaPoint {
   float fX;
   float fY;
};

void root_ntuple_soa(const char *path)
{
   // Marked at run time, as ROOT's tutorial ntpl020_soa.C does: a dictionary
   // would say `#pragma link C++ options=rntupleSoARecord(SoaPoint) class SoaPoints+;`.
   TClass *cl = TClass::GetClass("SoaPoints");
   cl->CreateAttributeMap();
   cl->GetAttributeMap()->AddProperty("rntuple.SoARecord", "SoaPoint");

   auto model = ROOT::RNTupleModel::CreateBare();
   model->AddField(ROOT::RFieldBase::Create("id", "std::int32_t").Unwrap());
   model->AddField(ROOT::RFieldBase::Create("points", "SoaPoints").Unwrap());
   ROOT::RNTupleWriteOptions options;
   options.SetCompression(101);
   auto writer = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", path, options);
   auto entry = writer->GetModel().CreateBareEntry();
   for (int e = 0; e < 4; ++e) {
      int id = e;
      SoaPoints points;
      for (int i = 0; i < e; ++i) {
         points.fX.push_back(10.0f * e + i);
         points.fY.push_back(static_cast<float>(-i));
      }
      entry->BindRawPtr("id", &id);
      entry->BindRawPtr("points", &points);
      writer->Fill(*entry);
   }
}
