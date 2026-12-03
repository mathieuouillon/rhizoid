"""Pure-Python LZ4 *block* format codec (no frame), as used inside ROOT's 'L4' compression blocks (spec §3).

decompress(): the standard LZ4 block decoder. compress(): a small greedy compressor that emits valid blocks
(last 5 bytes are literals, no match starts within the last 12 bytes), sufficient for producing files ROOT reads.
"""


def decompress(src: bytes, uncompressed_size: int) -> bytes:
    out = bytearray()
    i, n = 0, len(src)
    while i < n:
        token = src[i]
        i += 1
        lit = token >> 4
        if lit == 15:
            while True:
                b = src[i]
                i += 1
                lit += b
                if b != 255:
                    break
        out += src[i:i + lit]
        i += lit
        if i >= n:
            break  # the last sequence has literals only
        offset = src[i] | src[i + 1] << 8
        i += 2
        ml = token & 15
        if ml == 15:
            while True:
                b = src[i]
                i += 1
                ml += b
                if b != 255:
                    break
        ml += 4
        start = len(out) - offset
        if offset == 0 or start < 0:
            raise ValueError("corrupt LZ4 block: bad match offset")
        if offset >= ml:  # no overlap: one slice
            out += out[start:start + ml]
        else:  # overlapping match: the last `offset` bytes repeat (same result as a byte-by-byte copy)
            pattern = bytes(out[start:])
            reps, rest = divmod(ml, offset)
            out += pattern * reps + pattern[:rest]
    if len(out) != uncompressed_size:
        raise ValueError(f"LZ4 block decoded to {len(out)} bytes, expected {uncompressed_size}")
    return bytes(out)


def _length_bytes(v):
    out = bytearray()
    while v >= 255:
        out.append(255)
        v -= 255
    out.append(v)
    return out


def compress(src: bytes) -> bytes:
    n = len(src)
    out = bytearray()
    table = {}
    anchor = i = 0
    mf_limit = n - 12

    def emit(lit_start, lit_end, offset=None, ml=0):
        lit = lit_end - lit_start
        token_lit = min(lit, 15)
        token_ml = 0 if offset is None else min(ml - 4, 15)
        out.append(token_lit << 4 | token_ml)
        if lit >= 15:
            out.extend(_length_bytes(lit - 15))
        out.extend(src[lit_start:lit_end])
        if offset is not None:
            out.extend((offset & 0xFF, offset >> 8))
            if ml - 4 >= 15:
                out.extend(_length_bytes(ml - 4 - 15))

    while i < mf_limit:
        key = src[i:i + 4]
        cand = table.get(key)
        table[key] = i
        if cand is not None and i - cand < 65536:
            ml = 4
            while i + ml < n - 5 and src[cand + ml] == src[i + ml]:
                ml += 1
            emit(anchor, i, i - cand, ml)
            i += ml
            anchor = i
        else:
            i += 1
    emit(anchor, n)
    return bytes(out)
