//! The built-in decoders ([`Decoders::builtin`]): classes whose
//! hand-written streamers write what the file's descriptions do not say,
//! or that files do not describe, each as its own source documents it, at
//! the versions it documents; or, where no source is public, as an
//! experiment's own reader reads it (MGDO's), at the versions seen.

use std::sync::Arc;

use crate::core::error::{Error, Result};

use super::custom::{Decoders, ObjectHeader, ObjectReader};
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
        .register_versions("StBranch", 1..=1, st_branch)
        .register_versions("StTree", 1..=1, st_tree)
        // ROOT 5's tables, as STAR writes them: `TTable::Streamer` writes
        // `TTable`'s version, 3 or 4, whatever the class.
        .register_versions("TTableDescriptor", 3..=4, ttable_descriptor)
        .register_versions("TGenericTable", 3..=4, ttable)
        .register_prefix_versions("St_", 3..=4, ttable)
        .register_versions("TTableMap", 1..=1, ttable_map)
        // Its streamer writes no version.
        .register("nEXO::SmartRef", smart_ref)
        .register("JM::SmartRef", smart_ref)
        // Every version: they refuse those they do not know, which the
        // descriptions would misread.
        .register("MGTEvent", mgt_event)
        .register("MGTClonesArray", mgt_clones_array)
        .register("MGTVDigitizerData", mgtv_digitizer_data)
        .register("MGTWaveform", mgt_waveform);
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

/// `StBranch` (`StRoot/St_base/StTree.h`, `ClassDef(StBranch,1)`, linked
/// without `+`): rootcint's streamer of ROOT 5, which writes no
/// description: a header; the `TDataSet`; `Int_t fNEvents`; `TString
/// fFile`, `fOption`. Its other members are transient (`//!`).
fn st_branch(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let o = st_branch_members(r, h.version)?;
    r.finish(h)?;
    Ok(object(o))
}

fn st_branch_members(r: &mut ObjectReader<'_>, version: i16) -> Result<DynObject> {
    let data_set = r.read_object("TDataSet")?;
    let mut o = DynObject::with_version("StBranch", version).with_base(data_set);
    o.push_member("fNEvents", Value::I32(r.read_i32()?));
    o.push_member("fFile", Value::String(r.read_string()?));
    o.push_member("fOption", Value::String(r.read_string()?));
    Ok(o)
}

/// `StTree` (`ClassDef(StTree,1)`), rootcint's streamer as `StBranch`'s: a
/// header; the `StBranch`, with its own header; `TString fBaseName`. The
/// branches are the items of its `TDataSet`'s list.
fn st_tree(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let branch = r.read_header()?;
    let base = st_branch_members(r, branch.version)?;
    r.finish(branch)?;
    let mut o = named(r, h.version).with_base(base);
    o.push_member("fBaseName", Value::String(r.read_string()?));
    r.finish(h)?;
    Ok(object(o))
}

// ---- ROOT 5's tables ----------------------------------------------------------
//
// `TTable` and `TTableDescriptor` of `misc/table` (`root-project/root`, tag
// `v5-34-38`; ROOT 6.10 removed the package), whose `Streamer`s STAR's
// tables (`St_<struct>`, `ClassDefTable`) and `TGenericTable` use as they
// are. ROOT reads them only with the experiment's library.

/// The rows of a `TTableDescriptor`, `tableDescriptor_st` (`misc/table/inc/
/// tableDescriptor.h`, without `NORESTRICTIONS`), 64 bytes: the descriptor
/// of a descriptor's rows, which ROOT does not write but takes from its
/// own dictionary.
const DESCRIPTOR_ROW: &[(&str, Kind, Option<usize>)] = &[
    ("fColumnName", Kind::Char, Some(32)),
    ("fIndexArray", Kind::UInt, Some(3)),
    ("fOffset", Kind::UInt, None),
    ("fSize", Kind::UInt, None),
    ("fTypeSize", Kind::UInt, None),
    ("fDimensions", Kind::UInt, None),
    ("fType", Kind::Int, None),
];

