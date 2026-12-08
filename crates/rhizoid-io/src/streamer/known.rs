//! The built-in decoders ([`Decoders::builtin`]): classes whose
//! hand-written streamers write what the file's descriptions do not say,
//! or that files do not describe, each as its own source documents it, at
//! the versions it documents.

use crate::core::error::{Error, Result};

use super::custom::{Decoders, ObjectReader};
use super::value::{DynObject, Value};

/// The most items room is made for at once, before they are read.
const ROOM: usize = 4096;

/// Every built-in decoder.
pub(super) fn decoders() -> Decoders {
    // The highest versions are the `ClassDef`s of ROOT 6.32's headers.
    let mut d = Decoders::new()
        .register_versions("TTime", 2..=2, ttime)
        .register_versions("TChainElement", 2..=2, tchain_element)
        .register_versions("TBtree", 0..=0, tbtree)
        .register_versions("TCanvas", 1..=8, tcanvas)
        .register_versions("TPointsArray3D", 1..=1, tpoints_array_3d)
        .register_versions("RooLinkedList", 1..=3, roo_linked_list)
        .register_versions("RooRealVar", 1..=10, roo_real_var)
        .register_versions("RooAbsBinning", 1..=2, roo_abs_binning)
        .register_versions("RooRefArray", 1..=1, roo_ref_array)
        .register_versions("RooWorkspace::CodeRepo", 1..=2, roo_code_repo)
        .register_versions("StIOEvent", 1..=1, st_io_event)
        // Its streamer writes no version.
        .register("nEXO::SmartRef", smart_ref)
        .register("JM::SmartRef", smart_ref);
    // KM3NeT's classes are named with their namespace, and without it
    // (older files). Their streamers write no version.
    for (class, read) in [
        (
            "JDAQPreamble",
            jdaq_preamble as fn(&mut ObjectReader<'_>) -> Result<Value>,
        ),
        ("JDAQHit", jdaq_hit),
        ("JDAQSummaryFrame", jdaq_summary_frame),
        ("JDAQKeyHit", jdaq_key_hit),
        ("JDAQSnapshotHit", jdaq_key_hit),
        ("JDAQTriggeredHit", jdaq_triggered_hit),
    ] {
        d = d
            .register(format!("KM3NETDAQ::{class}"), read)
            .register(class, read);
    }
    d
}

fn object(o: DynObject) -> Value {
    Value::Object(Box::new(o))
}

/// An object of the class being read, at `version`.
fn named(r: &ObjectReader<'_>, version: i16) -> DynObject {
    DynObject::with_version(r.class(), version)
}

// ---- ROOT ---------------------------------------------------------------
//
// Each as the `Streamer` of ROOT 6.32 (`root-project/root`, tag
// `v6-32-00`) reads it.

/// `TTime` (core/base/inc/TTime.h, `ClassDef(TTime,2)`, `TTime+`): a header
/// and `Long64_t fMilliSec`. Files that hold one need not describe it.
fn ttime(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let ms = r.read_i64()?;
    r.finish(h)?;
    Ok(object(named(r, h.version).with("fMilliSec", ms)))
}

/// `TChainElement` (tree/tree/inc/TChainElement.h, `ClassDef(…,2)`), whose
/// dictionary writes no description: a header, its `TNamed`, then
/// `Long64_t fEntries` and `Int_t fNPackets`, `fPacketSize`, `fStatus`.
fn tchain_element(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let named_base = r.read_object("TNamed")?;
    let o = named(r, h.version)
        .with_base(named_base)
        .with("fEntries", r.read_i64()?)
        .with("fNPackets", r.read_i32()?)
        .with("fPacketSize", r.read_i32()?)
        .with("fStatus", r.read_i32()?);
    r.finish(h)?;
    Ok(object(o))
}

/// `TBtree::Streamer` (core/cont/src/TBtree.cxx): a byte count and the
/// version, 0 (`ClassDef(TBtree,0)`), without the checksum other classes of
/// version 0 write; six `Int_t` (`fOrder`, `fOrder2`, `fInnerLowWaterMark`,
/// `fLeafLowWaterMark`, `fInnerMaxIndex`, `fLeafMaxIndex`); then the
/// collection as `TCollection::Streamer` writes it (`TSeqCollection`, of
/// version 0, streams as its base does, as `THashList` streams as a
/// `TList`). Seen so in a file ROOT 6.42 wrote
/// (`tests/cross/root_custom_streamers.C`). Its header is read here, not by
/// `read_header`, which takes a version 0 to be followed by a checksum; its
/// byte count is checked when the decoder returns, as `read_header`'s is.
fn tbtree(r: &mut ObjectReader<'_>) -> Result<Value> {
    let at = r.r.position();
    // Without a byte count, declined: nothing is read.
    if r.r.peek_u32()? & 0x4000_0000 == 0 {
        return Err(Error::unsupported("a TBtree without a byte count"));
    }
    let count = r.read_u32()?;
    let version = r.read_i16()?;
    // Its end, checked as `read_header` checks it, and noted as it notes
    // it: a failure past here keeps the object, as far as that.
    let len = usize::try_from(count & !0x4000_0000).unwrap_or(usize::MAX);
    let end = at.checked_add(4).and_then(|a| a.checked_add(len));
    match end {
        Some(end) if len >= 2 && end <= r.r.len() => {
            if at == r.start {
                r.first = Some(end);
            }
        }
        _ => {
            return Err(Error::malformed(format!(
                "byte count {len} runs past the end of the object"
            )));
        }
    }
    let mut o = named(r, version);
    for name in [
        "fOrder",
        "fOrder2",
        "fInnerLowWaterMark",
        "fLeafLowWaterMark",
        "fInnerMaxIndex",
        "fLeafMaxIndex",
    ] {
        o.set(name, r.read_i32()?);
    }
    let collection = r.read_object("TCollection")?;
    for (name, v) in collection.members() {
        o.set(name, v.clone());
    }
    for base in collection.bases() {
        o = o.with_base(base.clone());
    }
    Ok(object(o))
}

/// `TCanvas::Streamer` (graf2d/gpad/src/TCanvas.cxx), which writes no
/// description: a header; the `TPad`, a full object; `fDISPLAY`;
/// `fDoubleBuffer`; `fRetained`; the four sizes (`Size_t`, a `float`); the
/// window's place and size (its size from version 3); `fCw`, `fCh`;
/// `fCatt`, a full object; then flags, as `Bool_t`, and `fHighLightColor`.
fn tcanvas(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let v = h.version;
    let pad = r.read_object("TPad")?;
    let mut o = named(r, v)
        .with_base(pad)
        .with("fDISPLAY", r.read_string()?)
        .with("fDoubleBuffer", r.read_i32()?)
        .with("fRetained", r.read_bool()?);
    for name in ["fXsizeUser", "fYsizeUser", "fXsizeReal", "fYsizeReal"] {
        o.set(name, r.read_f32()?);
    }
    o.set("fWindowTopX", r.read_i32()?);
    o.set("fWindowTopY", r.read_i32()?);
    if v > 2 {
        o.set("fWindowWidth", r.read_u32()?);
        o.set("fWindowHeight", r.read_u32()?);
    }
    o.set("fCw", r.read_u32()?);
    o.set("fCh", r.read_u32()?);
    o.set(
        "fCatt",
        Value::Object(Box::new(r.read_object("TAttCanvas")?)),
    );
    o.set("kMoveOpaque", r.read_bool()?);
    o.set("kResizeOpaque", r.read_bool()?);
    o.set("fHighLightColor", r.read_i16()?);
    o.set("fBatch", r.read_bool()?);
    if v >= 2 {
        o.set("kShowEventStatus", r.read_bool()?);
        if v > 3 {
            o.set("kAutoExec", r.read_bool()?);
        }
        o.set("kMenuBar", r.read_bool()?);
    }
    r.finish(h)?;
    Ok(object(o))
}

/// `TPointsArray3D::Streamer` (misc/table/src/TPointsArray3D.cxx, ROOT
/// 6.10; the class left ROOT with `misc/table`): a version, without a byte
/// count; its `TObject`; `Int_t fN`; `3 fN` floats, x, y, z of each point,
/// without the byte a `//[fN]` array has; `TString fOption`.
fn tpoints_array_3d(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let tobject = r.read_object("TObject")?;
    let n = r.read_i32()?;
    let points = usize::try_from(n)
        .ok()
        .and_then(|n| n.checked_mul(3))
        .filter(|&k| k.saturating_mul(4) <= r.remaining())
        .ok_or_else(|| Error::malformed(format!("a TPointsArray3D of {n} points")))?;
    let o = named(r, h.version)
        .with_base(tobject)
        .with("fN", n)
        .with("fP", r.read_array("float", points)?)
        .with("fOption", r.read_string()?);
    r.finish(h)?;
    Ok(object(o))
}

/// `RooLinkedList::Streamer` (roofit/roofitcore/src/RooLinkedList.cxx): a
/// version, without a byte count; its `TObject`; `Int_t` n, then n
/// pointers; then, at versions 2 and 3, `_name`. Its description in the
/// file does not say so.
fn roo_linked_list(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let tobject = r.read_object("TObject")?;
    let n = r.read_i32()?;
    let n = usize::try_from(n)
        .map_err(|_| Error::malformed(format!("a RooLinkedList of {n} items")))?;
    let mut items = Vec::with_capacity(n.min(r.remaining() / 4).min(ROOM));
    for _ in 0..n {
        items.push(r.read_pointer()?);
    }
    let mut o = named(r, h.version)
        .with_base(tobject)
        .with("_list", Value::List(items));
    if (2..4).contains(&h.version) {
        o.set("_name", r.read_string()?);
    }
    r.finish(h)?;
    Ok(object(o))
}

/// `RooRealVar::Streamer` (roofit/roofitcore/src/RooRealVar.cxx): a header;
/// the `RooAbsRealLValue`, a full object; at version 1, the fit range and
/// bins; `_error`, `_asymErrLo`, `_asymErrHi`; from version 2, `_binning`, a
/// pointer; at version 3, the shared properties behind a pointer, from
/// version 4 a full `RooRealVarSharedProperties`.
fn roo_real_var(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let v = h.version;
    let base = r.read_object("RooAbsRealLValue")?;
    let mut o = named(r, v).with_base(base);
    if v == 1 {
        o.set("fitMin", r.read_f64()?);
        o.set("fitMax", r.read_f64()?);
        o.set("fitBins", r.read_i32()?);
    }
    o.set("_error", r.read_f64()?);
    o.set("_asymErrLo", r.read_f64()?);
    o.set("_asymErrHi", r.read_f64()?);
    if v >= 2 {
        o.set("_binning", r.read_pointer()?);
    }
    if v == 3 {
        o.set("_sharedProp", r.read_pointer()?);
    } else if v >= 4 {
        let shared = r.read_object("RooRealVarSharedProperties")?;
        o.set("_sharedProp", Value::Object(Box::new(shared)));
    }
    r.finish(h)?;
    Ok(object(o))
}

/// `RooAbsBinning::Streamer` (roofit/roofitcore/src/RooAbsBinning.cxx),
/// which writes no description: a header; at version 1 a `TObject`, from
/// version 2 a `TNamed`; then the `RooPrintable`, a full object.
fn roo_abs_binning(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let first = r.read_object(if h.version == 1 { "TObject" } else { "TNamed" })?;
    let printable = r.read_object("RooPrintable")?;
    r.finish(h)?;
    Ok(object(
        named(r, h.version).with_base(first).with_base(printable),
    ))
}

/// `RooRefArray::Streamer` (roofit/roofitcore/src/RooAbsArg.cxx): a header,
/// then a `TRefArray` of the same objects.
fn roo_ref_array(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let refs = r.read_object("TRefArray")?;
    r.finish(h)?;
    Ok(object(named(r, h.version).with_base(refs)))
}

/// `RooWorkspace::CodeRepo::Streamer` (roofit/roofitcore/src/RooWorkspace.cxx):
/// a header; n, then n class names with `_hext`, `_hfile`, `_cxxfile`; n,
/// then n class names with `_baseName`, `_fileBase`; at version 2, n, then
/// n names with `_hname`, `_hfile`. Each map is read as a list of objects
/// with the name as `name`.
fn roo_code_repo(r: &mut ObjectReader<'_>) -> Result<Value> {
    fn map(r: &mut ObjectReader<'_>, class: &str, members: &[&str]) -> Result<Value> {
        let n = r.read_i32()?;
        let n = usize::try_from(n)
            .map_err(|_| Error::malformed(format!("a CodeRepo map of {n} entries")))?;
        let mut items = Vec::with_capacity(n.min(r.remaining() / 4).min(ROOM));
        for _ in 0..n {
            let mut o = DynObject::new(class).with("name", r.read_string()?);
            for m in members {
                o.set(*m, r.read_string()?);
            }
            items.push(object(o));
        }
        Ok(Value::List(items))
    }
    let h = r.read_header()?;
    let mut o = named(r, h.version)
        .with(
            "_fmap",
            map(
                r,
                "RooWorkspace::CodeRepo::ClassFiles",
                &["_hext", "_hfile", "_cxxfile"],
            )?,
        )
        .with(
            "_c2fmap",
            map(
                r,
                "RooWorkspace::CodeRepo::ClassRelInfo",
                &["_baseName", "_fileBase"],
            )?,
        );
    if h.version == 2 {
        o.set(
            "_ehmap",
            map(
                r,
                "RooWorkspace::CodeRepo::ExtraHeader",
                &["_hname", "_hfile"],
            )?,
        );
    }
    r.finish(h)?;
    Ok(object(o))
}

// ---- KM3NeT ---------------------------------------------------------------
//
// The DAQ classes of KM3NeT's `km3net-dataformat`, as the experiment's own
// reader, KM3io.jl (`src/root/online.jl`, github.com/KM3NeT/KM3io.jl at
// 8f83f91), and km3io (`km3io/online.py`, version 1.0.0) read them. Their
// streamers write the members without headers, numbers big-endian except a
// hit's time (`tdc`), little-endian. Members are named as the file's
// descriptions name them where they do (`JDAQModuleIdentifier::id`,
// `JDAQFrameStatus`, `JDAQTriggerMask`), else as km3io does.

/// The number of PMTs of a module: the rates of a summary frame.
const KM3NET_PMTS: usize = 31;

/// `JDAQPreamble`: the `length` and `type` of its `JDAQAbstractPreamble`,
/// without a header, nor the `TObject` its description lists.
fn jdaq_preamble(r: &mut ObjectReader<'_>) -> Result<Value> {
    let abstract_preamble = DynObject::with_version("KM3NETDAQ::JDAQAbstractPreamble", 1)
        .with("length", r.read_i32()?)
        .with("type", r.read_i32()?);
    Ok(object(named(r, 1).with_base(abstract_preamble)))
}

/// A `JDAQHit`: `pmt` (`u8`), `tdc` (`u32`, little-endian), `tot` (`u8`).
fn hit(r: &mut ObjectReader<'_>) -> Result<DynObject> {
    let pmt = r.read_u8()?;
    let tdc = r.read_bytes(4)?;
    let tdc = u32::from_le_bytes([tdc[0], tdc[1], tdc[2], tdc[3]]);
    let tot = r.read_u8()?;
    Ok(DynObject::with_version("KM3NETDAQ::JDAQHit", 1)
        .with("pmt", pmt)
        .with("tdc", tdc)
        .with("tot", tot))
}

fn jdaq_hit(r: &mut ObjectReader<'_>) -> Result<Value> {
    Ok(object(hit(r)?))
}

/// The `JDAQModuleIdentifier` of a key hit or a summary frame: `id`.
fn module(r: &mut ObjectReader<'_>) -> Result<DynObject> {
    Ok(DynObject::with_version("KM3NETDAQ::JDAQModuleIdentifier", 1).with("id", r.read_i32()?))
}

/// A `JDAQKeyHit` (a snapshot hit): its module's `id`, then the hit.
fn jdaq_key_hit(r: &mut ObjectReader<'_>) -> Result<Value> {
    let module = module(r)?;
    let hit = hit(r)?;
    Ok(object(named(r, 1).with_base(module).with_base(hit)))
}

/// A `JDAQTriggeredHit`: a key hit, then its `JDAQTriggerMask`, with a
/// header: `trigger_mask` (`u64`).
fn jdaq_triggered_hit(r: &mut ObjectReader<'_>) -> Result<Value> {
    let module = module(r)?;
    let hit = hit(r)?;
    let key_hit = DynObject::with_version("KM3NETDAQ::JDAQKeyHit", 1)
        .with_base(module)
        .with_base(hit);
    let h = r.read_header()?;
    let mask = DynObject::with_version("KM3NETDAQ::JDAQTriggerMask", h.version)
        .with("trigger_mask", r.read_u64()?);
    r.finish(h)?;
    Ok(object(named(r, 1).with_base(key_hit).with_base(mask)))
}

/// A `JDAQSummaryFrame`: its module's `id`; its `JDAQFrameStatus` (`daq`,
/// `status`, `fifo`, `status_3`, `status_4`); then one rate byte for each
/// of the 31 PMTs, `rates`.
fn jdaq_summary_frame(r: &mut ObjectReader<'_>) -> Result<Value> {
    let module = module(r)?;
    let mut status = DynObject::with_version("KM3NETDAQ::JDAQFrameStatus", 1);
    for name in ["daq", "status", "fifo", "status_3", "status_4"] {
        status.set(name, r.read_i32()?);
    }
    let rates = r.read_array("unsigned char", KM3NET_PMTS)?;
    Ok(object(
        named(r, 1)
            .with_base(module)
            .with_base(status)
            .with("rates", rates),
    ))
}

// ---- STAR -------------------------------------------------------------------
//
// As STAR's own source writes them: `star-bnl/star-sw` on GitHub, at
// 1ef9aae.

/// `StIOEvent::Streamer` (`StRoot/St_base/StTree.cxx`, `ClassDef(StIOEvent,1)`,
/// linked `StIOEvent-`), which the file does not describe: a version
/// (`WriteVersion`, without a byte count), its `TObject`, then `fObj`, the
/// object it holds, behind a pointer.
fn st_io_event(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let tobject = r.read_object("TObject")?;
    let held = r.read_pointer()?;
    r.finish(h)?;
    Ok(object(
        named(r, h.version).with_base(tobject).with("fObj", held),
    ))
}

// ---- nEXO and JUNO ------------------------------------------------------------
//
// `SmartRef`, of the SNiPER-based offline software of JUNO (namespace `JM`)
// and of nEXO (namespace `nEXO`), whose own source is not public: as JUNO's
// `SmartRef::Streamer` writes it (DataModel/EDMUtil/src/SmartRef.cc of
// junosw J23.1.0-rc2, as copied to github.com/cyc0818/JUNO at ea1eb1d).
// nEXO's objects in scikit-hep-testdata's `uproot-issue475.root` are so
// written: 20 bytes each, as that streamer writes them, where the file's
// description of the class, of version 2 as JUNO's `ClassDef`, says 18.

/// `SmartRef::Streamer`: no version; its `TObject`; the index of the
/// process ID of the object referred to (`UShort_t`, offset by the key's,
/// as `TRef`'s is), `fPID`; `Long64_t m_entry`, the entry of that object.
fn smart_ref(r: &mut ObjectReader<'_>) -> Result<Value> {
    let tobject = r.read_object("TObject")?;
    let pid = r.read_u16()?.wrapping_add(r.pid_offset());
    let entry = r.read_i64()?;
    let mut o = named(r, 2).with_base(tobject);
    // Its own members: `with` would set a referenced base's `fPID` instead.
    o.push_member("fPID", Value::U16(pid));
    o.push_member("m_entry", Value::I64(entry));
    Ok(object(o))
}
