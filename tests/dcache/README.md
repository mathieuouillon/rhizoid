# A real dCache for the dcap and XRootD clients

The CI job `dcache` (`.github/workflows/dcache.yml`) runs dCache's official
image, puts test files in it and reads them with rhizoid's clients:
`dcap://` and `gsidcap://` (`served::dcache` in
`crates/rhizoid-io/tests/dcap.rs`), and `root://` logging in by GSI over
TLS (`dcache` in `crates/rhizoid-io/tests/xrootd.rs`). It runs weekly, by
hand, and on pull requests that change the clients or these files. The
image is for linux/amd64 only.

## How the job runs it

- `pki.sh` makes a test PKI with openssl in the runner's temporary
  directory (see below); the host key is given to dCache's user (994 in
  the image) alone.
- PostgreSQL 17, a service container of the job on `localhost:5432`: user
  `dcache`, password `let-me-in`, database `chimera` (dCache's namespace).
- `docker run --network host … dcache/dcache:12.1.1 dcacheDomain`: the
  container shares the runner's network, so the pool's address that the
  door gives the client is one the client reaches, and dCache reaches
  PostgreSQL on `localhost`. `docker-layout.conf` is mounted where the
  image's `dcache.conf` points (`dcache.layout=docker-layout`), `init.sh`
  in `/dcache.init.d/`, which the image's `/run.sh` sources before it
  starts the domain given as its argument; `gplazma/` as `/gplazma`, and
  the PKI's `grid-security` as `/etc/grid-security`.
- `seed.sh` waits (5 minutes at most) until an upload over WebDAV
  succeeds, uploads the fixtures, then waits for the doors' ports (dcap
  22125, GSI dcap 22128, xrootd 1094).
- The tests read `RHIZOID_DCAP_URL=dcap://localhost:22125/data`; the
  shrink test runs `RHIZOID_DCAP_SHRINK`, the absolute path of
  `shrink.sh` (cargo runs tests from `crates/rhizoid-io`). It leaves the
  copy broken: running it again needs a fresh dCache.
- The `gsidcap://` tests read `RHIZOID_GSIDCAP_URL=gsidcap://localhost:22128/data`,
  the XRootD ones `RHIZOID_DCACHE_XROOTD_URL=root://localhost:1094//data`;
  both take their credentials from `RHIZOID_DCACHE_PKI`, the directory
  `pki.sh` made.
- The job checks that the six dcap tests and the three XRootD ones ran
  and that none said it was skipped: a filter that matches none passes,
  and so does a test whose variable is not set.
- The image is pinned by tag, PostgreSQL by major version.
- Whatever happens, the job prints dCache's log.

## `docker-layout.conf`, line by line

- `dcache.broker.scheme = none`: one domain, no message broker between
  domains.
- `dcache.enable.space-reservation = false`: no space manager.
- `dcache.db.host`, `dcache.db.user`, `dcache.db.password`: the PostgreSQL
  of every service that has a database (here the namespace,
  `pnfsmanager`), whose database name is `chimera` by default.
- `chimerashell.db.*`: the same database for the `chimera` shell that
  `init.sh` runs.
- `dcache.zookeeper.connection = localhost:2181`: the ZooKeeper that the
  domain runs itself (`[dcacheDomain/zookeeper]`).
- `[dcacheDomain]`: the domain, named on the image's command line.
- `[dcacheDomain/zookeeper]`: ZooKeeper, embedded.
- `[dcacheDomain/pnfsmanager]`: the namespace (Chimera, in PostgreSQL); it
  creates its tables at start (`dcache.db.schema.auto`, true by default).
- `[dcacheDomain/poolmanager]`: chooses the pool of each transfer; with no
  configuration every pool is in the group of the default link.
- `[dcacheDomain/gplazma]`: login, configured by the files of `gplazma/`
  (`gplazma.configuration.file`, `gplazma.multimap.file`,
  `gplazma.omnisession.file`). The anonymous doors take anonymous users
  without it.
