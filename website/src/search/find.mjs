// Searching the index: every word of the query must be in a section (its
// page's title, its heading or its text); those with them in a heading first.

/** The words of a query or a title; `Vec<f32>` is `vec` and `f32`. */
export function words(s) {
  return s.toLowerCase().match(/[\p{L}\p{N}_]+/gu) ?? [];
}

/** Where `word` starts a word of `s`, or -1: after anything but a letter or a
 * digit, or at a capital (`exceeded` in `LimitExceeded`). */
function at(s, lower, word) {
  for (let i = lower.indexOf(word); i >= 0; i = lower.indexOf(word, i + 1)) {
    const before = s[i - 1] ?? ' ';
    if (!/[\p{L}\p{N}]/u.test(before) || (/\p{Lu}/u.test(s[i]) && /\p{Ll}/u.test(before))) {
      return i;
    }
  }
  return -1;
}

/** Each section, with what is searched in it. */
export function prepare(sections) {
  return sections.map((s) => ({
    ...s,
    in: {
      heading: s.heading.toLowerCase(),
      page: s.page.toLowerCase(),
      text: s.text.toLowerCase(),
    },
    // The fewer words a title has, the more one of them says of it.
    length: { heading: words(s.heading).length || 1, page: words(s.page).length || 1 },
  }));
}

/** The best sections for a query, at most `most`. */
export function find(prepared, query, most = 8) {
  const wanted = words(query);
  if (!wanted.length) {
    return [];
  }
  const found = [];
  for (const section of prepared) {
    const place = (field, word) => at(section[field], section.in[field], word);
    let score = 0;
    let first = -1;
    for (const word of wanted) {
      const inHeading = place('heading', word) >= 0;
      const inPage = place('page', word) >= 0;
      const inText = place('text', word);
      if (!inHeading && !inPage && inText < 0) {
        score = 0;
        break;
      }
      score += inHeading ? 10 + 10 / section.length.heading : 0;
      // A page's own section stands for its title.
      score += inPage ? (section.heading ? 3 : 12 + 12 / section.length.page) : 0;
      score += inText >= 0 ? 2 : 0;
      if (first < 0) {
        first = inText;
      }
    }
    if (score > 0) {
      found.push({ section, score, first });
    }
  }
  found.sort((a, b) => b.score - a.score);
  return found.slice(0, most).map(({ section, first }) => ({
    url: section.url,
    page: section.page,
    heading: section.heading,
    snippet: snippet(section.text, first),
  }));
}

/** Some text around `place`. */
function snippet(text, place) {
  const from = place < 60 ? 0 : text.indexOf(' ', place - 50) + 1;
  const cut = text.slice(from, from + 140);
  return (from > 0 ? '… ' : '') + cut + (from + 140 < text.length ? ' …' : '');
}

/** `s` in pieces, those that start with a word of the query marked. */
export function marked(s, query) {
  const wanted = words(query);
  if (!wanted.length) {
    return [{ text: s, hit: false }];
  }
  const pattern = new RegExp(`(?<![\\p{L}\\p{N}])(${wanted.join('|')})`, 'giu');
  return s.split(pattern).map((text, i) => ({ text, hit: i % 2 === 1 }));
}
