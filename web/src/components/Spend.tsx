// What was spent: per project (or model) and in all, today, this week, the
// last thirty days and ever, with a bar per day or per week. It is a part of
// the Settings page (its second tab): looked at now and then, not a place of
// its own in the navigation.
//
// The numbers are the server's (`/api/spend`, crates/server/src/spend.rs);
// putting them into bars and totals is `spend.ts`. Agents count in different
// units — dollars, premium requests, credits, tokens — and those are shown
// one at a time, never added up.

import { useEffect, useMemo, useRef, useState } from 'react';
import { api } from '../api';
import { agentLabel } from '../lib';
import { ALL, bars, dayLabel, formatAmount, METRICS, metricsWith, niceScale, OTHER, rankSeries, totals, type Bar, type Metric, type SpendReport, type Split } from '../spend';
import { attempt, useStore } from '../store';
import type { Project } from '../types';
import { Empty, Segmented, Spinner } from '../ui';

/** What is asked for: fourteen weeks, of which the daily view shows the last thirty days. */
const DAYS = 98;
const DAY_BARS = 30;
const WEEK_BARS = 14;

/** What a series is called. */
function seriesName(key: string, split: Split, projects: Record<string, Project>): string {
  if (key === OTHER) return split === 'project' ? 'Other projects' : 'Other models';
  if (split === 'model') {
    const [backend = '', model = ''] = key.split('\u0001');
    return `${model || 'Default model'} · ${agentLabel(backend)}`;
  }
  if (!key) return 'Shepherd';
  return projects[key]?.name ?? `Removed project · ${key.slice(-4)}`;
}

/** The colour of a series: its place in the palette, which it keeps. */
const seriesColor = (key: string, ranked: Map<string, number>) => (ranked.has(key) ? `var(--series-${ranked.get(key)! + 1})` : 'var(--series-other)');

const period = (bar: Bar, thisYear: string) => (bar.start === bar.end ? dayLabel(bar.start, thisYear) : `${dayLabel(bar.start, thisYear)} – ${dayLabel(bar.end, thisYear)}`);

interface ChartProps {
  list: Bar[];
  by: 'day' | 'week';
  metric: Metric;
  order: string[];
  ranked: Map<string, number>;
  name: (key: string) => string;
}

/** Stacked bars, one per day or week; the series from the bottom up in their fixed order. */
function Chart({ list, by, metric, order, ranked, name }: ChartProps) {
  const [at, setAt] = useState<number | null>(null);
  const scale = useMemo(() => niceScale(Math.max(0, ...list.map((bar) => bar.total))), [list]);
  const thisYear = list[list.length - 1]?.end.slice(0, 4) ?? '';
  const shown = at !== null ? list[at] : undefined;
  // A label under every Monday, or under every other week: enough to place the rest.
  const labelled = (bar: Bar, index: number) => (by === 'day' ? new Date(`${bar.start}T00:00:00Z`).getUTCDay() === 1 : (list.length - 1 - index) % 2 === 0);
  const said = (bar: Bar) =>
    `${period(bar, thisYear)}: ${formatAmount(bar.total, metric)}${bar.values.size > 1 ? ` — ${order.filter((key) => bar.values.has(key)).map((key) => `${name(key)} ${formatAmount(bar.values.get(key)!, metric, false)}`).join(', ')}` : ''}`;

  return (
    <div className="chart" role="group" aria-label={by === 'day' ? 'Spending per day' : 'Spending per week'} onPointerLeave={() => setAt(null)}>
      <div className="chart-axis" aria-hidden="true">
        {scale.ticks.map((tick) => (
          <span key={tick} style={{ bottom: `${(tick / scale.top) * 100}%` }}>
            {formatAmount(tick, metric, false)}
          </span>
        ))}
      </div>
      <div className="chart-plot">
        {scale.ticks.map((tick) => (
          <i key={tick} className="chart-grid" style={{ bottom: `${(tick / scale.top) * 100}%` }} />
        ))}
        {list.map((bar, index) => (
          <button
            type="button"
            key={bar.start}
            className={`chart-slot ${at === index ? 'active' : ''}`}
            aria-label={said(bar)}
            onPointerEnter={() => setAt(index)}
            onFocus={() => setAt(index)}
            onBlur={() => setAt(null)}
          >
            <span className="chart-bar" style={{ height: `${(bar.total / scale.top) * 100}%` }}>
              {order
                .filter((key) => (bar.values.get(key) ?? 0) > 0)
                .map((key) => (
                  // As shares of the bar: growth factors that add up to less than one would not fill it.
                  <span key={key} style={{ flexGrow: (bar.values.get(key)! / bar.total) * 1000, background: seriesColor(key, ranked) }} />
                ))}
            </span>
          </button>
        ))}
        {shown && at !== null && (
          <div className={`chart-tip ${at < list.length * 0.3 ? 'chart-tip-start' : at > list.length * 0.7 ? 'chart-tip-end' : ''}`} style={{ left: `${((at + 0.5) / list.length) * 100}%` }} role="status">
            <span className="chart-tip-when">{period(shown, thisYear)}</span>
            <strong>{formatAmount(shown.total, metric)}</strong>
            {shown.values.size > 1 &&
              order
                .filter((key) => shown.values.has(key))
                .map((key) => (
                  <span key={key} className="chart-tip-row">
                    <i style={{ background: seriesColor(key, ranked) }} />
                    <b>{formatAmount(shown.values.get(key)!, metric, false)}</b>
                    {name(key)}
                  </span>
                ))}
          </div>
        )}
      </div>
      <div className="chart-days" aria-hidden="true">
        {list.map((bar, index) => (
          <span key={bar.start}>{labelled(bar, index) ? dayLabel(bar.start) : ''}</span>
        ))}
      </div>
    </div>
  );
}

