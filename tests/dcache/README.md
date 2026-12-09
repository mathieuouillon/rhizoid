# A real dCache for the dcap client

The CI job `dcache` (`.github/workflows/dcache.yml`) runs dCache's official
image, puts test files in it and reads them with rhizoid's `dcap://`
client (`served::dcache` in `crates/rhizoid-io/tests/dcap.rs`). It runs
weekly, by hand, and on pull requests that change the client or these
files. The image is for linux/amd64 only.

## How the job runs it

- PostgreSQL 17, a service container of the job on `localhost:5432`: user
  `dcache`, password `let-me-in`, database `chimera` (dCache's namespace).
- `docker run --network host … dcache/dcache:12.1.1 dcacheDomain`: the
  container shares the runner's network, so the pool's address that the
  door gives the client is one the client reaches, and dCache reaches
  PostgreSQL on `localhost`. `docker-layout.conf` is mounted where the
  image's `dcache.conf` points (`dcache.layout=docker-layout`), `init.sh`
  in `/dcache.init.d/`, which the image's `/run.sh` sources before it
  starts the domain given as its argument.
- `seed.sh` waits (5 minutes at most) until an upload over WebDAV
  succeeds, uploads the fixtures, then waits for the dcap door's port.
- The tests read `RHIZOID_DCAP_URL=dcap://localhost:22125/data`; the
  shrink test runs `RHIZOID_DCAP_SHRINK`, the absolute path of
  `shrink.sh` (cargo runs tests from `crates/rhizoid-io`). It leaves the
  copy broken: running it again needs a fresh dCache.
- The job checks that the three tests ran: a filter that matches none
  passes.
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
- `[dcacheDomain/gplazma]`: login; the doors here take anonymous users.
- `[dcacheDomain/pool]`, `pool.name = pool1`, `pool.path = /pool`: one
  pool, its files in the container's `/pool` (the image's volume, owned by
  the `dcache` user). The pool waits for dcap clients (passive movers,
  dCache's only kind since 9.0).
- `[dcacheDomain/dcap]`, `dcap.authn.protocol = plain`: a dcap door without
  authentication, on port 22125; `dcap.authz.anonymous-operations = FULL`:
  anonymous clients may read (and write).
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

## `shrink.sh`

Cuts the pool's copy of `shrink.bin` (300001 bytes, the only file of that
size) to 100000 bytes while a test has it open, as a damaged or replaced
copy would be: dCache then ends a vector read early, which the client must
report at once rather than wait for bytes that do not come.

## Not covered

`gsidcap://`: see item 3 of [ROADMAP.md](../../ROADMAP.md).
