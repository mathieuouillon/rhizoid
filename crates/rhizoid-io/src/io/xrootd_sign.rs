//! Signed requests (`kXR_sigver`): the client side of XRootD's
//! `XrdSecProtect`, as `XrdSecProtect.cc` and `XrdSecProtector.cc` (6.2.1)
//! have it.
//!
//! A server configured with `sec.level` says, in its `kXR_protocol`
//! answer, which requests it wants signed: a level (compatible, standard,
//! intense, pedantic) that picks a column of XRootD's table, then
//! overrides per request. Once the client has logged in by a protocol
//! that has a session key (`gsi` here), each request that must be is
//! preceded by a `kXR_sigver` request on the same stream: a sequence
//! number, and the SHA-256 of that number, the request's 24-byte header
//! and its data, encrypted with the session key. A server that forces
//! signing (`force`) also wants it from logins without a key (`unix`,
//! `ztn`): the hash is then sent as it is. Writes' data is hashed only when
//! the server asks for it (`kXR_secOData`).
//!
//! The server reads a `kXR_sigver` and the request after it together, in
//! the order they are sent, and wants the sequence numbers to grow: the
//! connection signs and writes both under one lock.

use std::io;

use sha2::{Digest as _, Sha256};

/// The first request code (`kXR_auth`) and the one after the last
/// (`kXR_REQFENCE`, XProtocol.hh:146): the table has one entry per code.
const FIRST_REQUEST: u16 = 3000;
const REQUESTS: usize = 33;

// Request codes looked at (`XRequestTypes`).
const OPEN: u16 = 3010;
const QUERY: u16 = 3001;
const SET: u16 = 3018;
const WRITE: u16 = 3019;
const PGWRITE: u16 = 3026;
const SIGVER: u16 = 3029;

// Signing needs (`kXR_signIgnore`, `kXR_signLikely`, `kXR_signNeeded`).
const IGNORE: u8 = 0;
const LIKELY: u8 = 1;
const NEEDED: u8 = 2;

/// The highest level (`kXR_secPedantic`).
const PEDANTIC: u8 = 4;

// Options (`kXR_secOData`, `kXR_secOFrce`).
const SIGN_DATA: u8 = 0x01;
const FORCE: u8 = 0x02;

// `kXR_sigver`'s fields: `kXR_secver_0`, `kXR_nodata`, `kXR_SHA256`.
const SIGVER_VERSION: u8 = 0;
const NO_DATA: u8 = 1;
const SHA256: u8 = 0x01;

/// The `kXR_open` options that change a file (`kXR_delete`, `kXR_new`,
/// `kXR_open_updt`, `kXR_open_apnd`).
const OPEN_CHANGES: u16 = 0x0002 | 0x0008 | 0x0020 | 0x0200;

