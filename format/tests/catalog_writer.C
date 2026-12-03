// Writes one file containing representative objects of the common ROOT families, then dumps, as JSON lines,
// (1) every key and (2) every TStreamerInfo stored in the file, with the TClass properties a reader needs.
// Used by gen_object_catalog.py; run on its own with:
//    root -l -b -q 'format/tests/catalog_writer.C("format/tests/build/catalog.root","format/tests/build/catalog.jsonl")'

#include <TFile.h>
#include <TTree.h>
#include <TNtuple.h>
#include <TNtupleD.h>
#include <TH1.h>
#include <TH2.h>
#include <TH3.h>
#include <TProfile.h>
#include <TProfile2D.h>
#include <TProfile3D.h>
#include <THnSparse.h>
#include <THStack.h>
#include <TEfficiency.h>
#include <TGraph.h>
#include <TGraphErrors.h>
#include <TGraphAsymmErrors.h>
#include <TGraph2D.h>
#include <TGraph2DErrors.h>
#include <TMultiGraph.h>
#include <TF1.h>
#include <TF2.h>
#include <TFormula.h>
#include <TCanvas.h>
#include <TLegend.h>
#include <TLatex.h>
#include <TPaveText.h>
#include <TList.h>
#include <THashList.h>
#include <TObjArray.h>
#include <TClonesArray.h>
#include <TMap.h>
#include <TObjString.h>
#include <TNamed.h>
#include <TParameter.h>
#include <TMacro.h>
#include <TDatime.h>
#include <TArrayD.h>
#include <TArrayI.h>
#include <TBits.h>
#include <TVectorD.h>
#include <TMatrixD.h>
#include <TClass.h>
#include <TKey.h>
#include <TStreamerInfo.h>
#include <TStreamerElement.h>
#include <TRandom3.h>
#include <TROOT.h>
#include <RooWorkspace.h>
#include <TH2Poly.h>
#include <TProfile2Poly.h>
#include <THn.h>
#include <TGraphMultiErrors.h>
#include <TGraphBentErrors.h>
#include <TGraphPolar.h>
#include <TScatter.h>
#include <TKDE.h>
#include <TF3.h>
#include <TF12.h>
#include <TSpline.h>
#include <TFitResult.h>
#include <TCutG.h>
#include <TPolyLine.h>
#include <TPolyMarker.h>
#include <TEllipse.h>
#include <TArrow.h>
#include <TLine.h>
#include <TBox.h>
#include <TMarker.h>
#include <TText.h>
#include <TPie.h>
#include <TStyle.h>
#include <TColor.h>
#include <TEntryList.h>
#include <TEventList.h>
#include <TVector2.h>
#include <TVector3.h>
#include <TLorentzVector.h>
#include <TRotation.h>
#include <Math/Vector4D.h>
#include <TRef.h>
#include <TRefArray.h>
#include <TExec.h>
#include <TGeoManager.h>
#include <TGeoMaterial.h>
#include <TGeoMedium.h>
#include <TGeoVolume.h>
#include <RooRealVar.h>
#include <RooDataSet.h>
#include <RooDataHist.h>
#include <RooGaussian.h>
#include <RooFitResult.h>
#include <RooArgSet.h>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <fstream>
#include <string>
#include <vector>

namespace {
std::string esc(const std::string &s)
{
   std::string o;
   for (char c : s) {
      if (c == '"' || c == '\\')
         o += '\\';
      if (c == '\n') {
         o += "\\n";
         continue;
      }
      o += c;
   }
   return o;
}
} // namespace

