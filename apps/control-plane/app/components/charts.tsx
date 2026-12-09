import { useState } from "react";
import type { KeyboardEvent, PointerEvent } from "react";

export type Series = { key: string; label: string; color: string };
export type Point = { day: string; values: Record<string, number> };

const dayFormat = new Intl.DateTimeFormat("en", { month: "short", day: "numeric", timeZone: "UTC" });
const formatDay = (day: string) => dayFormat.format(new Date(`${day}T00:00:00Z`));

/** The smallest round axis maximum that fits `max`, with a step for 4 or fewer gridlines. */
function axis(max: number, base: number) {
  // Bytes get round steps in their own unit (base 1024), counts in base 10.
  let unit = 1;
  while (base > 10 && max / unit >= base) unit *= base;
  const raw = Math.max(max, 1) / unit / 4;
  const power = 10 ** Math.floor(Math.log10(raw));
  let step = ([1, 2, 5, 10].find((m) => m * power >= raw) ?? 10) * power * unit;
  step = Math.max(step, 1);
  const top = Math.ceil(Math.max(max, 1) / step) * step;
  return Array.from({ length: Math.round(top / step) + 1 }, (_, i) => i * step);
}

/** Columns per day, stacked when there are several series. */
export function DailyChart({ title, note, points, series, format, base = 10 }: {
  title: string;
  note?: string;
  points: Point[];
  series: Series[];
  format: (value: number) => string;
  base?: number;
}) {
  const [active, setActive] = useState<number | null>(null);
  const total = (p: Point) => series.reduce((sum, s) => sum + (p.values[s.key] ?? 0), 0);
  const ticks = axis(Math.max(0, ...points.map(total)), base);
  const top = ticks[ticks.length - 1];
  const point = active === null ? undefined : points[active];
  const labels = [0, Math.floor((points.length - 1) / 2), points.length - 1].filter((v, i, all) => all.indexOf(v) === i);

  function onPointerMove(event: PointerEvent<HTMLDivElement>) {
    const box = event.currentTarget.getBoundingClientRect();
    const index = Math.floor(((event.clientX - box.left) / box.width) * points.length);
    setActive(Math.min(points.length - 1, Math.max(0, index)));
  }

  function onKeyDown(event: KeyboardEvent) {
    const step = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (event.key === "Escape") setActive(null);
    if (!step) return;
    event.preventDefault();
    setActive((i) => Math.min(points.length - 1, Math.max(0, (i ?? points.length - 1) + step)));
  }

  return (
    <section className="card chart">
      <h2>{title}</h2>
      {note && <p className="muted chart-note">{note}</p>}
      {series.length > 1 && (
        <ul className="legend">
          {series.map((s) => <li key={s.key}><i style={{ background: s.color }} />{s.label}</li>)}
        </ul>
      )}
      <div className="plot">
        {ticks.map((tick) => (
          <div className="gridline" key={tick} style={{ bottom: `${(tick / top) * 100}%` }}><span>{format(tick)}</span></div>
        ))}
        <div
          className="columns"
          tabIndex={0}
          role="group"
          aria-label={`${title} by day. Use the arrow keys to read each day.`}
          onPointerMove={onPointerMove}
          onPointerLeave={() => setActive(null)}
          onFocus={() => setActive((i) => i ?? points.length - 1)}
          onBlur={() => setActive(null)}
          onKeyDown={onKeyDown}
        >
          {points.map((p, i) => (
            <div className={i === active ? "column active" : "column"} key={p.day}>
              <div className="stack" style={{ height: `${(total(p) / top) * 100}%` }}>
                {series.filter((s) => p.values[s.key] > 0).map((s) => (
                  <div key={s.key} style={{ background: s.color, flexGrow: p.values[s.key] }} />
                ))}
              </div>
            </div>
          ))}
        </div>
        {point && active !== null && (
          <div
            className="tooltip"
            role="status"
            style={active < points.length / 2
              ? { left: `${((active + 1) / points.length) * 100}%` }
              : { right: `${(1 - active / points.length) * 100}%` }}
          >
            <span className="muted">{formatDay(point.day)}</span>
            {series.map((s) => (
              <div key={s.key}><i style={{ background: s.color }} /><strong>{format(point.values[s.key] ?? 0)}</strong> {series.length > 1 && s.label}</div>
            ))}
          </div>
        )}
      </div>
      <div className="day-labels">{labels.map((i) => <span key={i}>{formatDay(points[i].day)}</span>)}</div>
    </section>
  );
}

/** Totals by category, largest first. */
export function BarList({ title, note, items, empty }: {
  title: string;
  note?: string;
  items: { label: string; value: number }[];
  empty: string;
}) {
  const sorted = [...items].sort((a, b) => b.value - a.value);
  const max = Math.max(1, ...sorted.map((i) => i.value));
  return (
    <section className="card">
      <h2>{title}</h2>
      {note && <p className="muted chart-note">{note}</p>}
      {sorted.length === 0 ? <p className="muted">{empty}</p> : (
        <ul className="bar-list">
          {sorted.map((item) => (
            <li key={item.label}>
              <span>{item.label}</span>
              <div><i style={{ width: `${(item.value / max) * 100}%` }} /><b>{item.value.toLocaleString("en")}</b></div>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
