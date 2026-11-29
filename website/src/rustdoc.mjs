// The examples are doctests (crates/*/src/lib.rs includes these pages), so
// they are written as rustdoc reads them: shown here as rustdoc shows them,
// without attributes (`rust,no_run`) and without hidden lines (`# `).

/** @param {string} code */
function shown(code) {
  return code
    .split('\n')
    .filter((line) => !/^\s*#( |$)/.test(line))
    .map((line) => line.replace(/^(\s*)##/, '$1#'))
    .join('\n')
    .replace(/^\n+/, '')
    .trimEnd();
}

export default function rustdoc() {
  const visit = (node) => {
    if (node.type === 'code' && /^rust\b/.test(node.lang ?? '')) {
      node.lang = 'rust';
      node.value = shown(node.value);
    }
    node.children?.forEach(visit);
  };
  return visit;
}
