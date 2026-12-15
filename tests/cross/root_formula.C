// Builds a TF1 of the expression in a text file, as ROOT reads it, and
// says whether ROOT made a function of it: `VALID 1` or `VALID 0`, then
// its formula. ROOT 6.42 crashes on some expressions (a bracket that
// closes nothing), so each is built in a process of its own.
//
//   root -b -q -l 'tests/cross/root_formula.C("expression.txt")'
//
// Plain C++ (no lambdas, no initializer lists): ROOT 6.34 and later.

#include <TF1.h>
#include <TFormula.h>
#include <TString.h>

#include <cstdio>
#include <fstream>
#include <sstream>

void root_formula(const char *path)
{
   std::ifstream in(path);
   std::stringstream text;
   text << in.rdbuf();
   TF1 f("f", text.str().c_str(), -1, 1);
   printf("VALID %d\n", f.IsValid() ? 1 : 0);
   printf("FORMULA %s\n", f.GetFormula() ? f.GetFormula()->GetExpFormula().Data() : "");
}
