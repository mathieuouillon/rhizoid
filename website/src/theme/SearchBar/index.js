// The search bar: a combobox over the index that src/search/plugin.mjs makes.

import React, { useEffect, useId, useRef, useState } from 'react';
import { useHistory, useLocation } from '@docusaurus/router';
import useBaseUrl from '@docusaurus/useBaseUrl';

import { find, marked, prepare } from '../../search/find.mjs';
import styles from './styles.module.css';

// Loaded once, when the bar is first used.
let loading;
function load(url) {
  loading ??= fetch(url)
    .then((r) => {
      if (!r.ok) {
        throw new Error(`${r.status}`);
      }
      return r.json();
    })
    .then(prepare)
    .catch((e) => {
      loading = undefined;
      throw e;
    });
  return loading;
}

function Marked({ text, query }) {
  return marked(text, query).map((p, i) => (p.hit ? <mark key={i}>{p.text}</mark> : p.text));
}

export default function SearchBar() {
  const indexUrl = useBaseUrl('/search-index.json');
  const history = useHistory();
  const location = useLocation();
  const id = useId();
  const root = useRef(null);
  const input = useRef(null);
  const [query, setQuery] = useState('');
  const [open, setOpen] = useState(false);
  const [index, setIndex] = useState(null);
  const [failed, setFailed] = useState(false);
  const [active, setActive] = useState(0);

  const results = index ? find(index, query) : [];
  const shown = open && query.trim() !== '';

  function start() {
    setOpen(true);
    if (!index) {
      load(indexUrl).then(
        (i) => {
          setIndex(i);
          setFailed(false);
        },
        () => setFailed(true),
      );
    }
  }

  function go(result) {
    setOpen(false);
    setQuery('');
    input.current?.blur();
    history.push(result.url);
  }

  // Elsewhere: closed.
  useEffect(() => {
    setOpen(false);
  }, [location.pathname, location.hash]);
  useEffect(() => {
    const away = (e) => {
      if (!root.current?.contains(e.target)) {
        setOpen(false);
      }
    };
    // `/` and Ctrl+K (Cmd+K) go to the bar.
    const shortcut = (e) => {
      const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName) || e.target.isContentEditable;
      const k = (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k';
      if (k || (e.key === '/' && !typing && !e.ctrlKey && !e.metaKey && !e.altKey)) {
        e.preventDefault();
        input.current?.focus();
        input.current?.select();
      }
    };
    document.addEventListener('mousedown', away);
    document.addEventListener('keydown', shortcut);
    return () => {
      document.removeEventListener('mousedown', away);
      document.removeEventListener('keydown', shortcut);
    };
  }, []);

  function onKeyDown(e) {
    if (e.key === 'Escape') {
      setOpen(false);
      input.current?.blur();
    } else if (results.length && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
      e.preventDefault();
      setOpen(true);
      const step = e.key === 'ArrowDown' ? 1 : results.length - 1;
      setActive((a) => (a + step) % results.length);
    } else if (e.key === 'Enter' && shown && results[active]) {
      e.preventDefault();
      go(results[active]);
    }
  }

  let message = null;
  if (failed) {
    message = 'The search index could not be loaded. (It exists in the built site only.)';
  } else if (!index) {
    message = 'Loading…';
  } else if (!results.length) {
    message = 'Nothing found.';
  }

  return (
    <div className={styles.search} ref={root}>
      <input
        ref={input}
        type="search"
        className={styles.input}
        placeholder="Search"
        aria-label="Search the documentation"
        role="combobox"
        aria-expanded={shown}
        aria-controls={`${id}-list`}
        aria-autocomplete="list"
        aria-activedescendant={shown && results.length ? `${id}-${active}` : undefined}
        autoComplete="off"
        spellCheck={false}
        value={query}
        onChange={(e) => {
          setQuery(e.target.value);
          setActive(0);
          start();
        }}
        onFocus={start}
        onKeyDown={onKeyDown}
      />
      <kbd className={styles.key} aria-hidden="true">
        /
      </kbd>
      {shown && (
        <div className={styles.results}>
          {message && (
            <p className={styles.message} role="status">
              {message}
            </p>
          )}
          <ul id={`${id}-list`} role="listbox" aria-label="Search results">
            {results.map((r, i) => (
              <li
                key={r.url}
                id={`${id}-${i}`}
                role="option"
                aria-selected={i === active}
                className={i === active ? styles.active : undefined}
                onMouseMove={() => setActive(i)}
                onClick={() => go(r)}
              >
                <span className={styles.title}>
                  <Marked text={r.heading || r.page} query={query} />
                </span>
                {r.heading && <span className={styles.page}>{r.page}</span>}
                <span className={styles.snippet}>
                  <Marked text={r.snippet} query={query} />
                </span>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}