/// The bytes of a row of `tableDescriptor_st`, `rbytes` of a descriptor.
const DESCRIPTOR_ROW_BYTES: i64 = 64;

/// A column's type (`TTable::EColumnType`), as `TTable::Streamer` writes
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Float,
    Int,
    /// `long`, 8 bytes whatever the machine that wrote it (`tobuf`).
    Long,
    Short,
    Double,
    UInt,
    ULong,
    UChar,
    Char,
    /// A `TTableMap*`, behind a pointer.
    Ptr,
    Bool,
    /// `kNAN`, `kUShort` or no type: `TTable::Streamer` writes nothing of
    /// it.
    Unwritten(i64),
}

impl Kind {
    fn of(code: i64) -> Self {
        match code {
            1 => Self::Float,
            2 => Self::Int,
            3 => Self::Long,
            4 => Self::Short,
            5 => Self::Double,
            6 => Self::UInt,
            7 => Self::ULong,
            9 => Self::UChar,
            10 => Self::Char,
            11 => Self::Ptr,
            12 => Self::Bool,
            other => Self::Unwritten(other),
        }
    }

    /// What a type `TTable::Streamer` does not write is, for messages.
    fn unwritten(code: i64) -> String {
        match code {
            0 => "kNAN".to_owned(),
            8 => "unsigned short (kUShort)".to_owned(),
            other => format!("an unknown type ({other})"),
        }
    }

    /// The C++ type of its values, and the bytes each takes in the buffer.
    fn scalar(self) -> Option<(&'static str, usize)> {
        Some(match self {
            Self::Float => ("float", 4),
            Self::Int => ("int", 4),
            Self::Long => ("long", 8),
            Self::Short => ("short", 2),
            Self::Double => ("double", 8),
            Self::UInt => ("unsigned int", 4),
            Self::ULong => ("unsigned long", 8),
            Self::UChar => ("unsigned char", 1),
            Self::Char => ("char", 1),
            Self::Bool => ("bool", 1),
            Self::Ptr | Self::Unwritten(_) => return None,
        })
    }
}

/// A column of a table's rows.
#[derive(Debug)]
struct Column {
    name: Arc<str>,
    kind: Kind,
    /// The values of an array (`fSize / fTypeSize`, maybe none); `None`
    /// for one value.
    len: Option<usize>,
}

/// How a table's rows are written: the columns of its descriptor.
#[derive(Debug)]
struct Layout {
    /// The C structure of a row (`g2t_event_st`): the descriptor's name.
    row: Arc<str>,
    columns: Vec<Column>,
    /// The bytes of a row the rows must be written with: those of a
    /// descriptor's own rows, which ROOT takes from its dictionary.
    row_bytes: Option<i64>,
}

impl Layout {
    /// The layout of a descriptor's own rows.
    fn of_descriptors() -> Self {
        Self {
            row: Arc::from("tableDescriptor_st"),
            columns: DESCRIPTOR_ROW
                .iter()
                .map(|&(name, kind, len)| Column {
                    name: Arc::from(name),
                    kind,
                    len,
                })
                .collect(),
            row_bytes: Some(DESCRIPTOR_ROW_BYTES),
        }
    }

