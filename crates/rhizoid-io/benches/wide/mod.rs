//! A tree like those of CMS's `NanoAOD`: 169 branches, most of them of the
//! few jets, electrons and muons of each event, whose floats keep few bits
//! of mantissa, and trigger flags that are mostly false.
//!
//! How many objects an event has, and the spread and precision of the
//! values, follow a simulated `NanoAOD` file, so that LZMA has as much to do
//! as there: `website/docs/benchmarks/method.md` has the two side by side.

use std::f64::consts::{PI, TAU};

use rhizoid_io::Root;

/// `SplitMix64`: the same numbers on every run, without a dependency.
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new() -> Self {
        Self(0)
    }

    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        u32::try_from((z ^ (z >> 31)) >> 32).unwrap_or(0)
    }

    /// Evenly between 0 and 1, 0 excluded.
    fn unit(&mut self) -> f64 {
        (f64::from(self.next()) + 1.0) / 4_294_967_296.0
    }

    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    /// How many: `mean` on average, `most` at the most.
    fn count<T: From<u8>>(&mut self, mean: f64, most: u8) -> T {
        let p = mean / f64::from(most);
        T::from((0..most).map(|_| u8::from(self.chance(p))).sum())
    }

    /// One of these, each as likely.
    fn one_of<T: Copy>(&mut self, values: &[T]) -> T {
        values[usize::try_from(self.next()).unwrap_or(0) % values.len()]
    }

    fn below(&mut self, end: i32) -> i32 {
        i32::try_from(self.next() >> 1).unwrap_or(0) % end
    }

    /// The number of another object, below `end`; -1, for none, but with
    /// the chance `p`.
    fn index(&mut self, p: f64, end: i32) -> i32 {
        if self.chance(p) { self.below(end) } else { -1 }
    }

    fn even(&mut self, from: f64, to: f64, bits: u32) -> f32 {
        rounded(from + (to - from) * self.unit(), bits)
    }

    fn bell(&mut self, mean: f64, width: f64, bits: u32) -> f32 {
        let radius = (-2.0 * self.unit().ln()).sqrt();
        let angle = TAU * self.unit();
        rounded(mean + width * radius * angle.cos(), bits)
    }

    /// Ever rarer above `from`, by `mean` on average, as transverse momenta.
    fn falling(&mut self, from: f64, mean: f64, bits: u32) -> f32 {
        rounded(from - mean * self.unit().ln(), bits)
    }

    /// `falling` from 0 with the chance `p`, else 0.
    fn at_times(&mut self, p: f64, mean: f64, bits: u32) -> f32 {
        if self.chance(p) {
            self.falling(0.0, mean, bits)
        } else {
            0.0
        }
    }
}

/// `x` with `bits` bits of mantissa, the others 0, as `NanoAOD` stores it.
fn rounded(x: f64, bits: u32) -> f32 {
    #[expect(clippy::cast_possible_truncation, reason = "to the nearest float")]
    let x = x as f32;
    let last = 1_u32 << (23 - bits);
    f32::from_bits((x.to_bits() + last / 2) & !(last - 1))
}

