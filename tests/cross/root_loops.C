// tests/data/root_loops.root: classes with an array of objects (type code
// 501, kStreamLoop): TH2Poly, whose cells are lists, TSpline3 and TSpline5,
// whose polynomials are objects. Made with ROOT 6.40:
//
//   cd crates/rhizoid-io/tests/data
//   root -l -b -q ../../../../tests/cross/root_loops.C

#include <TFile.h>
#include <TH2Poly.h>
#include <TSpline.h>

void root_loops() {
   TFile f("root_loops.root", "RECREATE");
   TH2Poly poly("poly", "poly", 4, 0, 10, 4, 0, 10);
   poly.AddBin(0, 0, 1, 1);
   poly.AddBin(1, 1, 3, 4);
   double px[] = {5, 6, 7}, py[] = {5, 7, 5};
   poly.AddBin(3, px, py);
   poly.Fill(0.5, 0.5);
   poly.Fill(2, 2, 3);
   poly.Write();
   double x[] = {0, 1, 2, 3}, y[] = {0, 1, 4, 9};
   TSpline3 s3("s3", x, y, 4);
   s3.Write("s3");
   TSpline5 s5("s5", x, y, 4);
   s5.Write("s5");
   f.Close();
}