    /// The layout a descriptor read as a value describes: each of its
    /// rows (`fTable`) a column.
    fn of(descriptor: &DynObject) -> Result<Self> {
        let row = descriptor
            .get("fName")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::malformed("a TTableDescriptor without a name"))?;
        let rows = descriptor
            .get("fTable")
            .and_then(Value::as_list)
            .ok_or_else(|| Error::malformed("a TTableDescriptor without rows"))?;
        let mut columns = Vec::with_capacity(rows.len());
        let not_a_column = |i: usize, member: &str| {
            Error::malformed(format!(
                "row {i} of descriptor {row} is not a column of tableDescriptor_st: its \
                 {member} is missing or of another type"
            ))
        };
        for (i, r) in rows.iter().enumerate() {
            let c = r.as_object().ok_or_else(|| not_a_column(i, "row"))?;
            let field = |name: &str| {
                c.get(name)
                    .and_then(Value::as_i64)
                    .ok_or_else(|| not_a_column(i, name))
            };
            let name: Vec<u8> = match c.get("fColumnName").and_then(Value::as_array) {
                Some(super::value::Scalars::I8(chars)) => chars
                    .iter()
                    .take_while(|&&b| b != 0)
                    .map(|&b| u8::from_ne_bytes(b.to_ne_bytes()))
                    .collect(),
                _ => return Err(not_a_column(i, "fColumnName")),
            };
            let name = String::from_utf8_lossy(&name).into_owned();
            let kind = Kind::of(field("fType")?);
            let (size, type_size, dims) =
                (field("fSize")?, field("fTypeSize")?, field("fDimensions")?);
            // `fSize / sizeof(type)` values of an array, `sizeof` the
            // writer's, its `fTypeSize`: a `long` of a 32-bit machine is 4
            // bytes in memory and 8 in the buffer.
            let len = if dims == 0 || matches!(kind, Kind::Ptr | Kind::Unwritten(_)) {
                None
            } else if type_size > 0 && size % type_size == 0 {
                Some(usize::try_from(size / type_size).map_err(|_| {
                    Error::malformed(format!(
                        "column {name} of {row} says {size} bytes, more than this machine \
                         can address"
                    ))
                })?)
            } else {
                return Err(Error::malformed(format!(
                    "column {name} of {row}: {size} bytes are not a whole number of values \
                     of {type_size} bytes"
                )));
            };
            columns.push(Column {
                name: Arc::from(name),
                kind,
                len,
            });
        }
        Ok(Self {
            row: Arc::from(row),
            columns,
            row_bytes: None,
        })
    }

    /// The fewest bytes a row takes in the buffer (a pointer 4, a null
    /// one); `None` past `usize`.
    fn least_row_bytes(&self) -> Option<usize> {
        self.columns.iter().try_fold(0_usize, |sum, c| {
            let bytes = match c.kind.scalar() {
                Some((_, size)) => size.checked_mul(c.len.unwrap_or(1))?,
                None if c.kind == Kind::Ptr => 4,
                None => 0,
            };
            sum.checked_add(bytes)
        })
    }
}

/// A `TTable` (an `St_<struct>` of STAR, a `TGenericTable`), as
/// `TTable::Streamer` writes it: `TTable`'s version, without a byte count;
/// the descriptor of its rows, a `TTableDescriptor` behind a pointer (at
/// version 4; at version 3, the object itself); then the table.
fn ttable(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let (descriptor, layout) = if h.version > 3 {
        match r.read_pointer()? {
            Value::Object(o) if o.class() == "TTableDescriptor" => {
                let layout = Arc::new(Layout::of(&o)?);
                if let Some(id) = o.id() {
                    r.keep(id, layout.clone());
                }
                (Value::Object(o), layout)
            }
            Value::Ref(to) => {
                let layout = r
                    .kept(to.id())
                    .and_then(|l| l.downcast::<Layout>().ok())
                    .ok_or_else(|| {
                        Error::malformed(format!(
                            "the descriptor of the rows refers to an object of {}, not to a \
                             table descriptor read before",
                            to.class()
                        ))
                    })?;
                (Value::Ref(to), layout)
            }
            Value::Opaque { class, .. } => {
                return Err(Error::unsupported(format!(
                    "the descriptor of the rows, of class {class}, could not be read (the \
                     file's diagnostics say why)"
                )));
            }
            other => {
                return Err(Error::malformed(format!(
                    "the descriptor of the rows is {}, not a TTableDescriptor",
                    what(&other)
                )));
            }
        }
    } else {
        let o = r.read_object("TTableDescriptor")?;
        let layout = Arc::new(Layout::of(&o)?);
        (Value::Object(Box::new(o)), layout)
    };
    let o = table(r, h.version, Some(descriptor), &layout)?;
    r.finish(h)?;
    Ok(object(o))
}

