"""ROOT class checksums (TStreamerInfo::GetCheckSum, kLatestCheckSum) computed from a TStreamerInfo value alone.

Spec §5.5. Source: io/io/src/TStreamerInfo.cxx (v6-42-00) TStreamerInfo::GetCheckSum and
core/meta/src/TVirtualStreamerInfo.cxx GetElementCounterStart. The base-class checksum used by the hash is stored
on disk in fMaxIndex[1] of the TStreamerBase element (TStreamerElement.cxx: fBaseCheckSum(*(UInt_t*)&fMaxIndex[1])).
"""

M32 = 0xFFFFFFFF

# Names for which gROOT->GetType() succeeds (basic types and ROOT typedefs). An element of type 3 (int) whose
# type name is NOT one of these is an enum and contributes an extra "+1" to the hash.
INT_LIKE = {"int", "Int_t", "signed int", "Ssiz_t", "Seek_t", "Version_t", "Bool_t", "Option_t", "Color_t",
            "Style_t", "Width_t", "Font_t", "Marker_t", "Short_t", "Long_t", "Long64_t", "Char_t", "Double32_t",
            "Float16_t", "Real_t", "Float_t", "Double_t", "UInt_t", "unsigned int", "ULong_t", "UShort_t",
            "UChar_t", "Axis_t", "Stat_t", "Size_t", "Text_t"}


def _mix(h, text):
    for ch in text.encode("latin-1"):
        if ch >= 128:  # C `char` is signed on the platforms ROOT targets
            ch -= 256
        h = (h * 3 + ch) & M32
    return h


def _counter_text(title):
    """Text between the brackets of the first '[...]', if the title starts with it (after spaces/slashes)."""
    for i, ch in enumerate(title):
        if ch == "[":
            j = title.find("]", i)
            return title[i + 1:j] if j >= 0 else None
        if ch != "/" and not ch.isspace():
            return None
    return None


def _normalise_type(t):
    """TClassEdit::GetLong64_Name(ResolveTypedef(t)) followed by ShortType for STL containers. The type names in a
    TStreamerInfo are already normalised by ROOT, so only the Long64 spelling needs care."""
    return t.replace("unsigned long long", "ULong64_t").replace("long long", "Long64_t")


def class_checksum(info, element_fields):
    """info: the TStreamerInfo value; element_fields(el) -> (subclass, base-element fields dict)."""
    name = info["fName"]
    h = _mix(0, name)
    elements = [element_fields(el) for el in info["elements"]["items"]]
    is_pair_or_stl = name.startswith(("pair<", "std::pair<")) or any(
        name.startswith(p) for p in ("vector<", "list<", "map<", "set<", "deque<", "multimap<", "multiset<"))
    if not is_pair_or_stl:
        for sub, f in elements:
            if sub == "TStreamerBase" or f["fType"] in (0, 66, 67) and f["fTypeName"] == "BASE":
                h = _mix(h, f["fName"])
                if sub == "TStreamerBase":
                    h = (h * 3 + (f["fMaxIndex"][1] & M32)) & M32  # fBaseCheckSum overlays fMaxIndex[1]
    for sub, f in elements:
        if sub == "TStreamerBase":
            continue
        if f["fType"] == 3 and f["fTypeName"] not in INT_LIKE:
            h = (h * 3 + 1) & M32  # enum
        h = _mix(h, f["fName"])
        h = _mix(h, _normalise_type(f["fTypeName"]))
        for i in range(f["fArrayDim"]):
            h = (h * 3 + (f["fMaxIndex"][i] & M32)) & M32
        text = _counter_text(f["fTitle"])
        if text is not None:
            h = _mix(h, text)
    return h


def rootobject_element_fields(el):
    """Adapter for rootobject.Codec TStreamerInfo values."""
    return el.cls, el.fields["_base"].fields


def checksum_with_unique_ptr(info, element_fields):
    """TClass::GetCheckSum hashes the declared C++ type. A std::unique_ptr<T> member is stored in the TStreamerInfo
    as 'T*' but hashed as 'unique_ptr<T,default_delete<T> >'; the file does not say which pointers were
    unique_ptr, so try every subset of pointer members (spec §5.5). Returns the matching checksum or None."""
    target = info["fCheckSum"]
    ptrs = [f["fName"] for sub, f in (element_fields(el) for el in info["elements"]["items"])
            if sub != "TStreamerBase" and f["fTypeName"].endswith("*")]
    if len(ptrs) > 12:
        return None
    from itertools import combinations
    for k in range(1, len(ptrs) + 1):
        for subset in combinations(ptrs, k):
            def fields(el, subset=subset):
                sub, f = element_fields(el)
                if f["fName"] in subset:
                    t = f["fTypeName"][:-1]
                    f = dict(f, fTypeName=f"unique_ptr<{t},default_delete<{t}> >")
                return sub, f
            if class_checksum(info, fields) == target:
                return target
    return None
