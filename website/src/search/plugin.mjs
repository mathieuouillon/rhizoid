// The search index: every section of every page, taken from the built HTML
// and written to search-index.json, which the search bar (src/theme/SearchBar)
// loads when it is first used.

import { readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ' };

/** The text of a piece of HTML. */
export function text(html) {
  return html
    .replace(/<(script|style|svg|button)\b[\s\S]*?<\/\1>/g, ' ')
    .replace(/<a [^>]*class="[^"]*hash-link[^"]*"[\s\S]*?<\/a>/g, '')
    // Inline elements join words, the others part them.
    .replace(/<\/?(a|b|code|em|i|span|strong)\b[^>]*>/g, '')
    .replace(/<[^>]*>/g, ' ')
    .replace(/&(?:#x([0-9a-f]+)|#(\d+)|(\w+));/gi, (all, hex, dec, name) =>
      hex
        ? String.fromCodePoint(parseInt(hex, 16))
        : dec
          ? String.fromCodePoint(Number(dec))
          : (ENTITIES[name] ?? all),
    )
    .replace(/[​﻿]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

/** The sections of a page: its title and what follows, then each heading. */
export function sections(html, url) {
  const start = html.indexOf('<h1');
  const end = html.indexOf('</article>');
  if (start < 0 || end < start) {
    return [];
  }
  const article = html.slice(start, end).split('<footer')[0];
  const pieces = article.split(/(?=<h[1-3][\s>])/);
  const page = text(/<h1[^>]*>([\s\S]*?)<\/h1>/.exec(article)?.[1] ?? '');
  return pieces.flatMap((piece) => {
    const heading = /^<h([1-3])([^>]*)>([\s\S]*?)<\/h\1>/.exec(piece);
    if (!heading) {
      return [];
    }
    const id = /\bid="([^"]+)"/.exec(heading[2])?.[1];
    const top = heading[1] === '1';
    return [
      {
        url: top || !id ? url : `${url}#${id}`,
        page,
        heading: top ? '' : text(heading[3]),
        text: text(piece.slice(heading[0].length)),
      },
    ];
  });
}

export default function search() {
  return {
    name: 'rhizoid-search',
    async postBuild({ outDir, routesPaths, baseUrl }) {
      const index = [];
      for (const route of routesPaths) {
        if (route.endsWith('404.html')) {
          continue;
        }
        const file = path.join(outDir, route.slice(baseUrl.length), 'index.html');
        const html = await readFile(file, 'utf8').catch(() => '');
        index.push(...sections(html, route.endsWith('/') ? route : `${route}/`));
      }
      // A change of Docusaurus's markup must not leave an empty search.
      if (index.length < routesPaths.length * 2 || index.some((s) => !s.page)) {
        throw new Error(`the search index has ${index.length} sections of ${routesPaths.length} pages`);
      }
      await writeFile(path.join(outDir, 'search-index.json'), JSON.stringify(index));
    },
  };
}