void catalog_writer(const char *fname, const char *jsonname)
{
   TRandom3 r(1);
   {
      TFile f(fname, "RECREATE");
      // Histograms
      TH1C h1c("h1c", "TH1C", 10, 0, 1); h1c.Fill(0.5);
      TH1S h1s("h1s", "TH1S", 10, 0, 1); h1s.Fill(0.5);
      TH1I h1i("h1i", "TH1I", 10, 0, 1); h1i.Fill(0.5);
      TH1F h1f("h1f", "TH1F", 10, 0, 1); h1f.Fill(0.5);
      TH1D h1d("h1d", "TH1D", 10, 0, 1); h1d.Fill(0.5);
      Double_t edges[4] = {0, 0.1, 0.5, 1};
      TH1D h1v("h1v", "TH1D variable bins", 3, edges); h1v.Fill(0.3);
      TH2F h2f("h2f", "TH2F", 5, 0, 1, 5, 0, 1); h2f.Fill(0.5, 0.5);
      TH2D h2d("h2d", "TH2D", 5, 0, 1, 5, 0, 1); h2d.Fill(0.5, 0.5);
      TH3F h3f("h3f", "TH3F", 3, 0, 1, 3, 0, 1, 3, 0, 1); h3f.Fill(0.5, 0.5, 0.5);
      TH3D h3d("h3d", "TH3D", 3, 0, 1, 3, 0, 1, 3, 0, 1); h3d.Fill(0.5, 0.5, 0.5);
      TProfile prof("prof", "TProfile", 5, 0, 1); prof.Fill(0.5, 2.);
      TProfile2D prof2("prof2", "TProfile2D", 3, 0, 1, 3, 0, 1); prof2.Fill(0.5, 0.5, 2.);
      TProfile3D prof3("prof3", "TProfile3D", 2, 0, 1, 2, 0, 1, 2, 0, 1); prof3.Fill(0.5, 0.5, 0.5, 2.);
      Int_t bins[2] = {4, 4};
      Double_t xmin[2] = {0, 0}, xmax[2] = {1, 1};
      THnSparseD hs("hsparse", "THnSparseD", 2, bins, xmin, xmax);
      Double_t pt[2] = {0.5, 0.5};
      hs.Fill(pt);
      f.WriteObject(&hs, "hsparse");
      THStack stack("stack", "THStack");
      stack.Add((TH1 *)h1f.Clone("h1f_in_stack"));
      stack.Write();
      TEfficiency eff("eff", "TEfficiency", 5, 0, 1);
      eff.Fill(true, 0.5);
      eff.Write();
      // Graphs
      TGraph g(3); for (int i = 0; i < 3; ++i) g.SetPoint(i, i, i * i); g.Write("graph");
      TGraphErrors ge(3); for (int i = 0; i < 3; ++i) { ge.SetPoint(i, i, i); ge.SetPointError(i, .1, .1); } ge.Write("graph_errors");
      TGraphAsymmErrors ga(2); ga.SetPoint(0, 1, 1); ga.SetPointError(0, .1, .2, .3, .4); ga.Write("graph_asymm");
      TGraph2D g2(3); for (int i = 0; i < 3; ++i) g2.SetPoint(i, i, i + 1, i + 2); g2.SetName("graph2d"); g2.Write();
      TGraph2DErrors g2e(2); g2e.SetPoint(0, 1, 2, 3); g2e.SetPointError(0, .1, .1, .1); g2e.SetName("graph2d_errors"); g2e.Write();
      TMultiGraph mg("multigraph", "TMultiGraph"); mg.Add((TGraph *)g.Clone()); mg.Write();
      // Functions
      TF1 f1("f1", "gaus", -3, 3); f1.SetParameters(1, 0, 1); f1.Write();
      TF2 f2("f2", "x*y", 0, 1, 0, 1); f2.Write();
      TFormula form("formula", "[0]+[1]*x"); form.Write();
      // Graphics
      TCanvas c("canvas", "TCanvas", 300, 200); h1f.Draw();
      TLegend leg(0.1, 0.1, 0.3, 0.3); leg.AddEntry(&h1f, "entry", "l"); leg.Draw();
      TLatex lat(0.5, 0.5, "#alpha"); lat.Draw();
      c.Write();
      TPaveText pave(0, 0, 1, 1); pave.AddText("text"); pave.Write("pavetext");
      // Containers
      TList list; list.SetName("list"); list.Add(new TObjString("a")); list.Add(new TNamed("n", "t")); f.WriteObject(&list, "list"); list.Delete();
      THashList hlist; hlist.Add(new TObjString("b")); f.WriteObject(&hlist, "hashlist"); hlist.Delete();
      TObjArray oarr; oarr.Add(new TObjString("c")); f.WriteObject(&oarr, "objarray"); oarr.Delete();
      TClonesArray clones("TObjString", 2); new (clones[0]) TObjString("d"); new (clones[1]) TObjString("e");
      f.WriteObject(&clones, "clonesarray");
      TMap map; map.Add(new TObjString("key"), new TObjString("value")); f.WriteObject(&map, "map"); map.DeleteAll();
      // Metadata and small objects
      TObjString s("string"); f.WriteObject(&s, "objstring");
      TNamed named("named", "title"); named.Write();
      TParameter<int> pi("param_int", 7); pi.Write();
      TParameter<double> pd("param_double", 2.5); pd.Write();
      TParameter<Long64_t> pl("param_long64", 1234567890123LL); pl.Write();
      TMacro mac("macro", "TMacro"); mac.AddLine("void macro(){}"); mac.Write();
      TDatime dt(2026, 1, 1, 0, 0, 0); f.WriteObjectAny(&dt, "TDatime", "datime");
      TArrayD arrd(3); arrd[1] = 1.5; f.WriteObjectAny(&arrd, "TArrayD", "array_d");
      TArrayI arri(2); arri[0] = 4; f.WriteObjectAny(&arri, "TArrayI", "array_i");
      TBits bits(16); bits.SetBitNumber(3); f.WriteObject(&bits, "bits");
      TVectorD vec(3); vec[2] = 3.; f.WriteObject(&vec, "vector_d");
      TMatrixD mat(2, 2); mat(1, 1) = 4.; f.WriteObject(&mat, "matrix_d");
      // Trees
      TTree t("tree", "branch kinds");
      Int_t n = 0; Float_t arr[10]; Double_t dbl = 0; Char_t str[16]; Bool_t flag = false;
      std::vector<float> vf; std::vector<std::vector<float>> vvf; std::string sstr;
      t.Branch("n", &n, "n/I");
      t.Branch("arr", arr, "arr[n]/F");
      t.Branch("leaflist", &dbl, "d/D");
      t.Branch("cstr", str, "cstr/C");
      t.Branch("flag", &flag, "flag/O");
      t.Branch("vf", &vf);
      t.Branch("vvf", &vvf);
      t.Branch("sstr", &sstr);
      TClonesArray *tca = new TClonesArray("TObjString", 4);
      t.Branch("clones", &tca);
      for (int i = 0; i < 20; ++i) {
         n = i % 5; for (int k = 0; k < n; ++k) arr[k] = k; dbl = i; snprintf(str, 16, "s%d", i); flag = i % 2;
         vf.assign(n, 1.f); vvf.assign(2, vf); sstr = str;
         tca->Clear(); for (int k = 0; k < n; ++k) new ((*tca)[k]) TObjString("x");
         t.Fill();
      }
      t.Write();
      delete tca;
      TNtuple nt("ntuple", "TNtuple", "a:b"); nt.Fill(1, 2); nt.Write();
      TNtupleD ntd("ntupled", "TNtupleD", "a:b"); ntd.Fill(1, 2); ntd.Write();
      // ---------------------------------------------------------------- catalogue extension (more families)
      {
         TH2Poly hp("h2poly", "TH2Poly", 0, 1, 0, 1);
         hp.AddBin(0, 0, 0.5, 0.5);
         hp.AddBin(0.5, 0.5, 1, 1);
         hp.Fill(0.2, 0.2);
         hp.Write();
         TProfile2Poly pp("prof2poly", "TProfile2Poly", 0, 1, 0, 1);
         pp.AddBin(0, 0, 1, 1);
         pp.Fill(0.5, 0.5, 3.);
         pp.Write();
         Int_t nb[2] = {3, 3};
         Double_t lo[2] = {0, 0}, up[2] = {1, 1}, pt2[2] = {0.5, 0.5};
         THnD hn("thnd", "THnD", 2, nb, lo, up);
         hn.Fill(pt2);
         f.WriteObject(&hn, "thnd");
         TGraphMultiErrors gme("graph_multierrors", "TGraphMultiErrors", 2, 2);
         gme.SetPoint(0, 1, 2);
         gme.Write();
         TGraphBentErrors gbe(1);
         gbe.SetPoint(0, 1, 1);
         gbe.Write("graph_bent");
         Double_t th[3] = {0, 1, 2}, rr[3] = {1, 2, 3};
         TGraphPolar gp(3, th, rr);
         gp.Write("graph_polar");
         Double_t sx[3] = {1, 2, 3}, sy[3] = {3, 2, 1}, sc[3] = {1, 1, 1}, ss[3] = {1, 2, 3};
         TScatter sc3(3, sx, sy, sc, ss);
         sc3.Write("scatter");
         Double_t kd[50];
         for (int i = 0; i < 50; ++i) kd[i] = r.Gaus();
         TKDE kde(50, kd, -3, 3, "", 1.0);
         kde.Write("kde");
         TF3 f3("f3", "x*y*z", 0, 1, 0, 1, 0, 1);
         f3.Write();
         TF2 f2b("f2b", "x+y", 0, 1, 0, 1);
         TF12 f12("f12", &f2b, 0.5, "x");
         f12.Write();
         TGraph gs(5);
         for (int i = 0; i < 5; ++i) gs.SetPoint(i, i, i * i);
         TSpline3 sp3("spline3", &gs);
         sp3.Write();
         TSpline5 sp5("spline5", &gs);
         sp5.Write();
         TH1D hfit("hfit", "fit", 40, -4, 4);
         for (int i = 0; i < 2000; ++i) hfit.Fill(r.Gaus());
         TFitResultPtr res = hfit.Fit("gaus", "QSN0");
         res->Write("fitresult");
         hfit.SetDirectory(nullptr);
         Double_t cx[4] = {0, 1, 1, 0}, cy[4] = {0, 0, 1, 0};
         TCutG cut("cutg", 4, cx, cy);
         cut.Write();
         TPolyLine pl(4, cx, cy);
         pl.Write("polyline");
         TPolyMarker pm(4, cx, cy);
         pm.Write("polymarker");
         TEllipse el(0.5, 0.5, 0.1);
         el.Write("ellipse");
         TArrow ar(0, 0, 1, 1);
         ar.Write("arrow");
         TLine ln(0, 0, 1, 1);
         ln.Write("line");
         TBox bx(0, 0, 1, 1);
         bx.Write("box");
         TMarker mk(0.5, 0.5, 20);
         mk.Write("marker");
         TText tx(0.5, 0.5, "text");
         tx.Write("text");
         Double_t pv[3] = {1, 2, 3};
         TPie pie("pie", "TPie", 3, pv);
         pie.Write();
         TStyle st("mystyle", "a style");
         st.Write();
         TColor col(1234, 0.1f, 0.2f, 0.3f);
         col.Write("color");
         TEntryList elist("entrylist", "TEntryList");
         elist.Enter(3);
         elist.Enter(7);
         elist.Write();
         TEventList evl("eventlist", "TEventList");
         evl.Enter(5);
         evl.Write();
         TVector2 v2(1, 2);
         v2.Write("vector2");
         TVector3 v3(1, 2, 3);
         v3.Write("vector3");
         TLorentzVector lv(1, 2, 3, 4);
         lv.Write("lorentz");
         TRotation rot;
         rot.RotateZ(0.5);
         rot.Write("rotation");
         ROOT::Math::PxPyPzEVector mv(1, 2, 3, 4);
         f.WriteObjectAny(&mv, "ROOT::Math::LorentzVector<ROOT::Math::PxPyPzE4D<double> >", "math_lorentz");
         std::vector<double> vd = {1.5, 2.5};
         f.WriteObjectAny(&vd, "vector<double>", "std_vector");
         std::map<std::string, int> ms = {{"a", 1}, {"b", 2}};
         f.WriteObjectAny(&ms, "map<string,int>", "std_map");
         TObjString target("referenced");
         target.Write("ref_target");
         TRef tref(&target);
         f.WriteObject(&tref, "tref");
         TRefArray tra;
         tra.Add(&target);
         f.WriteObject(&tra, "trefarray");
         TExec ex("exec", "printf(\"hi\\n\")");
         ex.Write();
         auto *geom = new TGeoManager("geometry", "a small geometry");
         auto *mat = new TGeoMaterial("Vacuum", 0, 0, 0);
         auto *med = new TGeoMedium("Vacuum", 1, mat);
         auto *top = geom->MakeBox("TOP", med, 10, 10, 10);
         geom->SetTopVolume(top);
         auto *box = geom->MakeBox("BOX", med, 1, 2, 3);
         top->AddNode(box, 1);
         geom->CloseGeometry();
         geom->Write("geometry");
         RooRealVar rx("rx", "rx", -5, 5);
         RooRealVar rm("rm", "rm", 0, -1, 1), rs("rs", "rs", 1, 0.1, 3);
         RooGaussian rg("rg", "rg", rx, rm, rs);
         std::unique_ptr<RooDataSet> ds(rg.generate(RooArgSet(rx), 200));
         ds->Write("roo_dataset");
         RooDataHist dh("roo_datahist", "RooDataHist", RooArgSet(rx), *ds);
         dh.Write();
         std::unique_ptr<RooFitResult> fr(rg.fitTo(*ds, RooFit::Save(), RooFit::PrintLevel(-1)));
         fr->Write("roo_fitresult");
      }
      // Directory
      auto *sub = f.mkdir("subdir");
      sub->cd();
      TObjString insub("in subdir"); insub.Write("insub");
      f.cd();
      // RooFit
      RooWorkspace w("workspace");
      w.factory("Gaussian::g(x[-5,5],m[0],s[1])");
      w.Write();
      // RNTuple anchor (Append: written through TFile, so other keys stay small-form)
      {
         auto model = ROOT::RNTupleModel::Create();
         *model->MakeField<float>("pt") = 1.f;
         auto wr = ROOT::RNTupleWriter::Append(std::move(model), "rntuple", f);
         wr->Fill();
      }
      h1c.SetDirectory(nullptr); h1s.SetDirectory(nullptr); h1i.SetDirectory(nullptr); h1f.SetDirectory(nullptr);
      h1d.SetDirectory(nullptr); h1v.SetDirectory(nullptr); h2f.SetDirectory(nullptr); h2d.SetDirectory(nullptr);
      h3f.SetDirectory(nullptr); h3d.SetDirectory(nullptr); prof.SetDirectory(nullptr); prof2.SetDirectory(nullptr);
      prof3.SetDirectory(nullptr); t.SetDirectory(nullptr); nt.SetDirectory(nullptr); ntd.SetDirectory(nullptr);
      // Write the histograms explicitly once (they were only registered so far).
      for (TH1 *h : std::vector<TH1 *>{&h1c, &h1s, &h1i, &h1f, &h1d, &h1v, &h2f, &h2d, &h3f, &h3d, &prof, &prof2, &prof3})
         h->Write();
   }

   std::ofstream out(jsonname);
   TFile f(fname);
   std::vector<std::pair<std::string, TDirectory *>> dirs = {{"", &f}, {"subdir/", f.GetDirectory("subdir")}};
   for (auto &[prefix, d] : dirs) {
      for (auto *o : *d->GetListOfKeys()) {
         auto *k = static_cast<TKey *>(o);
         out << "{\"kind\":\"key\",\"name\":\"" << prefix << k->GetName() << "\",\"cycle\":" << k->GetCycle()
             << ",\"class\":\"" << k->GetClassName() << "\",\"seek\":" << k->GetSeekKey() << "}\n";
      }
   }
   std::unique_ptr<TList> infos(f.GetStreamerInfoList());
   for (auto *o : *infos) {
      auto *si = dynamic_cast<TStreamerInfo *>(o);
      if (!si)
         continue;
      TClass *cl = TClass::GetClass(si->GetName());
      out << "{\"kind\":\"info\",\"class\":\"" << esc(si->GetName()) << "\",\"version\":" << si->GetClassVersion()
          << ",\"checksum\":" << si->GetCheckSum()
          << ",\"custom_streamer\":" << (cl && cl->HasCustomStreamerMember() ? "true" : "false")
          << ",\"tobject\":" << (cl && cl->IsTObject() ? "true" : "false")
          << ",\"collection_proxy\":" << (cl && cl->GetCollectionProxy() ? "true" : "false") << ",\"elements\":[";
      bool first = true;
      for (auto *eo : *si->GetElements()) {
         auto *e = static_cast<TStreamerElement *>(eo);
         out << (first ? "" : ",") << "[\"" << esc(e->GetName()) << "\"," << e->GetType() << ",\""
             << esc(e->GetTypeName()) << "\",\"" << e->IsA()->GetName() << "\"]";
         first = false;
      }
      out << "]}\n";
   }
}
