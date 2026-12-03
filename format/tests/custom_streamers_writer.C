// Objects whose classes have hand-written Streamers (spec A.2), for verify_custom_streamers.py.
//    root -l -b -q 'format/tests/custom_streamers_writer.C("out.root")'
#include <TCanvas.h>
#include <TFile.h>
#include <TH1F.h>
#include <TLegend.h>
#include <TMatrixDSym.h>
#include <TMatrixFSym.h>
#include <TPad.h>
#include <TSpline.h>
#include <TGraph.h>
#include <TH2Poly.h>
#include <TPie.h>
#include <cstdio>

void custom_streamers_writer(const char *fname)
{
   TFile f(fname, "RECREATE");
   TMatrixDSym md(4);
   for (int i = 0; i < 4; ++i)
      for (int j = 0; j <= i; ++j)
         md(i, j) = md(j, i) = 10 * i + j + 0.5;
   f.WriteObject(&md, "msym_d");
   TMatrixFSym mf(3);
   for (int i = 0; i < 3; ++i)
      for (int j = 0; j <= i; ++j)
         mf(i, j) = mf(j, i) = 1.25f * (i + 1) * (j + 2);
   f.WriteObject(&mf, "msym_f");
   TMatrixDSym big(40); // above kSizeMax: elements on the heap
   for (int i = 0; i < 40; ++i)
      for (int j = 0; j <= i; ++j)
         big(i, j) = big(j, i) = i - j;
   f.WriteObject(&big, "msym_big");

   // A canvas with two sub-pads, a histogram, a legend and a graph.
   TCanvas c("canvas2", "two pads", 600, 400);
   c.Divide(2, 1);
   c.cd(1);
   auto *h = new TH1F("hc", "in pad 1", 10, 0, 10);
   h->FillRandom("gaus", 100);
   h->Draw();
   auto *leg = new TLegend(0.6, 0.6, 0.9, 0.9);
   leg->AddEntry(h, "hist", "l");
   leg->Draw();
   c.cd(2);
   double x[5] = {1, 2, 3, 4, 5}, y[5] = {2, 4, 3, 5, 1};
   auto *g = new TGraph(5, x, y);
   g->Draw("AL");
   c.Write();

   // TStreamerLoop members with several elements.
   TSpline3 s3("sp3", x, y, 5);
   s3.Write("sp3");
   TSpline5 s5("sp5", x, y, 5);
   s5.Write("sp5");
   TH2Poly hp("hpoly", "poly", 0, 4, 0, 4);
   hp.AddBin(0, 0, 1, 1);
   hp.AddBin(1, 1, 3, 3);
   hp.Fill(0.5, 0.5, 2);
   hp.Fill(2, 2, 5);
   hp.Write();
   float vals[4] = {1, 2, 3, 4};
   TPie pie("pie2", "pie", 4, vals);
   pie.Write();
   f.Close();
}

void custom_streamers_dump(const char *fname)
{
   TFile f(fname);
   for (const char *n : {"msym_d", "msym_f", "msym_big"}) {
      auto *k = f.GetKey(n);
      auto *o = k->ReadObj();
      if (auto *md = dynamic_cast<TMatrixDSym *>(o)) {
         printf("MATRIX %s %d", n, md->GetNrows());
         for (int i = 0; i < md->GetNrows(); ++i)
            for (int j = 0; j < md->GetNcols(); ++j)
               printf(" %g", (*md)(i, j));
         printf("\n");
      } else if (auto *mf = dynamic_cast<TMatrixFSym *>(o)) {
         printf("MATRIX %s %d", n, mf->GetNrows());
         for (int i = 0; i < mf->GetNrows(); ++i)
            for (int j = 0; j < mf->GetNcols(); ++j)
               printf(" %g", (*mf)(i, j));
         printf("\n");
      }
   }
   auto *c = f.Get<TCanvas>("canvas2");
   printf("CANVAS %s %d %d %d\n", c->GetName(), c->GetWw(), c->GetWh(), c->GetListOfPrimitives()->GetSize());
   auto *p1 = (TPad *)c->GetListOfPrimitives()->At(0);
   printf("PAD1 %s %d\n", p1->GetName(), p1->GetListOfPrimitives()->GetSize());
   auto *s3 = f.Get<TSpline3>("sp3");
   printf("SPLINE3 %d %g\n", s3->GetNp(), s3->Eval(2.5));
   auto *hp = f.Get<TH2Poly>("hpoly");
   printf("POLY %d %g %g\n", hp->GetNumberOfBins(), hp->GetBinContent(1), hp->GetBinContent(2));
   auto *pie = f.Get<TPie>("pie2");
   printf("PIE %d %g\n", pie->GetEntries(), pie->GetEntryVal(3));
}