/// XRootD's table (`secTable`, XrdSecProtect.cc:103): for each level
/// from compatible to pedantic, what each request code from `kXR_auth`
/// needs. Codes it does not list (`kXR_writev`, `kXR_clone`) need nothing.
const TABLE: [[u8; REQUESTS]; 4] = {
    // Per code: compatible, standard, intense, pedantic.
    const ROWS: [(u16, [u8; 4]); 31] = [
        (3000, [IGNORE, IGNORE, IGNORE, IGNORE]), // kXR_auth
        (3024, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_bind
        (3002, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_chmod
        (3012, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_chkpoint
        (3003, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_close
        (3004, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_dirlist
        (3023, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_endsess
        (3020, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_fattr
        (3005, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_gpfile
        (3027, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_locate
        (3007, [IGNORE, IGNORE, IGNORE, IGNORE]), // kXR_login
        (3008, [IGNORE, NEEDED, NEEDED, NEEDED]), // kXR_mkdir
        (3009, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_mv
        (3010, [LIKELY, NEEDED, NEEDED, NEEDED]), // kXR_open
        (3030, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_pgread
        (3026, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_pgwrite
        (3011, [IGNORE, IGNORE, IGNORE, IGNORE]), // kXR_ping
        (3021, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_prepare
        (3006, [IGNORE, IGNORE, IGNORE, IGNORE]), // kXR_protocol
        (3001, [IGNORE, IGNORE, LIKELY, NEEDED]), // kXR_query
        (3013, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_read
        (3025, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_readv
        (3014, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_rm
        (3015, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_rmdir
        (3018, [LIKELY, LIKELY, NEEDED, NEEDED]), // kXR_set
        (3029, [IGNORE, IGNORE, IGNORE, IGNORE]), // kXR_sigver
        (3017, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_stat
        (3022, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_statx
        (3016, [IGNORE, IGNORE, IGNORE, NEEDED]), // kXR_sync
        (3028, [NEEDED, NEEDED, NEEDED, NEEDED]), // kXR_truncate
        (3019, [IGNORE, IGNORE, NEEDED, NEEDED]), // kXR_write
    ];
    let mut table = [[IGNORE; REQUESTS]; 4];
    let mut row = 0;
    while row < ROWS.len() {
        let (code, needs) = ROWS[row];
        let index = (code - FIRST_REQUEST) as usize;
        let mut level = 0;
        while level < 4 {
            table[level][index] = needs[level];
            level += 1;
        }
        row += 1;
    }
    table
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// What a server asks of signatures in its `kXR_protocol` answer
/// (`ServerResponseReqs_Protocol`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Requirements {
    /// `seclvl`: 0 (none) to 4 (pedantic).
    level: u8,
    /// `secopt`: [`SIGN_DATA`], [`FORCE`].
    options: u8,
    /// `secvec`: request index (code less 3000) and need, per entry.
    overrides: Vec<(u8, u8)>,
}

impl Requirements {
    /// Reads the requirements in a `kXR_protocol` answer's body, after its
    /// version and flags: a bind block (`'B'`, which is skipped), then a
    /// security block (`'S'`), as `XrdClXRootDTransport::ProcessProtocolBody`
    /// reads them. `None` when the server sends none.
    pub(super) fn parse(body: &[u8]) -> io::Result<Option<Self>> {
        let mut rest = body.get(8..).unwrap_or_default();
        // `ServerResponseBifs_Protocol`: 'B', a reserved byte, the length
        // of what follows (two bytes).
        if let [b'B', _, high, low, tail @ ..] = rest {
            let len = usize::from(u16::from_be_bytes([*high, *low]));
            rest = tail.get(len..).ok_or_else(|| {
                invalid("the server's kXR_protocol answer cuts its bind preferences short")
            })?;
        }
        // 'S', reserved, version, options, level, number of overrides.
        let [b'S', _, _, options, level, count, tail @ ..] = rest else {
            return Ok(None);
        };
        let entries = tail.get(..usize::from(*count) * 2).ok_or_else(|| {
            invalid(format!(
                "the server's kXR_protocol answer announces {count} signing requirements and \
                 holds {}",
                tail.len() / 2
            ))
        })?;
        Ok(Some(Self {
            level: *level,
            options: *options,
            overrides: entries
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[index, need]| (index, need))
                .collect(),
        }))
    }
}

/// What signs: the session key of the login (`XrdSecProtocol::Encrypt`),
/// or nothing, the hash then going as it is.
pub(super) enum Key {
    /// The AES-128 key of a GSI login.
    #[cfg(feature = "xrootd-gsi")]
    Gsi(super::xrootd_gsi::SessionKey),
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

/// Signs the requests of one connection after its login
/// (`XrdSecProtect` made by `XrdSecProtector::New4Client`).
#[derive(Debug)]
pub(super) struct Signer {
    /// Per request code from `kXR_auth`: what it needs.
    needs: [u8; REQUESTS],
    /// Whether a write's data is hashed (`kXR_secOData`).
    sign_data: bool,
    key: Option<Key>,
    /// The next sequence number: from 1, as XRootD's client starts.
    next: u64,
}

impl Signer {
    /// The signer for a server's requirements and a login's key, if
    /// requests are to be signed: the server asks for some, and the login
    /// has a key, or the server forces signing without one.
    pub(super) fn new(requirements: &Requirements, key: Option<Key>) -> Option<Self> {
        let Requirements {
            level,
            options,
            overrides,
        } = requirements;
        if *level == 0 && overrides.is_empty() {
            return None;
        }
        if key.is_none() && options & FORCE == 0 {
            return None;
        }
        // `SetProtection`. Level 0 with overrides (which XRootD reads out
        // of its table) starts from nothing needed.
        let mut needs = match level {
            0 => [IGNORE; REQUESTS],
            l => TABLE
                .get(usize::from((*l).min(PEDANTIC) - 1))
                .copied()
                .unwrap_or([IGNORE; REQUESTS]),
        };
        for &(index, need) in overrides {
            if let Some(slot) = needs.get_mut(usize::from(index)) {
                *slot = need.min(NEEDED);
            }
        }
        Some(Self {
            needs,
            sign_data: options & SIGN_DATA != 0,
            key,
            next: 1,
        })
    }

    /// Whether `request` (its header and data) must be signed
    /// (`XrdSecProtect::Screen`).
    fn needs(&self, request: &[u8]) -> bool {
        let field = |at: usize| {
            request
                .get(at..at + 2)
                .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
        };
        let code = field(2);
        let need = code
            .checked_sub(FIRST_REQUEST)
            .and_then(|i| self.needs.get(usize::from(i)))
            .copied()
            .unwrap_or(IGNORE);
        match need {
            IGNORE => false,
            LIKELY => match code {
                // Opens that change the file.
                OPEN => field(6) & OPEN_CHANGES != 0,
                // `kXR_Qopaque`, `kXR_Qopaquf`, `kXR_Qopaqug`.
                QUERY => matches!(field(4), 16 | 32 | 64),
                // A `kXR_set` with a modifier.
                SET => request.get(19).is_some_and(|&m| m != 0),
                _ => true,
            },
            _ => true,
        }
    }

    /// The `kXR_sigver` request to send before `request` (its header and
    /// data), or `None` if it need not be signed (`XrdSecProtect::Secure`).
    pub(super) fn sign(&mut self, request: &[u8]) -> io::Result<Option<Vec<u8>>> {
        if !self.needs(request) {
            return Ok(None);
        }
        let header = request
            .get(..24)
            .ok_or_else(|| invalid("a request shorter than its header"))?;
        let dlen = header
            .get(20..24)
            .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let code = u16::from_be_bytes([header[2], header[3]]);
        let hash_data = dlen > 0 && (!matches!(code, WRITE | PGWRITE) || self.sign_data);
        let seqno = self.next;
        self.next = seqno
            .checked_add(1)
            .ok_or_else(|| io::Error::other("the signed requests' sequence numbers are used up"))?;
        let mut hasher = Sha256::new()
            .chain_update(seqno.to_be_bytes())
            .chain_update(header);
        if hash_data {
            let len = usize::try_from(dlen).unwrap_or(usize::MAX);
            let data = request
                .get(24..)
                .and_then(|d| d.get(..len))
                .ok_or_else(|| invalid("a request shorter than its data length"))?;
            hasher.update(data);
        }
        let hash: [u8; 32] = hasher.finalize().into();
        let signature = match &self.key {
            None => hash.to_vec(),
            #[cfg(feature = "xrootd-gsi")]
            Some(Key::Gsi(key)) => key.encrypt(&hash)?,
            #[cfg(not(feature = "xrootd-gsi"))]
            Some(key) => match *key {},
        };
        Ok(Some(sigver(header, seqno, !hash_data, &signature)))
    }
}

/// A `kXR_sigver` request (`ClientSigverRequest`) for the request whose
/// header is `header`, then its signature.
fn sigver(header: &[u8], seqno: u64, no_data: bool, signature: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + signature.len());
    out.extend_from_slice(header.get(..2).unwrap_or(&[0, 0]));
    out.extend_from_slice(&SIGVER.to_be_bytes());
    // `expectrid`: the request's code, as sent.
    out.extend_from_slice(header.get(2..4).unwrap_or(&[0, 0]));
    out.push(SIGVER_VERSION);
    out.push(if no_data { NO_DATA } else { 0 });
    out.extend_from_slice(&seqno.to_be_bytes());
    out.push(SHA256);
    out.extend_from_slice(&[0; 3]);
    // A hash, or its encryption: tens of bytes.
    let len = u32::try_from(signature.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(signature);
    out
}

/// What reads a server's bytes, for the fuzz target `xrootd_responses`.
#[cfg(feature = "_fuzz")]
pub(super) fn fuzz_parsers(data: &[u8]) {
    if let Ok(Some(r)) = Requirements::parse(data)
        && let Some(mut signer) = Signer::new(&r, None)
    {
        let _ = signer.sign(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirements(level: u8, options: u8, overrides: &[(u8, u8)]) -> Requirements {
        Requirements {
            level,
            options,
            overrides: overrides.to_vec(),
        }
    }

    fn request(code: u16, params: [u8; 16], data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x12, 0x34];
        out.extend_from_slice(&code.to_be_bytes());
        out.extend_from_slice(&params);
        out.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    fn open(options: u16) -> Vec<u8> {
        let mut p = [0u8; 16];
        p[2..4].copy_from_slice(&options.to_be_bytes());
        request(OPEN, p, b"/f")
    }

    #[test]
    fn requirements_are_read_after_a_bind_block() {
        let mut body = vec![0, 0, 5, 0x20, 0, 0, 0, 1];
        assert_eq!(Requirements::parse(&body).expect("none"), None);
        body.extend_from_slice(b"B\0\0\x03a,b");
        body.extend_from_slice(&[b'S', 0, 0, 0x03, 2, 1, 13, 2]);
        assert_eq!(
            Requirements::parse(&body).expect("some"),
            Some(requirements(2, 3, &[(13, 2)]))
        );
        body.pop();
        assert_eq!(
            Requirements::parse(&body).expect_err("short").to_string(),
            "the server's kXR_protocol answer announces 1 signing requirements and holds 0"
        );
    }

    #[test]
    fn what_is_signed_follows_xrootds_table() {
        let no_key = |level, overrides: &[(u8, u8)]| {
            Signer::new(&requirements(level, FORCE, overrides), None).expect("a signer")
        };
        // No requirement, or no key and no force: nothing is signed.
        assert!(Signer::new(&requirements(0, FORCE, &[]), None).is_none());
        assert!(Signer::new(&requirements(4, SIGN_DATA, &[]), None).is_none());

        let read = request(3013, [0; 16], &[]);
        let truncate = request(3028, [0; 16], &[]);
        let compatible = no_key(1, &[]);
        assert!(!compatible.needs(&open(0x0010 | 0x0400)), "open to read");
        assert!(compatible.needs(&open(0x0020 | 0x0400)), "open to update");
        assert!(compatible.needs(&open(0x0002 | 0x0020 | 0x0100)), "new");
        assert!(!compatible.needs(&read));
        assert!(compatible.needs(&truncate));
        let standard = no_key(2, &[]);
        assert!(standard.needs(&open(0x0010)));
        assert!(!standard.needs(&read));
        // Levels past pedantic are pedantic.
        assert!(no_key(9, &[]).needs(&read));
        // Overrides: kXR_read (13) needed, kXR_truncate (28) ignored,
        // needs past 2 are 2, indexes past the table are dropped.
        let changed = no_key(1, &[(13, 7), (28, 0), (200, 2)]);
        assert!(changed.needs(&read));
        assert!(!changed.needs(&truncate));
        // Queries and sets that change something.
        let intense = no_key(3, &[]);
        let mut query = [0u8; 16];
        query[..2].copy_from_slice(&16u16.to_be_bytes());
        assert!(intense.needs(&request(QUERY, query, &[])));
        query[..2].copy_from_slice(&3u16.to_be_bytes());
        assert!(!intense.needs(&request(QUERY, query, &[])));
        let mut set = [0u8; 16];
        assert!(!compatible.needs(&request(SET, set, &[])));
        set[15] = 1;
        assert!(compatible.needs(&request(SET, set, &[])));
        // Codes outside the table.
        assert!(!no_key(4, &[]).needs(&request(2999, [0; 16], &[])));
        assert!(!no_key(4, &[]).needs(&request(3031, [0; 16], &[])));
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().fold(String::new(), |mut hex, b| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
            hex
        })
    }

    /// `kXR_sigver` requests as XRootD 6.2.1's own `XrdSecProtect::Secure`
    /// makes them (through `XrdSecGetProtection`, with a login protocol
    /// that has no key and a server that forces signing): printed by
    /// `tests/data/gsi/xrootd-6.2.1/sigver.cc`, built against Homebrew's
    /// XRootD.
    #[test]
    fn sigver_requests_are_xrootds_byte_for_byte() {
        let new = open(0x0002 | 0x0020 | 0x0100);
        let read = open(0x0010 | 0x0400);
        let write = request(WRITE, [0; 16], b"data");
        let truncate = request(3028, [0; 16], &[]);
        let mut compatible = Signer::new(&requirements(1, FORCE, &[]), None).expect("signer");
        assert_eq!(
            hex(&compatible.sign(&new).expect("signed").expect("needed")),
            "12340bd50bc2000000000000000000010100000000000020\
             c1c671b07e9155e8100a3bc41e481a56fa6ff82c37bae5855ce8835fe322b028"
        );
        assert_eq!(compatible.sign(&read).expect("signed"), None);
        // A write: its data is not hashed (kXR_nodata) unless asked for;
        // the numbers grow.
        let mut intense = Signer::new(&requirements(3, FORCE, &[]), None).expect("signer");
        assert_eq!(
            hex(&intense.sign(&write).expect("signed").expect("needed")),
            "12340bd50bcb000100000000000000010100000000000020\
             c71af95d1876d5c3bd256533c81dffea1c5b5551d1391528b55c5bf0d196df72"
        );
        assert_eq!(
            hex(&intense.sign(&write).expect("signed").expect("needed")),
            "12340bd50bcb00010000000000000002010000000000002025fb75747e514b5c\
             55844394b123dab1bc00af2d6172bed28677d0b7ca734351"
        );
        let mut with_data =
            Signer::new(&requirements(3, FORCE | SIGN_DATA, &[]), None).expect("signer");
        assert_eq!(
            hex(&with_data.sign(&write).expect("signed").expect("needed")),
            "12340bd50bcb000000000000000000010100000000000020\
             db89de04d35e00ba75f88dc759f8fdda50433c8f82db47413c27762b2e7fc049"
        );
        // A request without data is flagged kXR_nodata too.
        assert_eq!(
            hex(&with_data.sign(&truncate).expect("signed").expect("needed")),
            "12340bd50bd4000100000000000000020100000000000020\
             d311181b95db49ab9496105061b4d7152814433a57e06b3adef4defd05459b79"
        );
    }

    /// Each option of an open that changes the file makes it signed, at
    /// the compatible level; a request cut after its options is screened by
    /// them, and refused.
    #[test]
    fn every_option_that_changes_a_file_is_signed() {
        let compatible = Signer::new(&requirements(1, FORCE, &[]), None).expect("a signer");
        for bit in [0x0002, 0x0008, 0x0020, 0x0200] {
            assert!(compatible.needs(&open(bit)), "{bit:#06x}");
        }
        assert!(!compatible.needs(&open(0x0010 | 0x0400 | 0x0100)));
        let mut signer = Signer::new(&requirements(1, FORCE, &[]), None).expect("a signer");
        let e = signer.sign(&open(0x0002)[..8]).expect_err("cut short");
        assert_eq!(e.to_string(), "a request shorter than its header");
    }
}
