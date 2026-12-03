// RNTuples covering the column encodings and field kinds of spec §8.5-8.6, for verify_rntuple.py.
//    root -l -b -q 'format/tests/rntuple_writer.C("out.root")'
#include <ROOT/RField.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleReader.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <TFile.h>

#include <array>
#include <atomic>
#include <bitset>
#include <cstdint>
#include <cstdio>
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <variant>
#include <vector>

#ifdef __ROOTCLING__
#pragma link C++ class std::set<std::int32_t>+;
#pragma link C++ class std::map<std::int32_t, float>+;
#endif

void fill_ntuple(const char *fname, const char *ntname, int compression, const char *mode)
{
   auto model = ROOT::RNTupleModel::Create();
   auto b = model->MakeField<bool>("b");
   auto c = model->MakeField<char>("c");
   auto i8 = model->MakeField<std::int8_t>("i8");
   auto u8 = model->MakeField<std::uint8_t>("u8");
   auto i16 = model->MakeField<std::int16_t>("i16");
   auto u16 = model->MakeField<std::uint16_t>("u16");
   auto i32 = model->MakeField<std::int32_t>("i32");
   auto u32 = model->MakeField<std::uint32_t>("u32");
   auto i64 = model->MakeField<std::int64_t>("i64");
   auto u64 = model->MakeField<std::uint64_t>("u64");
   auto f32 = model->MakeField<float>("f32");
   auto f64 = model->MakeField<double>("f64");
   {
      auto f = std::make_unique<ROOT::RField<float>>("half");
      f->SetHalfPrecision();
      model->AddField(std::move(f));
      auto t = std::make_unique<ROOT::RField<double>>("trunc");
      t->SetTruncated(14);
      model->AddField(std::move(t));
      auto q = std::make_unique<ROOT::RField<float>>("quant");
      q->SetQuantized(20, {-10.f, 10.f});
      model->AddField(std::move(q));
   }
   auto half = model->GetDefaultEntry().GetPtr<float>("half");
   auto trunc = model->GetDefaultEntry().GetPtr<double>("trunc");
   auto quant = model->GetDefaultEntry().GetPtr<float>("quant");
   auto str = model->MakeField<std::string>("str");
   auto vf = model->MakeField<std::vector<float>>("vf");
   auto vvi = model->MakeField<std::vector<std::vector<std::int32_t>>>("vvi");
   auto arr = model->MakeField<std::array<std::int16_t, 3>>("arr");
   auto bits = model->MakeField<std::bitset<20>>("bits");
   auto opt = model->MakeField<std::optional<float>>("opt");
   auto up = model->MakeField<std::unique_ptr<std::int32_t>>("up");
   auto set = model->MakeField<std::set<std::int32_t>>("set");
   auto map = model->MakeField<std::map<std::int32_t, float>>("map");
   auto var = model->MakeField<std::variant<std::int32_t, float, std::string>>("var");
   auto pr = model->MakeField<std::pair<std::int32_t, std::string>>("pr");
   auto at = model->MakeField<std::atomic<std::int32_t>>("at");
   model->AddProjectedField(std::make_unique<ROOT::RField<ROOT::RNTupleCardinality<std::uint32_t>>>("nvf"),
                            [](const std::string &) { return std::string("vf"); });

   ROOT::RNTupleWriteOptions opts;
   opts.SetCompression(compression);
   if (std::string(mode) == "smallpages")
      opts.SetMaxUnzippedPageSize(64);
   TFile file(fname, "UPDATE");
   auto writer = ROOT::RNTupleWriter::Append(std::move(model), ntname, file, opts);
   std::shared_ptr<std::int32_t> late;
   for (int e = 0; e < 60; ++e) {
      if (e == 25) {  // a field added after writing started: deferred columns (spec §8.3)
         auto updater = writer->CreateModelUpdater();
         updater->BeginUpdate();
         late = updater->MakeField<std::int32_t>("late");
         updater->CommitUpdate();
      }
      if (late)
         *late = 1000 + e;
      *b = e % 3 == 0;
      *c = 'a' + e % 26;
      *i8 = -e;
      *u8 = 200 + e % 50;
      *i16 = -300 * e;
      *u16 = 60000 - e;
      *i32 = -100000 * e;
      *u32 = 4000000000u - e;
      *i64 = -10000000000LL * e;
      *u64 = 18000000000000000000ull - e;
      *f32 = 0.5f * e - 7;
      *f64 = 1e-3 * e * e - 1;
      *half = 0.1f * e - 3;
      *trunc = 3.14159265358979 * e - 50;
      *quant = -9.5f + 0.31f * e;
      *opt = std::nullopt;
      if (e % 2)
         *opt = 1.5f * e;
      *str = std::string(e % 7, 'x') + std::to_string(e);
      vf->assign(e % 4, 0.25f * e);
      vvi->clear();
      for (int k = 0; k < e % 3; ++k)
         vvi->push_back(std::vector<std::int32_t>(k + 1, e * 10 + k));
      *arr = {std::int16_t(e), std::int16_t(-e), std::int16_t(2 * e)};
      *bits = std::bitset<20>((e * 2654435761u) & 0xFFFFF);
      *up = nullptr;
      if (e % 3 == 1)
         *up = std::make_unique<std::int32_t>(-e);
      *set = {e, e % 5, 100};
      map->clear();
      for (int k = 0; k < e % 3; ++k)
         (*map)[k * 7] = 0.5f * k + e;
      if (e % 3 == 0)
         *var = std::int32_t(e);
      else if (e % 3 == 1)
         *var = 0.25f * e;
      else
         *var = std::string("v") + std::to_string(e);
      *pr = {e, "p" + std::to_string(e)};
      at->store(7 * e);
      writer->Fill();
      if (e % 20 == 19)
         writer->CommitCluster();  // several clusters
   }
   writer.reset();
}

void rntuple_writer(const char *fname)
{
   { TFile f(fname, "RECREATE"); }
   fill_ntuple(fname, "nt_zstd", 505, "");
   fill_ntuple(fname, "nt_raw", 0, "");
   fill_ntuple(fname, "nt_pages", 101, "smallpages");
}

void rntuple_dump(const char *fname, const char *ntname)
{
   auto reader = ROOT::RNTupleReader::Open(ntname, fname);
   for (ROOT::NTupleSize_t e = 0; e < reader->GetNEntries(); ++e) {
      printf("ENTRY %llu\n", (unsigned long long)e);
      fflush(stdout);
      reader->Show(e);
      fflush(stdout);
   }
}
