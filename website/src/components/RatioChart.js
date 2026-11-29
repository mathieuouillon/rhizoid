import React, { useState } from 'react';

// How many times longer each program takes than rhizoid, on a logarithmic
// axis: a dot per program and operation. The table next to it has the numbers.

const SERIES = [
  { key: 'uproot', label: 'uproot' },
  { key: 'root', label: 'ROOT' },
];
const WIDTH = 720;
const LEFT = 196;
const RIGHT = 24;
const TOP = 12;
const ROW = 32;
const DOMAIN = [0.5, 64];
const TICKS = [0.5, 1, 2, 4, 8, 16, 32, 64];

const x = (v) =>
  LEFT +
  ((Math.log(v) - Math.log(DOMAIN[0])) / (Math.log(DOMAIN[1]) - Math.log(DOMAIN[0]))) *
    (WIDTH - LEFT - RIGHT);

const time = (seconds) =>
  seconds >= 1e-3 ? `${(seconds * 1e3).toFixed(1)} ms` : `${(seconds * 1e6).toFixed(0)} µs`;

export default function RatioChart({ rows, caption }) {
  const [hover, setHover] = useState(null);
  const bottom = TOP + rows.length * ROW;
  const points = rows.flatMap((row, i) =>
    SERIES.map((s) => ({
      ...s,
      id: `${row.name}-${s.key}`,
      row,
      ratio: row[s.key] / row.rhizoid,
      cx: x(row[s.key] / row.rhizoid),
      cy: TOP + i * ROW + ROW / 2,
    })),
  );
  return (
    <figure className="chart">
      <div className="chart-legend">
        {SERIES.map((s) => (
          <span key={s.key}>
            <i className={`chart-dot chart-${s.key}`} aria-hidden="true" />
            {s.label}
          </span>
        ))}
      </div>
      <div className="chart-plot">
        <svg viewBox={`0 0 ${WIDTH} ${bottom + 48}`} role="img" aria-label={caption}>
          {TICKS.map((t) => (
            <g key={t}>
              <line
                className={t === 1 ? 'chart-one' : 'chart-grid'}
                x1={x(t)}
                x2={x(t)}
                y1={TOP}
                y2={bottom}
              />
              <text className="chart-tick" x={x(t)} y={bottom + 18} textAnchor="middle">
                {t === 0.5 ? '½×' : `${t}×`}
              </text>
            </g>
          ))}
          <text className="chart-tick" x={x(1) + 6} y={bottom + 38}>
            rhizoid is faster →
          </text>
          <text className="chart-tick" x={x(1) - 6} y={bottom + 38} textAnchor="end">
            ← slower
          </text>
          {rows.map((row, i) => (
            <text
              key={row.name}
              className="chart-label"
              x={LEFT - 14}
              y={TOP + i * ROW + ROW / 2 + 4}
              textAnchor="end"
            >
              {row.name}
            </text>
          ))}
          {points.map((p) => (
            <g
              key={p.id}
              className={`chart-point chart-${p.key}`}
              tabIndex={0}
              aria-label={`${p.row.name}, ${p.label}: ${p.ratio.toFixed(1)} times rhizoid`}
              onMouseEnter={() => setHover(p)}
              onMouseLeave={() => setHover(null)}
              onFocus={() => setHover(p)}
              onBlur={() => setHover(null)}
            >
              <circle cx={p.cx} cy={p.cy} r={15} fill="transparent" stroke="none" />
              <circle className="chart-mark" cx={p.cx} cy={p.cy} r={6} />
            </g>
          ))}
        </svg>
        {hover && (
          <div
            className="chart-tip"
            role="status"
            style={{
              left: `${(hover.cx / WIDTH) * 100}%`,
              top: `${(hover.cy / (bottom + 48)) * 100}%`,
            }}
          >
            <strong>
              {hover.label}: {hover.ratio.toFixed(1)}×
            </strong>
            <br />
            {time(hover.row[hover.key])}, rhizoid {time(hover.row.rhizoid)}
          </div>
        )}
      </div>
      <figcaption>{caption}</figcaption>
    </figure>
  );
}