export function Spend() {
  const projects = useStore((s) => s.projects);
  // Changes whenever a session used something: time to ask again.
  const pulse = useStore((s) => {
    let sum = 0;
    for (const id in s.sessions) sum += s.sessions[id]!.model_calls + s.sessions[id]!.cost + s.sessions[id]!.cost_usd + s.sessions[id]!.credits_nano;
    return sum;
  });
  const [report, setReport] = useState<SpendReport | null>(null);
  const [stale, setStale] = useState(false);
  const [chosen, setChosen] = useState<Metric | null>(null);
  const [by, setBy] = useState<'day' | 'week'>('day');
  const [split, setSplit] = useState<Split>('project');
  const [asTable, setAsTable] = useState(false);
  const first = useRef(true);

  useEffect(() => {
    let cancelled = false;
    setStale(true);
    // At once when the page opens; after that a moment later, so that a busy turn is one question.
    const timer = setTimeout(
      async () => {
        const answer = await attempt(() => api.get<SpendReport>(`/api/spend?days=${DAYS}`));
        if (cancelled) return;
        if (answer) setReport(answer);
        setStale(false);
      },
      first.current ? 0 : 2500,
    );
    first.current = false;
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [pulse]);

  const available = useMemo(() => (report ? metricsWith(report) : []), [report]);
  const metric = chosen && available.includes(chosen) ? chosen : (available[0] ?? 'tokens');
  const ranked = useMemo(() => (report ? rankSeries(report, split) : new Map<string, number>()), [report, split]);
  const list = useMemo(() => (report ? bars(report, metric, split, by, by === 'day' ? DAY_BARS : WEEK_BARS, ranked) : []), [report, metric, split, by, ranked]);
  const sums = useMemo(() => (report ? totals(report, metric, split) : new Map()), [report, metric, split]);
  const name = (key: string) => seriesName(key, split, projects);
  // The series the bars can hold, in the order they are stacked and listed.
  const order = useMemo(() => {
    const present = new Set(list.flatMap((bar) => [...bar.values.keys()]));
    return [...[...ranked.entries()].sort((a, b) => a[1] - b[1]).map(([key]) => key), OTHER].filter((key) => present.has(key));
  }, [list, ranked]);
  // Every series that spent anything in this unit, the ones that spend most now first.
  const rows = useMemo(
    () =>
      [...sums.entries()]
        .filter(([key, sum]) => key !== ALL && sum.ever > 0)
        .sort((a, b) => b[1].month - a[1].month || b[1].ever - a[1].ever || name(a[0]).localeCompare(name(b[0]))),
    [sums, projects, split],
  );
  const all = sums.get(ALL) ?? { today: 0, week: 0, month: 0, ever: 0 };
  const thisYear = report?.days[report.days.length - 1]?.slice(0, 4) ?? '';

  if (!report) return <Spinner />;

  return (
    <>
        <div className="spend-head">
          <h2>Spending</h2>
          <span className="spacer" />
          {available.length > 1 && <Segmented label="Unit" value={metric} onChange={setChosen} options={METRICS.filter((m) => available.includes(m.id)).map((m) => ({ id: m.id, label: m.label, hint: m.hint }))} />}
        </div>
        {available.length === 0 ? (
          <Empty icon="chart" title="Nothing was spent yet">
            What your sessions use — tokens, model calls and what the agents say it cost — is counted here per project, day by day.
          </Empty>
        ) : (
          <div className={stale ? 'spend-body spend-stale' : 'spend-body'}>
            <p className="muted">
              {METRICS.find((m) => m.id === metric)?.hint}. Days are days in {report.timezone} (<a href="#/settings">Settings</a>); a week starts on Monday.
            </p>
            <section aria-label="Totals">
              <dl className="tiles">
              {(
                [
                  ['Today', all.today],
                  ['This week', all.week],
                  ['Last 30 days', all.month],
                  ['All time', all.ever],
                ] as [string, number][]
              ).map(([label, value]) => (
                <div className="tile-stat" key={label}>
                  <dt>{label}</dt>
                  <dd>{formatAmount(value, metric)}</dd>
                </div>
              ))}
              </dl>
            </section>

            <section className="card" aria-label="Over time">
              <div className="spend-filters">
                <Segmented
                  label="Bars"
                  value={by}
                  onChange={setBy}
                  options={[
                    { id: 'day', label: 'Daily', hint: `The last ${DAY_BARS} days` },
                    { id: 'week', label: 'Weekly', hint: `The last ${WEEK_BARS} weeks` },
                  ]}
                />
                <Segmented
                  label="Split by"
                  value={split}
                  onChange={setSplit}
                  options={[
                    { id: 'project', label: 'Project' },
                    { id: 'model', label: 'Model' },
                  ]}
                />
                <span className="spacer" />
                <button type="button" className="link" aria-pressed={asTable} onClick={() => setAsTable(!asTable)}>
                  {asTable ? 'Show as bars' : 'Show as a table'}
                </button>
              </div>
              {asTable ? (
                <div className="table-scroll">
                  <table className="spend-table">
                    <thead>
                      <tr>
                        <th scope="col">{by === 'day' ? 'Day' : 'Week'}</th>
                        {order.map((key) => (
                          <th scope="col" key={key} className="num">
                            {name(key)}
                          </th>
                        ))}
                        <th scope="col" className="num">
                          Total
                        </th>
                      </tr>
                    </thead>
                    <tbody>
                      {[...list].reverse().map((bar) => (
                        <tr key={bar.start}>
                          <th scope="row">{period(bar, thisYear)}</th>
                          {order.map((key) => (
                            <td key={key} className="num">
                              {bar.values.has(key) ? formatAmount(bar.values.get(key)!, metric, false) : ''}
                            </td>
                          ))}
                          <td className="num">{bar.total > 0 ? formatAmount(bar.total, metric, false) : ''}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : (
                <>
                  <Chart list={list} by={by} metric={metric} order={order} ranked={ranked} name={name} />
                  {order.length > 1 && (
                    <ul className="chart-legend" aria-label="Legend">
                      {order.map((key) => (
                        <li key={key}>
                          <i style={{ background: seriesColor(key, ranked) }} />
                          {name(key)}
                        </li>
                      ))}
                    </ul>
                  )}
                </>
              )}
            </section>

            <section className="card" aria-label={split === 'project' ? 'Per project' : 'Per model'}>
              <div className="table-scroll">
                <table className="spend-table">
                  <thead>
                    <tr>
                      <th scope="col">{split === 'project' ? 'Project' : 'Model'}</th>
                      <th scope="col" className="num">
                        Today
                      </th>
                      <th scope="col" className="num">
                        This week
                      </th>
                      <th scope="col" className="num">
                        Last 30 days
                      </th>
                      <th scope="col" className="num">
                        All time
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map(([key, sum]) => (
                      <tr key={key}>
                        <th scope="row">
                          <i className="spend-key" style={{ background: seriesColor(key, ranked) }} />
                          {name(key)}
                        </th>
                        {[sum.today, sum.week, sum.month, sum.ever].map((value, index) => (
                          <td key={index} className="num">
                            {value > 0 ? formatAmount(value, metric, false) : '–'}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                  {rows.length > 1 && (
                    <tfoot>
                      <tr>
                        <th scope="row">Total</th>
                        {[all.today, all.week, all.month, all.ever].map((value, index) => (
                          <td key={index} className="num">
                            {formatAmount(value, metric, false)}
                          </td>
                        ))}
                      </tr>
                    </tfoot>
                  )}
                </table>
              </div>
            </section>
          </div>
        )}
    </>
  );
}