/// A `TTableDescriptor`: `TTable::Streamer` as a descriptor runs it,
/// without a descriptor of its rows, which are `tableDescriptor_st`.
fn ttable_descriptor(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let o = table(r, h.version, None, &Layout::of_descriptors())?;
    r.finish(h)?;
    Ok(object(o))
}

/// How a value read where an object was expected is named in messages.
fn what(v: &Value) -> String {
    match v {
        Value::Null => "a null pointer".to_owned(),
        Value::Object(o) => format!("an object of {}", o.class()),
        other => format!("a {}", other.type_name()),
    }
}

/// `TTable::StreamerTable` and the rows: the `TDataSet`; `Int_t fN`, the
/// rows allocated; `Long_t fMaxIndex`, the rows filled (none if not
/// positive, as ROOT reads them), and the bytes of a row in memory
/// (`fSize`), each 8 bytes; then `fMaxIndex` rows, each column as its
/// type: an array of its values back to back (`ReadFastArray`), or one
/// value, or, of a `TTableMap*`, a pointer. The table's value holds
/// `descriptor`, the descriptor read before, first.
fn table(
    r: &mut ObjectReader<'_>,
    version: i16,
    descriptor: Option<Value>,
    layout: &Layout,
) -> Result<DynObject> {
    let data_set = r.read_object("TDataSet")?;
    let allocated = r.read_i32()?;
    let filled = r.read_i64()?;
    let row_bytes = r.read_i64()?;
    let n = if filled > 0 {
        usize::try_from(filled).map_err(|_| {
            Error::malformed(format!(
                "the table says {filled} rows of {}, more than this machine can address",
                layout.row
            ))
        })?
    } else {
        0
    };
    // The descriptor's rows are those of the reader's dictionary, as ROOT
    // reads them: they must be those written.
    if n > 0 && layout.row_bytes.is_some_and(|b| b != row_bytes) {
        return Err(Error::unsupported(format!(
            "a TTableDescriptor of rows of {row_bytes} bytes, where tableDescriptor_st has \
             {DESCRIPTOR_ROW_BYTES} (ROOT built with NORESTRICTIONS writes its names and sizes \
             otherwise)"
        )));
    }
    let mut rows = Vec::new();
    if n > 0 {
        let least = layout.least_row_bytes().ok_or_else(|| {
            Error::malformed(format!(
                "a row of {} is larger than this machine can address",
                layout.row
            ))
        })?;
        if least == 0 {
            return Err(Error::unsupported(format!(
                "the {n} rows of {} have no column TTable::Streamer writes (it writes no \
                 unsigned short), so they cannot be told apart",
                layout.row
            )));
        }
        if n.checked_mul(least).is_none_or(|b| b > r.remaining()) {
            return Err(Error::malformed(format!(
                "the table says {n} rows of {}, of at least {least} bytes each, but {} bytes \
                 are left",
                layout.row,
                r.remaining()
            )));
        }
        for c in &layout.columns {
            if let Kind::Unwritten(code) = c.kind {
                r.diagnostic(format!(
                    "column {} of {} is of {}, which TTable::Streamer does not write: its rows \
                     leave it out",
                    c.name,
                    layout.row,
                    Kind::unwritten(code)
                ));
            }
        }
        // The rows' objects, counted before they are made: a row of one
        // byte makes an object of many.
        let members = layout
            .columns
            .len()
            .saturating_mul(size_of::<(Arc<str>, Value)>());
        let per_row = size_of::<Value>() + size_of::<DynObject>() + members;
        r.spend(n.saturating_mul(per_row))?;
        rows.reserve_exact(n);
        for _ in 0..n {
            rows.push(object(row(r, layout)?));
        }
    }
    let mut o = named(r, version).with_base(data_set);
    if let Some(descriptor) = descriptor {
        o.push_member("descriptor", descriptor);
    }
    o.push_member("fN", Value::I32(allocated));
    o.push_member("fMaxIndex", Value::I64(filled));
    o.push_member("fSize", Value::I64(row_bytes));
    o.push_member("fTable", Value::List(rows));
    Ok(o)
}

