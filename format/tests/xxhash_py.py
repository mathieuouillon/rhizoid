"""Pure-Python XXH64 and XXH3-64 (seed 0, default secret), ported from xxhash.h 0.8.4 (scalar paths).

Needed by: RNTuple anchor/envelope/page checksums (XXH3-64, spec §8) and ROOT's LZ4 block checksum (XXH64,
spec §3). Verified against the xxhsum CLI and against checksums in ROOT-written files (verify_codecs.py).
"""

import struct

M64 = (1 << 64) - 1
P32_1, P32_2, P32_3 = 0x9E3779B1, 0x85EBCA77, 0xC2B2AE3D
P64_1, P64_2, P64_3 = 0x9E3779B185EBCA87, 0xC2B2AE3D27D4EB4F, 0x165667B19E3779F9
P64_4, P64_5 = 0x85EBCA77C2B2AE63, 0x27D4EB2F165667C5
PRIME_MX1, PRIME_MX2 = 0x165667919E3779F9, 0x9FB21C651E98DF25

SECRET = bytes([
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
])


def _r32(b, i):
    return struct.unpack_from("<I", b, i)[0]


def _r64(b, i):
    return struct.unpack_from("<Q", b, i)[0]


def _rotl(x, r):
    return ((x << r) | (x >> (64 - r))) & M64


def _xorshift(x, s):
    return x ^ (x >> s)


def _swap64(x):
    return int.from_bytes(x.to_bytes(8, "little"), "big")


def _swap32(x):
    return int.from_bytes(x.to_bytes(4, "little"), "big")


def _mul128_fold64(a, b):
    p = a * b
    return (p & M64) ^ (p >> 64)


# ------------------------------------------------------------------------------------------------ XXH64

def _xxh64_avalanche(h):
    h ^= h >> 33
    h = (h * P64_2) & M64
    h ^= h >> 29
    h = (h * P64_3) & M64
    return h ^ (h >> 32)


def _round64(acc, lane):
    acc = (acc + lane * P64_2) & M64
    return (_rotl(acc, 31) * P64_1) & M64


def _merge64(acc, val):
    acc ^= _round64(0, val)
    return (acc * P64_1 + P64_4) & M64


def xxh64(data: bytes, seed: int = 0) -> int:
    n, i = len(data), 0
    if n >= 32:
        v = [(seed + P64_1 + P64_2) & M64, (seed + P64_2) & M64, seed & M64, (seed - P64_1) & M64]
        while i + 32 <= n:
            for k in range(4):
                v[k] = _round64(v[k], _r64(data, i + 8 * k))
            i += 32
        h = (_rotl(v[0], 1) + _rotl(v[1], 7) + _rotl(v[2], 12) + _rotl(v[3], 18)) & M64
        for k in range(4):
            h = _merge64(h, v[k])
    else:
        h = (seed + P64_5) & M64
    h = (h + n) & M64
    while i + 8 <= n:
        h ^= _round64(0, _r64(data, i))
        h = (_rotl(h, 27) * P64_1 + P64_4) & M64
        i += 8
    if i + 4 <= n:
        h ^= (_r32(data, i) * P64_1) & M64
        h = (_rotl(h, 23) * P64_2 + P64_3) & M64
        i += 4
    while i < n:
        h ^= (data[i] * P64_5) & M64
        h = (_rotl(h, 11) * P64_1) & M64
        i += 1
    return _xxh64_avalanche(h)


# ------------------------------------------------------------------------------------------------ XXH3-64

def _avalanche(h):
    h = _xorshift(h, 37)
    h = (h * PRIME_MX1) & M64
    return _xorshift(h, 32)


def _rrmxmx(h, n):
    h ^= _rotl(h, 49) ^ _rotl(h, 24)
    h = (h * PRIME_MX2) & M64
    h ^= ((h >> 35) + n) & M64
    h = (h * PRIME_MX2) & M64
    return _xorshift(h, 28)


