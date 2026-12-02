// Symmetric matrices of 3 by 3, of doubles and of floats, every element of
// the upper triangle another: what TMatrixTSym's own streamer writes.
// Writes crates/rhizoid-io/tests/data/root_symmetric.root:
//
//   root -l -b -q 'tests/cross/root_symmetric.C("crates/rhizoid-io/tests/data/root_symmetric.root")'

#include <TFile.h>
#include <TMatrixDSym.h>
#include <TMatrixFSym.h>

void root_symmetric(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   TMatrixDSym d(3);
   TMatrixFSym s(3);
   for (int i = 0; i < 3; ++i)
      for (int j = i; j < 3; ++j) {
         d(i, j) = d(j, i) = 10 * (i + 1) + (j + 1);
         s(i, j) = s(j, i) = -(10 * (i + 1) + (j + 1)) - 0.5;
      }
   f.WriteObject(&d, "d");
   f.WriteObject(&s, "f");
   f.Close();
}
