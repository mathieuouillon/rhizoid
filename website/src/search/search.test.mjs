// npm test

import assert from 'node:assert/strict';
import test from 'node:test';

import { find, marked, prepare, words } from './find.mjs';
import { sections, text } from './plugin.mjs';

const PAGE = `<nav>Guides</nav><article><div class="breadcrumbs">Guides</div>
<header><h1>Reading <code>TTree</code>s</h1></header><p>Columns of a tree.</p>
<h2 class="anchor" id="types">Types &amp; arrays<a href="#types" class="hash-link" title="Direct link">&#8203;</a></h2>
<p>A <code>Vec&lt;f32&gt;</code> per branch.</p><svg><text>picture</text></svg><pre><code><span>let</span> <span>x</span>;</code></pre>
<h3 class="anchor" id="jagged">Jagged</h3><p>One slice per entry.</p><footer>Edit this page</footer></article>`;

test('text is what a reader sees', () => {
  assert.equal(text('a<b>b</b>&lt;c&gt; &#x2026;<p>d</p>e<script>no</script>'), 'ab<c> … d e');
});

test('a page is its sections', () => {
  assert.deepEqual(sections(PAGE, '/r/trees/'), [
    { url: '/r/trees/', page: 'Reading TTrees', heading: '', text: 'Columns of a tree.' },
    {
      url: '/r/trees/#types',
      page: 'Reading TTrees',
      heading: 'Types & arrays',
      text: 'A Vec<f32> per branch. let x;',
    },
    { url: '/r/trees/#jagged', page: 'Reading TTrees', heading: 'Jagged', text: 'One slice per entry.' },
  ]);
  assert.deepEqual(sections('<main>no article</main>', '/'), []);
});

test('every word is needed, and headings come first', () => {
  const index = prepare(sections(PAGE, '/r/trees/'));
  const urls = (q) => find(index, q).map((r) => r.url);
  assert.deepEqual(urls('jagged'), ['/r/trees/#jagged']);
  assert.deepEqual(urls('JAG'), ['/r/trees/#jagged'], 'as it is typed');
  assert.deepEqual(urls('agged'), [], 'words from their start');
  assert.deepEqual(urls('vec<f32>'), ['/r/trees/#types']);
  assert.deepEqual(urls('jagged nothing'), []);
  assert.equal(urls('reading')[0], '/r/trees/', "a page's own section for its title");
  assert.equal(urls('arrays reading')[0], '/r/trees/#types');
  assert.deepEqual(urls('  <>  '), []);
  assert.equal(find(index, 'per', 1).length, 1);
});

test('names are found by their parts, whole titles first', () => {
  const page = (name, body) => ({ url: `/${name}`, page: name, heading: '', text: body });
  const index = prepare([
    page('Convert a tree to an RNTuple', 'RNTuple'),
    page('RNTuple', 'LimitExceeded is a kind'),
    page('Other', 'a hyperlimit'),
  ]);
  const urls = (q) => find(index, q).map((r) => r.url);
  assert.deepEqual(urls('limit exceeded'), ['/RNTuple']);
  assert.deepEqual(urls('limitexc'), ['/RNTuple']);
  assert.equal(urls('rntuple')[0], '/RNTuple');
});

test('queries are words, not patterns', () => {
  assert.deepEqual(words('Vec<f32>, (a|b)*'), ['vec', 'f32', 'a', 'b']);
  const hits = marked('A Vec<f32> and vectors', 'vec (').filter((p) => p.hit);
  assert.deepEqual(hits.map((p) => p.text), ['Vec', 'vec']);
  assert.deepEqual(marked('plain', ''), [{ text: 'plain', hit: false }]);
});
