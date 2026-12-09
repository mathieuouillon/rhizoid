// Serves the files of a directory over HTTP with byte ranges, as a file
// server does: HEAD and GET, one range a request (206, with Content-Range),
// several refused (416: the client then asks for one at a time), an ETag
// that If-Match must match. For the WASM test of `AsyncHttpSource`, which
// reads through Node's `fetch` (CI's `wasm` job): no CORS preflight is
// answered, so a browser could not use it. Node, no packages.
//
//   node tools/range-server.mjs crates/rhizoid-io/tests/data 8787
import { createServer } from "node:http";
import { readFileSync, statSync } from "node:fs";
import { join, normalize } from "node:path";

const [dir, port] = process.argv.slice(2);
if (!dir || !port) {
  console.error("usage: node tools/range-server.mjs DIRECTORY PORT");
  process.exit(2);
}

createServer((req, res) => {
  const name = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname));
  const path = join(dir, name);
  let stat;
  try {
    stat = statSync(path);
  } catch {
    stat = null;
  }
  if (name.includes("..") || !stat || !stat.isFile()) {
    res.writeHead(404).end();
    return;
  }
  const etag = `"${stat.size}-${stat.mtimeMs}"`;
  const headers = {
    "Accept-Ranges": "bytes",
    ETag: etag,
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Expose-Headers": "Content-Range, Content-Length, ETag",
  };
  const match = req.headers["if-match"];
  if (match && match !== etag) {
    res.writeHead(412, headers).end();
    return;
  }
  const range = req.headers.range;
  if (req.method === "HEAD" || !range) {
    res.writeHead(200, { ...headers, "Content-Length": stat.size });
    res.end(req.method === "HEAD" ? undefined : readFileSync(path));
    return;
  }
  const one = /^bytes=(\d+)-(\d*)$/.exec(range);
  const start = one ? Number(one[1]) : NaN;
  const end = one && one[2] !== "" ? Math.min(Number(one[2]), stat.size - 1) : stat.size - 1;
  if (!one || start > end) {
    res.writeHead(416, { ...headers, "Content-Range": `bytes */${stat.size}` }).end();
    return;
  }
  const body = readFileSync(path).subarray(start, end + 1);
  res.writeHead(206, {
    ...headers,
    "Content-Length": body.length,
    "Content-Range": `bytes ${start}-${end}/${stat.size}`,
  });
  res.end(body);
}).listen(Number(port), "127.0.0.1", () => console.log(`serving ${dir} on 127.0.0.1:${port}`));
