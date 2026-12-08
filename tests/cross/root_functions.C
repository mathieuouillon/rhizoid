// Evaluates every TF1 of a file as ROOT reads it, one fact per line:
// `NAME FIELD VALUE...`, floats exact (%.17g). `eval` is the function at
// five points spread over its range (both ends included), `save` what ROOT
// interpolates from the values saved with it (`TF1::GetSave`) at the same
// points; then its parameters, their names, errors and limits, the number
// of points it is drawn with, and its formula as ROOT made it.
//
//   root -b -q -l 'tests/cross/root_functions.C("file.root")'
//
// Plain C++ (no lambdas, no initializer lists): ROOT 6.34 and later.

#include <TF1.h>
#include <TFile.h>
#include <TFormula.h>
#include <TKey.h>
#include <TSystem.h>

#include <cstdio>

static void dump(TF1 *f)
{
   const char *n = f->GetName();
   double lo = f->GetXmin();
   double hi = f->GetXmax();
   printf("%s eval", n);
   for (int i = 0; i <= 4; ++i)
      printf(" %.17g", f->Eval(lo + i * (hi - lo) / 4));
   printf("\n%s save", n);
   for (int i = 0; i <= 4; ++i) {
      double x = lo + i * (hi - lo) / 4;
      printf(" %.17g", f->GetSave(&x));
   }
   printf("\n%s parameters", n);
   for (int i = 0; i < f->GetNpar(); ++i)
      printf(" %.17g", f->GetParameter(i));
   printf("\n%s parnames", n);
   for (int i = 0; i < f->GetNpar(); ++i)
      printf(" %s", f->GetParName(i));
   printf("\n%s parerrors", n);
   for (int i = 0; i < f->GetNpar(); ++i)
      printf(" %.17g", f->GetParError(i));
   printf("\n%s parlimits", n);
   for (int i = 0; i < f->GetNpar(); ++i) {
      double a = 0, b = 0;
      f->GetParLimits(i, a, b);
      printf(" %.17g %.17g", a, b);
   }
   printf("\n%s npx %d\n", n, f->GetNpx());
   printf("%s title %s\n", n, f->GetTitle());
   printf("%s fit %.17g %d\n", n, f->GetChisquare(), f->GetNDF());
   printf("%s formula %s\n", n, f->GetFormula() ? f->GetFormula()->GetExpFormula().Data() : "");
}

void root_functions(const char *path)
{
   TFile *file = TFile::Open(path);
   if (!file || file->IsZombie()) {
      printf("FILE error cannot-open\n");
      gSystem->Exit(1);
   }
   TIter next(file->GetListOfKeys());
   while (TKey *key = (TKey *)next()) {
      TF1 *f = dynamic_cast<TF1 *>(key->ReadObj());
      if (f)
         dump(f);
   }
}