def _mix16(data, i, s):
    return _mul128_fold64(_r64(data, i) ^ _r64(SECRET, s), _r64(data, i + 8) ^ _r64(SECRET, s + 8))


def xxh3_64(data: bytes) -> int:
    n = len(data)
    if n <= 16:
        if n > 8:
            lo = _r64(data, 0) ^ (_r64(SECRET, 24) ^ _r64(SECRET, 32))
            hi = _r64(data, n - 8) ^ (_r64(SECRET, 40) ^ _r64(SECRET, 48))
            acc = (n + _swap64(lo) + hi + _mul128_fold64(lo, hi)) & M64
            return _avalanche(acc)
        if n >= 4:
            in1, in2 = _r32(data, 0), _r32(data, n - 4)
            bitflip = _r64(SECRET, 8) ^ _r64(SECRET, 16)
            keyed = ((in2 + (in1 << 32)) & M64) ^ bitflip
            return _rrmxmx(keyed, n)
        if n:
            c1, c2, c3 = data[0], data[n >> 1], data[n - 1]
            combined = (c1 << 16) | (c2 << 24) | c3 | (n << 8)
            return _xxh64_avalanche(combined ^ (_r32(SECRET, 0) ^ _r32(SECRET, 4)))
        return _xxh64_avalanche(_r64(SECRET, 56) ^ _r64(SECRET, 64))
    if n <= 128:
        acc = (n * P64_1) & M64
        if n > 32:
            if n > 64:
                if n > 96:
                    acc += _mix16(data, 48, 96) + _mix16(data, n - 64, 112)
                acc += _mix16(data, 32, 64) + _mix16(data, n - 48, 80)
            acc += _mix16(data, 16, 32) + _mix16(data, n - 32, 48)
        acc += _mix16(data, 0, 0) + _mix16(data, n - 16, 16)
        return _avalanche(acc & M64)
    if n <= 240:
        acc = (n * P64_1) & M64
        for i in range(8):
            acc += _mix16(data, 16 * i, 16 * i)
        acc = _avalanche(acc & M64)
        acc_end = _mix16(data, n - 16, 136 - 17)
        for i in range(8, n // 16):
            acc_end += _mix16(data, 16 * i, 16 * (i - 8) + 3)
        return _avalanche((acc + acc_end) & M64)
    # long input: 8 accumulators over 64-byte stripes
    acc = [P32_3, P64_1, P64_2, P64_3, P64_4, P32_2, P64_5, P32_1]
    secret_size = len(SECRET)
    stripes_per_block = (secret_size - 64) // 8
    block_len = 64 * stripes_per_block

    def accumulate_512(i, s):
        for lane in range(8):
            v = _r64(data, i + 8 * lane)
            key = v ^ _r64(SECRET, s + 8 * lane)
            acc[lane ^ 1] = (acc[lane ^ 1] + v) & M64
            acc[lane] = ((key & 0xFFFFFFFF) * (key >> 32) + acc[lane]) & M64

    def scramble():
        for lane in range(8):
            a = _xorshift(acc[lane], 47) ^ _r64(SECRET, secret_size - 64 + 8 * lane)
            acc[lane] = (a * P32_1) & M64

    nb_blocks = (n - 1) // block_len
    for b in range(nb_blocks):
        for s in range(stripes_per_block):
            accumulate_512(b * block_len + 64 * s, 8 * s)
        scramble()
    nb_stripes = ((n - 1) - block_len * nb_blocks) // 64
    for s in range(nb_stripes):
        accumulate_512(nb_blocks * block_len + 64 * s, 8 * s)
    accumulate_512(n - 64, secret_size - 64 - 7)
    result = (n * P64_1) & M64
    for i in range(4):
        result += _mul128_fold64(acc[2 * i] ^ _r64(SECRET, 11 + 16 * i), acc[2 * i + 1] ^ _r64(SECRET, 11 + 16 * i + 8))
    return _avalanche(result & M64)