/// The row type `NanoEvent` and how one is made: for each branch, the method of
/// `Random` that gives its values; for each counter, how many objects an
/// event has on average, and at the most.
macro_rules! event {
    (
        { $( $flat:ty = $flat_from:ident $flat_args:tt: $($flat_name:ident)*; )* }
        $( $counter:tt ($mean:literal, $most:literal) {
            $( $item:ty = $from:ident $args:tt: $($name:ident)*; )*
        } )*
    ) => {
        #[derive(Root)]
        #[expect(non_snake_case, reason = "NanoAOD's names")]
        pub(crate) struct NanoEvent {
            event: u64,
            $( $( $flat_name: $flat, )* )*
            $( $( $( #[root(count = $counter)] $name: Vec<$item>, )* )* )*
        }

        impl NanoEvent {
            #[expect(non_snake_case, reason = "NanoAOD's names")]
            pub(crate) fn new(event: u64, random: &mut Random) -> Self {
                $( $( let $flat_name = random.$flat_from $flat_args; )* )*
                $(
                    let n: u8 = random.count($mean, $most);
                    $( $( let $name = (0..n).map(|_| random.$from $args).collect(); )* )*
                )*
                Self { event, $( $( $flat_name, )* )* $( $( $( $name, )* )* )* }
            }
        }
    };
}

event! {
    {
        f32 = falling(0.0, 70.0, 22): MET_pt;
        f32 = falling(0.0, 60.0, 10): MET_fiducialGenPt PuppiMET_pt;
        f32 = even(-PI, PI, 11): MET_phi PuppiMET_phi;
        f32 = bell(0.0, 20.0, 10): MET_MetUnclustEnUpDeltaX MET_MetUnclustEnUpDeltaY;
        f32 = bell(670.0, 200.0, 7): MET_covXX MET_covYY;
        f32 = falling(0.0, 12.0, 9): MET_significance;
        f32 = falling(500.0, 900.0, 9): MET_sumEt;
        f32 = bell(0.0, 3.5, 15): PV_z;
        i32 = count(18.0, 60): PV_npvs PV_npvsGood;
        bool = chance(0.2): HLT_IsoMu24 HLT_IsoMu27;
        bool = chance(0.05): HLT_Ele32_WPTight_Gsf HLT_Ele35_WPTight_Gsf HLT_Mu50;
        bool = chance(0.01): HLT_PFHT1050 HLT_PFJet500 HLT_PFMET120_PFMHT120_IDTight HLT_Photon200;
        bool = chance(0.001): HLT_AK8PFJet500 HLT_TripleMu_12_10_5 HLT_Dimuon25_Jpsi HLT_DoublePhoton70;
        bool = chance(0.0): HLT_ZeroBias HLT_L1SingleMu18;
    }
    "nJet" (7.4, 20) {
        f32 = falling(15.0, 39.0, 9): Jet_pt;
        f32 = falling(2.0, 6.0, 9): Jet_mass;
        f32 = bell(0.0, 2.0, 11): Jet_eta;
        f32 = even(-PI, PI, 11): Jet_phi;
        f32 = bell(0.5, 0.01, 9): Jet_area;
        f32 = at_times(0.8, 0.3, 7): Jet_btagCSVV2 Jet_btagDeepB Jet_btagDeepCvB Jet_btagDeepCvL Jet_qgl;
        f32 = at_times(0.95, 0.2, 9): Jet_btagDeepFlavB Jet_btagDeepFlavCvB Jet_btagDeepFlavCvL
            Jet_btagDeepFlavQG Jet_puIdDisc;
        f32 = at_times(0.1, 0.1, 5): Jet_chEmEF Jet_muEF;
        f32 = even(0.0, 0.6, 5): Jet_chHEF Jet_neHEF Jet_neEmEF Jet_chFPV0EF;
        f32 = at_times(0.7, 0.05, 5): Jet_muonSubtrFactor Jet_rawFactor;
        f32 = bell(1.0, 0.1, 9): Jet_bRegCorr Jet_cRegCorr;
        f32 = bell(0.15, 0.04, 5): Jet_bRegRes Jet_cRegRes;
        f32 = at_times(0.08, 0.1, 9): Jet_hfsigmaEtaEta Jet_hfsigmaPhiPhi;
        i32 = one_of(&[0, 0, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6]): Jet_jetId Jet_puId;
        i32 = index(0.1, 4): Jet_electronIdx1 Jet_muonIdx1;
        i32 = index(0.01, 4): Jet_electronIdx2 Jet_muonIdx2;
        i32 = index(0.6, 10): Jet_genJetIdx;
        i32 = count(0.1, 3): Jet_nElectrons Jet_nMuons;
        i32 = count(0.01, 3): Jet_hfadjacentEtaStripsSize Jet_hfcentralEtaStripSize;
        i32 = one_of(&[0, 0, 0, 4, 5]): Jet_hadronFlavour;
        i32 = one_of(&[0, 0, 1, 2, 3, 4, 5, 5, 21, 21, 21, -1, -2]): Jet_partonFlavour;
        u8 = count(17.0, 60): Jet_nConstituents;
        u8 = one_of(&[0, 1, 1, 1]): Jet_cleanmask;
    }
    "nElectron" (1.25, 8) {
        f32 = falling(5.0, 24.0, 22): Electron_pt;
        f32 = bell(0.0, 1.3, 11): Electron_eta;
        f32 = even(-PI, PI, 11): Electron_phi;
        f32 = bell(0.0, 0.01, 9): Electron_mass Electron_dxy Electron_eInvMinusPInv;
        f32 = bell(0.0, 0.05, 9): Electron_dz;
        f32 = falling(0.0, 0.02, 5): Electron_dxyErr Electron_dzErr Electron_dEsigmaUp;
        f32 = falling(0.0, 2.0, 5): Electron_energyErr;
        f32 = falling(0.0, 0.3, 9): Electron_ip3d Electron_sip3d Electron_sieie Electron_r9;
        f32 = at_times(0.6, 0.3, 7): Electron_hoe Electron_jetPtRelv2 Electron_jetRelIso Electron_scEtOverPt;
        f32 = at_times(0.3, 2.0, 7): Electron_dr03EcalRecHitSumEt Electron_dr03HcalDepth1TowerSumEt
            Electron_dr03TkSumPt;
        f32 = at_times(0.8, 1.5, 22): Electron_miniPFRelIso_all Electron_miniPFRelIso_chg
            Electron_pfRelIso03_all Electron_pfRelIso03_chg;
        f32 = even(-1.0, 1.0, 21): Electron_mvaFall17V2Iso Electron_mvaFall17V2noIso;
        f32 = even(-1.0, 1.0, 13): Electron_mvaTTH;
        i32 = one_of(&[-1, 1]): Electron_charge;
        i32 = one_of(&[-11, 11]): Electron_pdgId;
        i32 = one_of(&[0, 1, 2, 2, 2]): Electron_tightCharge;
        i32 = one_of(&[0, 0, 0, 0, 1, 2, 3, 4]): Electron_cutBased;
        i32 = index(0.4, 4): Electron_photonIdx;
        i32 = index(0.9, 8): Electron_jetIdx;
        i32 = index(0.4, 90): Electron_genPartIdx;
        i32 = below(1 << 30): Electron_vidNestedWPBitmap;
        bool = chance(0.95): Electron_convVeto Electron_isPFcand;
        bool = chance(0.25): Electron_mvaFall17V2Iso_WP80 Electron_mvaFall17V2Iso_WP90
            Electron_mvaFall17V2Iso_WPL;
        u8 = count(0.2, 5): Electron_lostHits;
        u8 = count(3.5, 25): Electron_jetNDauCharged;
        u8 = one_of(&[12, 12, 12, 12, 12, 6, 1]): Electron_seedGain;
        u8 = one_of(&[0, 0, 0, 1, 1, 5, 22]): Electron_genPartFlav;
    }
    "nMuon" (0.9, 8) {
        f32 = falling(3.0, 28.0, 22): Muon_pt;
        f32 = bell(0.0, 1.2, 11): Muon_eta;
        f32 = even(-PI, PI, 11): Muon_phi;
        f32 = bell(0.0, 0.01, 9): Muon_dxy;
        f32 = bell(0.0, 0.05, 9): Muon_dz;
        f32 = falling(0.0, 0.01, 5): Muon_dxyErr Muon_dzErr Muon_ptErr Muon_tkRelIso;
        f32 = falling(0.0, 0.3, 9): Muon_ip3d Muon_sip3d;
        f32 = at_times(0.6, 5.0, 7): Muon_jetPtRelv2 Muon_jetRelIso;
        f32 = at_times(0.8, 2.0, 22): Muon_miniPFRelIso_all Muon_miniPFRelIso_chg Muon_pfRelIso03_all Muon_pfRelIso04_all;
        f32 = even(0.0, 1.0, 11): Muon_segmentComp;
        f32 = even(-1.0, 1.0, 4): Muon_softMva;
        f32 = even(-1.0, 1.0, 13): Muon_mvaTTH;
        i32 = one_of(&[-1, 1]): Muon_charge;
        i32 = one_of(&[-13, 13]): Muon_pdgId;
        i32 = one_of(&[0, 2, 2, 2, 2, 2, 2, 2]): Muon_tightCharge;
        i32 = index(0.01, 2): Muon_fsrPhotonIdx;
        i32 = index(0.9, 8): Muon_jetIdx;
        i32 = index(0.7, 90): Muon_genPartIdx;
        i32 = count(2.8, 5): Muon_nStations;
        i32 = count(11.6, 16): Muon_nTrackerLayers;
        bool = chance(0.95): Muon_highPurity Muon_inTimeMuon Muon_isTracker;
        bool = chance(0.8): Muon_isGlobal Muon_isStandalone Muon_looseId Muon_mediumId
            Muon_softId Muon_tightId;
        bool = chance(0.6): Muon_mediumPromptId;
        u8 = one_of(&[0, 1, 2, 2]): Muon_highPtId Muon_miniIsoId;
        u8 = count(3.0, 24): Muon_jetNDauCharged;
        u8 = one_of(&[0, 1, 1, 1, 5, 15]): Muon_genPartFlav;
    }
    "nLHEScaleWeight" (8.9, 9) {
        f32 = bell(1.0, 0.1, 9): LHEScaleWeight;
    }
    "nPSWeight" (4.0, 4) {
        f32 = bell(1.0, 0.1, 9): PSWeight;
    }
}
