// Writes, with ROOT itself, a TF1 of each kind rhizoid builds besides a
// plain formula: each of TFormula's shortcuts alone and in sums, linear
// parts (`++`), a function of sampled points only, a convolution
// (`CONV`), and powers in parentheses beside a comma or a `:`. Each
// formula function is on [-1, 1] with parameters 0.5, 1.5, 2.5, …; its
// key is `k` and its number, its title the expression.
//
// The file is a fixture (tests/data/root_function_kinds.root): rhizoid
// builds the same functions and compares their bytes with ROOT's. It is
// also a source of the class descriptions rhizoid embeds
// (`TF1Convolution`). It is made with ROOT 6.42: the bytes compared are
// those of 6.42's TFormula and of how 6.42 expands the shortcuts. The macro
// runs on 6.34 too, but the fixture is not to be made with it.
//
//   root -b -q -l 'tests/cross/root_function_kinds.C("root_function_kinds.root")'
//
// Plain C++ (no lambdas, no initializer lists): ROOT 6.34 and later.

#include <TF1.h>
#include <TFile.h>
#include <TString.h>

#include <cstdio>

// The function sampled: x squared.
static double square(double *x, double *) { return x[0] * x[0]; }

void root_function_kinds(const char *path)
{
   // No function in ROOT's list of functions has the name of a function
   // in a `CONV`: each key is `k` and a number.
   const char *expressions[] = {
      "gaus", "gausn", "expo", "landau", "landaun", "crystalball", "crystalballn",
      "breitwigner", "pol0", "pol1", "pol2", "pol3", "pol", "pol10", "cheb0", "cheb3",
      "cheb10", "xgaus", "xexpo", "gaus[x]", "gaus(0)", "xpol2", "pol2(1)",
      "gaus(0)+expo(3)", "gaus+pol1(3)", "pol1+gaus(2)", "[0]*x+gaus(1)", "gaus+gaus",
      "gausn(0)+pol1(3)", "2*expo", "[a]*x^2+x**3-(x+1)^0.5", "x - -[0]", "1++x",
      "x++sin(x)++1", "landau(1)*[0]", "pol1(2)+[0]*x+[1]",
      "CONV(expo,gaus)", "CONV(pol1, landau)",
      // Shortcuts of two and three variables, all x: ROOT names the
      // parameters of the gaussians alone (`MeanX`, …, `Rho`), not the
      // others'.
      "gaus[x,x]", "bigaus[x,x]", "gaus[x,x,x]", "expo[x,x]", "landau[x,x]",
      // A power beside a comma or the `:` of `?:`, in parentheses, as
      // ROOT reads it.
      "max((x^3),3.)", "x>0?(x^2):1", "x++(x+1)"};
   const int n = sizeof(expressions) / sizeof(expressions[0]);
   TFile f(path, "RECREATE");
   for (int i = 0; i < n; ++i) {
      TF1 t(TString::Format("k%02d", i), expressions[i], -1, 1);
      for (int p = 0; p < t.GetNpar(); ++p)
         t.SetParameter(p, 0.5 + p);
      t.Write();
   }
   // Sampled only: written as the values of x squared at 5 points.
   TF1 sampled("sampled", square, 0, 2, 0);
   sampled.SetNpx(4);
   sampled.Write();
   f.Close();
}
