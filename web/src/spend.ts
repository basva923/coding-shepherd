// What was spent, as the Spending page shows it: the numbers of the server
// (crates/server/src/spend.rs) put into days and weeks, split into series,
// and given a scale. Only arithmetic: nothing here touches the page, so it
// is tested on its own (e2e/tests/logic.spec.ts).

/** What was spent, in every unit agents count in. */
export interface Amount {
  calls: number;
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
  reasoning: number;
  /** Premium requests (GitHub Copilot). */
  premium: number;
  /** AI credits in billionths (GitHub Copilot). */
  credits_nano: number;
  /** US dollars (Claude Code). */
  usd: number;
}

export interface SpendRow extends Amount {
  /** `2026-12-02`, in the owner's time zone; absent from the totals. */
  day?: string;
  /** Empty for Shepherd's own conversations. */
  project_id: string;
  backend: string;
  model: string;
}

export interface SpendReport {
  timezone: string;
  /** The days covered, oldest first; the last one is today. */
  days: string[];
  rows: SpendRow[];
  /** Everything ever spent. */
  total: SpendRow[];
}

/** The units something can be counted in. They are never added to each other. */
export type Metric = 'usd' | 'premium' | 'credits' | 'tokens';
export const METRICS: { id: Metric; label: string; hint: string }[] = [
  { id: 'usd', label: 'Dollars', hint: 'What Claude Code says its work cost' },
  { id: 'premium', label: 'Premium requests', hint: 'What GitHub Copilot counts against your plan' },
  { id: 'credits', label: 'AI credits', hint: 'What GitHub Copilot bills beyond your plan' },
  { id: 'tokens', label: 'Tokens', hint: 'Tokens read and written by the models, whatever the agent' },
];

export function measure(amount: Amount, metric: Metric): number {
  switch (metric) {
    case 'usd':
      return amount.usd;
    case 'premium':
      return amount.premium;
    case 'credits':
      return amount.credits_nano / 1e9;
    case 'tokens':
      return amount.input + amount.output;
  }
}

/** The units in which anything was spent at all, the costly ones first. */
export function metricsWith(report: SpendReport): Metric[] {
  return METRICS.map((m) => m.id).filter((metric) => report.total.some((row) => measure(row, metric) > 0));
}

const short = (value: number, digits: number) => value.toLocaleString('en-US', { minimumFractionDigits: digits, maximumFractionDigits: digits });

/** A count in few characters: 950, 1.2k, 34k, 5.67M, 1.2B. */
export function compactCount(value: number): string {
  const n = Math.abs(value);
  if (n < 1000) return short(value, Number.isInteger(value) ? 0 : 1);
  if (n < 999_950) return `${short(value / 1e3, n < 9950 ? 1 : 0)}k`;
  if (n < 999_950_000) return `${short(value / 1e6, n < 9_995_000 ? 2 : 1)}M`;
  return `${short(value / 1e9, 1)}B`;
}

/** An amount as it is read: `$12.40`, `37 requests`, `1.5 credits`, `2.3M tokens`. */
export function formatAmount(value: number, metric: Metric, unit = true): string {
  switch (metric) {
    case 'usd':
      if (value > 0 && value < 0.01) return '< $0.01';
      return `$${short(value, value >= 1000 ? 0 : 2)}`;
    case 'premium': {
      const text = short(value, Number.isInteger(value) ? 0 : 1);
      return unit ? `${text} request${value === 1 ? '' : 's'}` : text;
    }
    case 'credits': {
      const text = value > 0 && value < 0.01 ? '< 0.01' : short(value, value >= 100 ? 0 : 2);
      return unit ? `${text} credits` : text;
    }
    case 'tokens':
      return unit ? `${compactCount(value)} tokens` : compactCount(value);
  }
}

// ---- days and weeks ---------------------------------------------------------------

const DAY_MS = 86_400_000;
const utc = (day: string) => Date.UTC(Number(day.slice(0, 4)), Number(day.slice(5, 7)) - 1, Number(day.slice(8, 10)));
const iso = (ms: number) => new Date(ms).toISOString().slice(0, 10);

/** The day `count` days after `day` (before, when negative). */
export const addDays = (day: string, count: number) => iso(utc(day) + count * DAY_MS);

/** The Monday of the week a day is in. */
export function weekStart(day: string): string {
  const weekday = (new Date(utc(day)).getUTCDay() + 6) % 7;
  return addDays(day, -weekday);
}

/** A day for people: `Dec 2`; with the year when it is not `thisYear`. */
export function dayLabel(day: string, thisYear = ''): string {
  const options: Intl.DateTimeFormatOptions = { month: 'short', day: 'numeric', timeZone: 'UTC' };
  if (thisYear && !day.startsWith(thisYear)) options.year = 'numeric';
  return new Date(utc(day)).toLocaleDateString('en-US', options);
}

// ---- series -----------------------------------------------------------------------