- `[dcacheDomain/pool]`, `pool.name = pool1`, `pool.path = /pool`: one
  pool, its files in the container's `/pool` (the image's volume, owned by
  the `dcache` user). The pool waits for dcap clients (passive movers,
  dCache's only kind since 9.0).
- `[dcacheDomain/dcap]`, `dcap.authn.protocol = plain`: a dcap door without
  authentication, on port 22125; `dcap.authz.anonymous-operations = FULL`:
  anonymous clients may read (and write).
- A second `[dcacheDomain/dcap]`, `dcap.authn.protocol = gsi`: the GSI
  dcap door, on its default port 22128 (cell `DCap-gsi-<host>`); anonymous
  operations are refused (`NONE`, the default).
- `[dcacheDomain/xrootd]`, `xrootd.plugins = gplazma:gsi,authz:none`: an
  xrootd door on port 1094 that logs users in by GSI (dCache's own, in
  Java) and maps them by gPlazma; `xrootd.security.tls.mode = STRICT`
  with `xrootd.security.tls.require-login = true`: TLS from the start,
  which rhizoid starts again on the pool the door redirects to (its
  `pool.mover.xrootd.security.tls.mode` is `OPTIONAL` by default).
- `[dcacheDomain/webdav]`, `webdav.net.port = 8080`,
  `webdav.authn.protocol = http`: a plain HTTP WebDAV door;
  `webdav.authz.anonymous-operations = FULL`: anonymous uploads;
  `webdav.redirect.on-read = false`, `webdav.redirect.on-write = false`:
  the door passes the bytes itself instead of redirecting to the pool.

## `init.sh`

- `export JAVA=/usr/bin/java`: the Java the `dcache` and `chimera` scripts
  run.
- `dcache database update`: creates the namespace's tables now (the
  `chimera` shell needs them before `pnfsmanager` starts).
- `chimera` shell: tags the root as dCache's Helm chart does (`OSMTemplate`,
  `sGroup`: the storage class of new files), makes `/data` and lets anyone
  write there (anonymous users are `nobody`).

## `pki.sh`

Makes, with openssl, in the directory given (`$RUNNER_TEMP/pki` in the
job; nothing of it is committed):

- `grid-security/`: `hostcert.pem` and `hostkey.pem`, for `localhost`,
  `127.0.0.1` and every name and IPv4 address of the runner (the door
  redirects XRootD clients to the pool by one of them, checked over
  TLS); `certificates/`, the test authority as grid sites install it:
  `<hash>.0`, `.signing_policy` and `.namespaces` (dCache's default
  `dcache.authn.namespace-mode` requires both) and an empty revocation
  list `<hash>.r0` (`dcache.authn.crl-mode` requires one), by OpenSSL's
  hash and the one before 1.0, as the IGTF's packages do; `vomsdir/`,
  empty, without which the xrootd door does not start.
- `proxy.pem`: an RFC 3820 proxy (`proxyCertInfo`, its name the user's
  with a numeric CN), as `voms-proxy-init` writes it, of
  `/C=CH/O=rhizoid dcache/CN=rhizoid user`, whom gPlazma maps.
- `untrusted-proxy.pem`: a proxy of the same name, from an authority
  dCache does not trust.
- `unmapped-proxy.pem`: a proxy of `/C=CH/O=rhizoid dcache/CN=rhizoid
  stranger`, trusted, whom gPlazma does not map.

## `gplazma/`

- `gplazma.conf`: `auth optional x509` (the DN of the chain the door
  checked), `map requisite multimap`, `session requisite omnisession`.
- `multi-mapfile`: the user's DN to `username:rhizoid uid:1000
  gid:1000,true`. (dCache 12 has no `gridmap` plugin: `multimap` replaces
  it.)
- `omnisession.conf`: `DEFAULT read-only root:/ home:/`.

## What the real doors do

- gsidcap: a proxy of an untrusted authority makes the door close the
  connection after the TLS handshake, without an alert; an unmapped user
  is refused on the open, with code 2 and `internalError : login failed`
  (code 2 is also dCache's "no such file").
- xrootd: dCache's GSI uses a fixed 512-bit Diffie-Hellman group, which
  rhizoid takes over TLS only; it offers the digests `sha1:md5`; it
  refuses an untrusted authority with the GSI's own code 10026
  (`kGSErrError`, "no ca identity is recognized.") and an unmapped user
  with `kXR_NotAuthorized` ("login failed"). rhizoid says both are a
  refused login (`PermissionDenied`), not retried.

## `shrink.sh`

Cuts the pool's copy of `shrink.bin` (300001 bytes, the only file of that
size) to 100000 bytes while a test has it open, as a damaged or replaced
copy would be: dCache then ends a vector read early, which the client must
report at once rather than wait for bytes that do not come.