/// A row of a table.
fn row(r: &mut ObjectReader<'_>, layout: &Layout) -> Result<DynObject> {
    let mut o = DynObject::with_version(layout.row.clone(), 0);
    o.reserve_members(layout.columns.len());
    for c in &layout.columns {
        let v = match (c.kind.scalar(), c.len) {
            (Some((type_name, _)), Some(len)) => r.read_array(type_name, len)?,
            (Some((type_name, _)), None) => match r.read_array(type_name, 1)? {
                Value::Array(a) => a.get(0).unwrap_or(Value::Null),
                other => other,
            },
            (None, _) if c.kind == Kind::Ptr => r.read_pointer()?,
            (None, _) => continue,
        };
        o.push_member(c.name.clone(), v);
    }
    Ok(o)
}

/// `TTableMap::Streamer` (`misc/table/src/TTableMap.cxx`,
/// `ClassDef(TTableMap,1)`), a column's map of rows of another table: a
/// version, without a byte count (nor the `TObject`); `fTable`, the table,
/// behind a pointer; the rows, as `TArrayL::Streamer` writes them: `Int_t`
/// n, then n `long`s of 8 bytes. `TTableMap` is also a `vector<long>`,
/// which has no member name: rhizoid names those rows `rows`.
fn ttable_map(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = r.read_header()?;
    let table = r.read_pointer()?;
    let n = r.read_i32()?;
    let len = usize::try_from(n)
        .ok()
        .filter(|&k| k.saturating_mul(8) <= r.remaining())
        .ok_or_else(|| {
            Error::malformed(format!(
                "a TTableMap says {n} rows of 8 bytes, but {} bytes are left",
                r.remaining()
            ))
        })?;
    let rows = r.read_array("long", len)?;
    r.finish(h)?;
    let mut o = named(r, h.version);
    o.push_member("fTable", table);
    o.push_member("rows", rows);
    Ok(object(o))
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

// ---- MGDO (GERDA, MAJORANA) ----------------------------------------------------
//
// MGDO, the data objects of GERDA and MAJORANA, whose source is in a private
// repository: as LEGEND's own reader of its files reads them,
// `LegendUpROOTIO.jl` (github.com/legend-exp/LegendUpROOTIO.jl, `src/mgdo.jl`
// at 405230b), and as the trees of scikit-hep-testdata's
// `uproot-issue-607.root` hold them. The files describe `MGTDataObject`
// and GERDA's digitizer data as they are written; not `MGTClonesArray`;
// and `MGTEvent`, `MGTVDigitizerData` and `MGTWaveform` otherwise than
// they are written: their bases `MGVMemoryCheckable`, `MGVDigitizerData`
// and `MGWaveform`, of version -1 in the descriptions, are written without
// a header (`MGVMemoryCheckable`, nothing at all).

/// The header of an object of an MGDO class, whose layout is known at
/// `version` alone. Another is an error, not left to the file's
/// description, which is not what MGDO's streamers write.
fn mgdo_header(r: &mut ObjectReader<'_>, version: i16) -> Result<ObjectHeader> {
    let h = r.read_header()?;
    if h.version != version {
        return Err(Error::unsupported(format!(
            "{} version {}: its layout is known at version {version} only",
            r.class(),
            h.version
        )));
    }
    Ok(h)
}

/// The encodings of a waveform's samples (`MGTWaveform::EWFEncScheme`).
const WF_UNDEFINED: i32 = 0;
const WF_DOUBLE: i32 = 1;
const WF_SHORT: i32 = 2;
const WF_DIFF_VAR_INT: i32 = 3;
const WF_USHORT: i32 = 4;

/// `MGTEvent`, version 9, as the file describes it but for its base
/// `MGVMemoryCheckable`, of which nothing is written: a header; its
/// `MGTDataObject`; `MGEventType::EventType fEventType` (an `int`); `double
/// fETotal`, `fTime`; `fWaveforms` and `fDigitizerData`, each an
/// `MGTClonesArray` behind a pointer; `vector<bool>* fActiveID`; `bool
/// fUseAuxWaveformArray`; `fAuxWaveforms`, an `MGTClonesArray` behind a
/// pointer; `int fEventNumber`.
fn mgt_event(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = mgdo_header(r, 9)?;
    let base = r.read_object("MGTDataObject")?;
    let mut o = named(r, h.version).with_base(base);
    o.push_member("fEventType", Value::I32(r.read_i32()?));
    o.push_member("fETotal", Value::F64(r.read_f64()?));
    o.push_member("fTime", Value::F64(r.read_f64()?));
    o.push_member("fWaveforms", r.read_pointer()?);
    o.push_member("fDigitizerData", r.read_pointer()?);
    o.push_member("fActiveID", active_ids(r)?);
    o.push_member("fUseAuxWaveformArray", Value::Bool(r.read_bool()?));
    o.push_member("fAuxWaveforms", r.read_pointer()?);
    o.push_member("fEventNumber", Value::I32(r.read_i32()?));
    r.finish(h)?;
    Ok(object(o))
}

/// An `MGTEvent`'s `fActiveID`, a `vector<bool>` behind a pointer, which
/// its streamer writes as no class does: after the tag, an `int` count and
/// a byte each, without the header a collection's class is read with. A
/// pointer of a new tag of `vector<bool>` is read so; any other (null, a
/// reference) is read as pointers are. The tag is not remembered: nothing
/// else in an event points to a `vector<bool>`, and a pointer that did
/// would fail to read, not misread.
fn active_ids(r: &mut ObjectReader<'_>) -> Result<Value> {
    // The tag of a class not seen before in the buffer (`kNewClassTag`),
    // and its name, after the byte count.
    const TAG: &[u8] = b"\xff\xff\xff\xffvector<bool>\0";
    let mut peek = r.r.clone();
    let tagged = peek
        .take(4 + TAG.len())
        .is_ok_and(|bytes| bytes.ends_with(TAG));
    if !tagged {
        return r.read_pointer();
    }
    let count = r.read_u32()? & !0x4000_0000;
    let start = r.r.position();
    r.skip(TAG.len())?;
    let n = r.read_i32()?;
    let len = usize::try_from(n)
        .ok()
        .filter(|&k| k <= r.remaining())
        .ok_or_else(|| {
            Error::malformed(format!(
                "an MGTEvent's fActiveID says {n} items, but {} bytes are left",
                r.remaining()
            ))
        })?;
    let items = r.read_array("bool", len)?;
    let end = usize::try_from(count)
        .ok()
        .and_then(|c| start.checked_add(c));
    if end != Some(r.r.position()) {
        return Err(Error::malformed(format!(
            "an MGTEvent's fActiveID ends at {}, not where its byte count ({count}) says",
            r.r.position()
        )));
    }
    Ok(items)
}

/// `MGTVDigitizerData`, version 1, the base of digitizers' data, as the
/// file describes it but for its base `MGVDigitizerData`, whose members
/// are written without a header: a header; its `MGTDataObject`; then
/// `MGVDigitizerData`'s `double fEnergy`, `unsigned long fTimeStamp` (8
/// bytes), `unsigned int fID`, `unsigned long fIndex`.
fn mgtv_digitizer_data(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = mgdo_header(r, 1)?;
    let base = r.read_object("MGTDataObject")?;
    let mut data = DynObject::with_version("MGVDigitizerData", 1);
    data.push_member("fEnergy", Value::F64(r.read_f64()?));
    data.push_member("fTimeStamp", Value::U64(r.read_u64()?));
    data.push_member("fID", Value::U32(r.read_u32()?));
    data.push_member("fIndex", Value::U64(r.read_u64()?));
    r.finish(h)?;
    Ok(object(named(r, h.version).with_base(base).with_base(data)))
}

/// `MGTClonesArray`, version 2, which the files do not describe: a header,
/// its `TClonesArray`, then one byte, which rhizoid keeps as `tail` (`u8`):
/// 1 in every object of the corpus. What it means is not documented.
fn mgt_clones_array(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = mgdo_header(r, 2)?;
    let clones = r.read_object("TClonesArray")?;
    let tail = r.read_u8()?;
    r.finish(h)?;
    let mut o = named(r, h.version).with_base(clones);
    o.push_member("tail", Value::U8(tail));
    Ok(object(o))
}

/// `MGTWaveform`, version 5, whose streamer writes its samples encoded,
/// and not its `TF1*`, though the file describes it with them: a header;
/// its `MGTDataObject`; `double fSampFreq` (GHz), `fTOffset` (ns); `int
/// fWFType`; the number of samples (`u64`); `int fWFEncScheme`; the
/// samples; `int fID`. Samples are `double`s (encodings 0 and 1), `short`s
/// (2), `unsigned short`s (4), or each the difference from the one
/// before, zigzag-encoded in a variable-length integer of 7 bits a byte,
/// low bits first (3, the one the corpus holds; the others are as LEGEND's
/// reader has them). They are read into `fData`, `double`s, as
/// `MGWaveform` holds them.
fn mgt_waveform(r: &mut ObjectReader<'_>) -> Result<Value> {
    let h = mgdo_header(r, 5)?;
    let base = r.read_object("MGTDataObject")?;
    let freq = r.read_f64()?;
    let offset = r.read_f64()?;
    let kind = r.read_i32()?;
    let n = r.read_u64()?;
    let scheme = r.read_i32()?;
    let data = waveform_samples(r, n, scheme)?;
    let id = r.read_i32()?;
    r.finish(h)?;
    let mut o = named(r, h.version).with_base(base);
    o.push_member("fSampFreq", Value::F64(freq));
    o.push_member("fTOffset", Value::F64(offset));
    o.push_member("fWFType", Value::I32(kind));
    o.push_member("fWFEncScheme", Value::I32(scheme));
    o.push_member("fData", Value::from(data));
    o.push_member("fID", Value::I32(id));
    Ok(object(o))
}

/// The `n` samples of a waveform, encoded by `scheme`.
fn waveform_samples(r: &mut ObjectReader<'_>, n: u64, scheme: i32) -> Result<Vec<f64>> {
    let least = match scheme {
        WF_UNDEFINED | WF_DOUBLE => 8,
        WF_SHORT | WF_USHORT => 2,
        WF_DIFF_VAR_INT => 1,
        other => {
            return Err(Error::unsupported(format!(
                "an MGTWaveform's samples are encoded by scheme {other}, which rhizoid does not \
                 know (0 to 4 are)"
            )));
        }
    };
    let n = usize::try_from(n)
        .ok()
        .filter(|&k| k.saturating_mul(least) <= r.remaining())
        .ok_or_else(|| {
            Error::malformed(format!(
                "an MGTWaveform says {n} samples of at least {least} bytes each, but {} bytes \
                 are left",
                r.remaining()
            ))
        })?;
    r.spend(n.saturating_mul(size_of::<f64>()))?;
    let mut data = Vec::with_capacity(n);
    match scheme {
        WF_SHORT => {
            for _ in 0..n {
                data.push(f64::from(r.read_i16()?));
            }
        }
        WF_USHORT => {
            for _ in 0..n {
                data.push(f64::from(r.read_u16()?));
            }
        }
        WF_DIFF_VAR_INT => {
            let mut x = 0_i32;
            for _ in 0..n {
                // Modulo 2^32, as LEGEND's reader sums them: the difference
                // of two 32-bit samples may take 33 bits.
                x = x.wrapping_add(zigzag_var_int(r)?);
                data.push(f64::from(x));
            }
        }
        _ => {
            for _ in 0..n {
                data.push(r.read_f64()?);
            }
        }
    }
    Ok(data)
}

/// A zigzag-encoded `i32` in a variable-length integer: 7 bits a byte, low
/// bits first, the high bit set on every byte but the last; at most five
/// bytes.
fn zigzag_var_int(r: &mut ObjectReader<'_>) -> Result<i32> {
    let mut x = 0_u32;
    for shift in [0, 7, 14, 21, 28] {
        let b = r.read_u8()?;
        let bits = u32::from(b & 0x7f);
        if shift == 28 && bits > 0x0f {
            break;
        }
        x |= bits << shift;
        if b & 0x80 == 0 {
            let half = i32::try_from(x >> 1).unwrap_or(i32::MAX);
            return Ok(if x & 1 == 0 { half } else { -half - 1 });
        }
    }
    Err(Error::malformed(
        "an MGTWaveform's sample is a variable-length integer past 32 bits",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::RBuffer;
    use crate::core::error::ErrorKind;
    use crate::streamer::{
        Decoder, OnMismatch, StreamerElement, StreamerInfo, StreamerSet, builtin,
    };

    /// `body` behind a byte count and `version`.
    fn framed(version: i16, body: &[u8]) -> Vec<u8> {
        let mut all = version.to_be_bytes().to_vec();
        all.extend_from_slice(body);
        let len = u32::try_from(all.len()).expect("small");
        let mut out = (0x4000_0000_u32 | len).to_be_bytes().to_vec();
        out.extend_from_slice(&all);
        out
    }

    /// A `TDataSet` named `d` (a `TNamed`, no parent, no list), described
    /// as STAR's files describe it.
    fn data_set() -> (StreamerSet, Vec<u8>) {
        let set = StreamerSet::new(vec![StreamerInfo::new_class(
            9,
            "TDataSet",
            1,
            vec![
                StreamerElement::new_base("TNamed", 1, ""),
                StreamerElement::new_pointer("fParent", "TDataSet", true),
                StreamerElement::new_pointer("fList", "TSeqCollection", true),
            ],
            |_, _| None,
        )]);
        let tobject = [0, 1, 0, 0, 0, 0, 3, 0, 0, 0];
        let named = framed(1, &[&tobject[..], &[1, b'd'], &[0]].concat());
        (set, framed(1, &[&named[..], &[0; 8]].concat()))
    }

    /// The room a table's rows are counted for is that of each row's
    /// objects added up: a descriptor of many rows reads within a budget
    /// a few times that, and not within one row's room short of it.
    #[test]
    fn table_rows_are_counted_against_the_budget() {
        let (set, data_set) = data_set();
        let n = 1000_usize;
        let filled = i64::try_from(n).expect("few");
        let rows = vec![0u8; n * 64];
        let bytes = [
            &[0, 4][..],
            &data_set,
            &1000_i32.to_be_bytes(),
            &filled.to_be_bytes(),
            &DESCRIPTOR_ROW_BYTES.to_be_bytes(),
            &rows,
        ]
        .concat();
        let read = |budget: usize| {
            let mut d = Decoder::new(&set, builtin(), OnMismatch::Fail)
                .decoders(Decoders::builtin())
                .within(u64::try_from(budget).expect("small"));
            d.whole(&mut RBuffer::new(&bytes, 0), "TTableDescriptor")
        };
        let per_row = size_of::<Value>()
            + size_of::<DynObject>()
            + DESCRIPTOR_ROW.len() * size_of::<(Arc<str>, Value)>();
        let table = read(n * per_row * 3).expect("within the budget");
        let table = table.as_object().expect("an object");
        let got = table
            .get("fTable")
            .and_then(Value::as_list)
            .map(<[Value]>::len);
        assert_eq!(got, Some(n));
        let e = read(n * per_row - per_row).expect_err("past the budget");
        assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    }
}