/** What the bars are split by. */
export type Split = 'project' | 'model';
/** The series everything beyond the named ones is folded into. */
export const OTHER = '\u0000other';
/** Series that get a colour of their own. More are not told apart. */
export const MAX_SERIES = 7;

/** The series a row belongs to. Models of different agents are different models. */
export const seriesOf = (row: SpendRow, split: Split) => (split === 'project' ? row.project_id : `${row.backend}\u0001${row.model}`);

/**
 * The series of a report, each with the place in the palette it keeps
 * whatever is shown: ordered by everything it ever used (tokens, which
 * every agent counts), so that choosing another unit, period or bar width
 * never gives a series another colour. Beyond `max`, series are "other".
 */
export function rankSeries(report: SpendReport, split: Split, max = MAX_SERIES): Map<string, number> {
  const weight = new Map<string, number>();
  for (const row of report.total) weight.set(seriesOf(row, split), (weight.get(seriesOf(row, split)) ?? 0) + row.input + row.output + row.calls);
  const ranked = [...weight.entries()].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
  return new Map(ranked.slice(0, max).map(([key], index) => [key, index]));
}

/** One bar: a day or a week, with what each series spent in it. */
export interface Bar {
  /** Its first day. */
  start: string;
  /** Its last day (the same day, for a day). */
  end: string;
  /** By series; what is not ranked is under [`OTHER`]. */
  values: Map<string, number>;
  total: number;
}

/**
 * The last `count` days or weeks of a report as bars, oldest first. A week
 * runs from Monday; the first one is left out when the report starts in the
 * middle of it, the last one is the week so far.
 */
export function bars(report: SpendReport, metric: Metric, split: Split, by: 'day' | 'week', count: number, ranked = rankSeries(report, split)): Bar[] {
  const today = report.days[report.days.length - 1];
  if (!today) return [];
  const first = report.days[0]!;
  const startOf = (day: string) => (by === 'week' ? weekStart(day) : day);
  const list: Bar[] = [];
  const byStart = new Map<string, Bar>();
  for (let start = startOf(today); list.length < count && start >= first; start = addDays(start, by === 'week' ? -7 : -1)) {
    const end = by === 'week' ? addDays(start, 6) : start;
    const bar: Bar = { start, end: end > today ? today : end, values: new Map(), total: 0 };
    list.unshift(bar);
    byStart.set(start, bar);
  }
  for (const row of report.rows) {
    const bar = row.day ? byStart.get(startOf(row.day)) : undefined;
    const value = measure(row, metric);
    if (!bar || value <= 0) continue;
    const key = ranked.has(seriesOf(row, split)) ? seriesOf(row, split) : OTHER;
    bar.values.set(key, (bar.values.get(key) ?? 0) + value);
    bar.total += value;
  }
  return list;
}

/** What a series spent today, this week, in the last 30 days and ever. */
export interface Totals {
  today: number;
  week: number;
  month: number;
  ever: number;
}

/** The key under which `totals` has everything together. */
export const ALL = '\u0000all';

/** The totals per series (ranked or not), and of all of them under `ALL`. */
export function totals(report: SpendReport, metric: Metric, split: Split): Map<string, Totals> {
  const out = new Map<string, Totals>();
  const of = (key: string) => {
    let entry = out.get(key);
    if (!entry) out.set(key, (entry = { today: 0, week: 0, month: 0, ever: 0 }));
    return entry;
  };
  const today = report.days[report.days.length - 1] ?? '';
  const monday = today ? weekStart(today) : '';
  const month = today ? addDays(today, -29) : '';
  for (const row of report.total) {
    const value = measure(row, metric);
    of(seriesOf(row, split)).ever += value;
    of(ALL).ever += value;
  }
  for (const row of report.rows) {
    const value = measure(row, metric);
    if (!row.day || value <= 0) continue;
    for (const entry of [of(seriesOf(row, split)), of(ALL)]) {
      if (row.day === today) entry.today += value;
      if (row.day >= monday) entry.week += value;
      if (row.day >= month) entry.month += value;
    }
  }
  return out;
}

// ---- the scale --------------------------------------------------------------------

/**
 * A scale for values up to `max`: its top and the ticks below it, at round
 * numbers (1, 2, 2.5 or 5 times a power of ten), about four of them.
 */
export function niceScale(max: number, wanted = 4): { top: number; ticks: number[] } {
  if (!(max > 0)) return { top: 1, ticks: [0, 1] };
  const rough = max / wanted;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * power).find((s) => s >= rough) ?? 10 * power;
  const count = Math.ceil(max / step - 1e-9);
  // Sums of floats: round what is shown to the step's own precision.
  const digits = Math.max(0, -Math.floor(Math.log10(step)) + 1);
  const ticks = Array.from({ length: count + 1 }, (_, i) => Number((i * step).toFixed(digits)));
  return { top: ticks[ticks.length - 1]!, ticks };
}
