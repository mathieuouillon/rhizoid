// The measurements of docs/benchmarks/results.mdx, in seconds: the output of
// crates/rhizoid-io/benches/compare.py on 29 November 2026 (commit 9fc7a83,
// AMD Ryzen 5 2600, Ubuntu 24.04 under WSL 2).
export default [
  { name: 'open, tree', rhizoid: 7.14e-6, uproot: 214e-6, root: 102e-6 },
  { name: 'open, RNTuple', rhizoid: 7.09e-6, uproot: 199e-6, root: 74e-6 },
  { name: 'floats, tree, zlib', rhizoid: 1.28e-3, uproot: 6.0e-3, root: 46.5e-3 },
  { name: 'floats, tree, LZ4', rhizoid: 1.6e-3, uproot: 5.9e-3, root: 47.2e-3 },
  { name: 'floats, RNTuple', rhizoid: 4.48e-3, uproot: 7.6e-3, root: 67.0e-3 },
  { name: 'jagged, tree, zlib', rhizoid: 23.6e-3, uproot: 44.4e-3, root: 352.4e-3 },
  { name: 'jagged, tree, LZ4', rhizoid: 11.7e-3, uproot: 24.4e-3, root: 332.8e-3 },
  { name: 'jagged, RNTuple', rhizoid: 29.1e-3, uproot: 42.8e-3, root: 288.6e-3 },
  { name: 'write tree, zlib', rhizoid: 18.5e-3, uproot: 24.9e-3, root: 47.3e-3 },
  { name: 'write tree, LZ4', rhizoid: 6.7e-3, uproot: 6.3e-3, root: 41.4e-3 },
];
