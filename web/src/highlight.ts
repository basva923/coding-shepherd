// A small syntax highlighter for the editor and for code blocks.
//
// It works one line at a time: `highlightLine(lang, line, state)` returns the
// line's tokens and the state the next line starts in (inside a block
// comment, a multi-line string, a fenced code block, …). That is what lets
// the editor colour only the lines on screen and look again only at lines
// that changed, however large the file (`lineStarts`).
//
// The tokenizers are deliberately approximate — good colouring for reading
// and light editing, not a parser. Supported: JavaScript/TypeScript, Python,
// Rust, JSON, YAML, Markdown and CSV.

export type Lang = 'js' | 'py' | 'rust' | 'json' | 'yaml' | 'md' | 'csv' | 'text';

/** `[class, text]`; the class is a suffix of `t-` in the stylesheet, or '' for plain text. */
export type Token = [cls: string, text: string];

export interface Line {
  tokens: Token[];
  /** State at the end of the line. '' means "nothing carries over". */
  state: string;
}

const BY_EXTENSION: Record<string, Lang> = {
  js: 'js',
  jsx: 'js',
  mjs: 'js',
  cjs: 'js',
  ts: 'js',
  tsx: 'js',
  mts: 'js',
  cts: 'js',
  py: 'py',
  pyi: 'py',
  rs: 'rust',
  json: 'json',
  jsonc: 'json',
  webmanifest: 'json',
  yml: 'yaml',
  yaml: 'yaml',
  md: 'md',
  markdown: 'md',
  csv: 'csv',
  tsv: 'csv',
};

const BY_NAME: Record<string, Lang> = {
  javascript: 'js',
  typescript: 'js',
  python: 'py',
  rs: 'rust',
};

/** The language of a file name or of a code fence label. */
export function languageOf(nameOrLabel: string): Lang {
  const lower = nameOrLabel.toLowerCase();
  const key = lower.includes('.') ? lower.slice(lower.lastIndexOf('.') + 1) : lower;
  return BY_EXTENSION[key] ?? BY_NAME[key] ?? (['js', 'py', 'rust', 'json', 'yaml', 'md', 'csv'].includes(key) ? (key as Lang) : 'text');
}

const words = (list: string) => new Set(list.split(' '));

const JS_KEYWORDS = words(
  'abstract as async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in infer instanceof interface is keyof let module namespace new of package private protected public readonly return satisfies set static super switch this throw try type typeof var void while with yield',
);
const JS_LITERALS = words('true false null undefined NaN Infinity');
const PY_KEYWORDS = words(
  'and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield',
);
const PY_LITERALS = words('True False None self cls');
const RUST_KEYWORDS = words(
  'as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait type unsafe use where while',
);
const RUST_TYPES = words('bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize String Vec Option Result Box');
const RUST_LITERALS = words('true false None Some Ok Err');

const NUMBER = /(?:0[xX][\da-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)[a-zA-Z_\d]*/y;
const IDENT = /[A-Za-z_$][\w$]*/y;
const SPACE = /\s+/y;
const OPERATOR = /[{}()[\];,.<>+\-*/%=&|^!~?:@#\\]+/y;

/** Match a sticky regex at `at`. */
function match(regex: RegExp, text: string, at: number): string | null {
  regex.lastIndex = at;
  return regex.exec(text)?.[0] ?? null;
}

/** End index (exclusive) of a quoted string starting at `at`, or -1 if it does not close on this line. */
function stringEnd(line: string, at: number, quote: string): number {
  for (let i = at + quote.length; i < line.length; i++) {
    if (line[i] === '\\') i++;
    else if (line.startsWith(quote, i)) return i + quote.length;
  }
  return -1;
}

function push(tokens: Token[], cls: string, text: string) {
  if (!text) return;
  const last = tokens[tokens.length - 1];
  if (last && last[0] === cls) last[1] += text;
  else tokens.push([cls, text]);
}

interface CLike {
  keywords: Set<string>;
  literals: Set<string>;
  types?: Set<string>;
  lineComment: string;
  /** Block comments `/* … *\/`; Rust's nest. */
  nested: boolean;
  /** Quote characters whose strings may run over several lines. */
  multiline: string[];
  /** `'a` is a lifetime (Rust) rather than the start of a string. */
  lifetimes?: boolean;
  /** `name!` is a macro call (Rust). */
  macros?: boolean;
}

const JS: CLike = { keywords: JS_KEYWORDS, literals: JS_LITERALS, lineComment: '//', nested: false, multiline: ['`'] };
const RUST: CLike = { keywords: RUST_KEYWORDS, literals: RUST_LITERALS, types: RUST_TYPES, lineComment: '//', nested: true, multiline: ['"'], lifetimes: true, macros: true };

/**
 * JavaScript/TypeScript and Rust. State: '' | 'c<depth>' (block comment) |
 * 's<quote>' (unterminated string) | 'r<hashes>' (Rust raw string).
 */
function cLike(spec: CLike, line: string, state: string): Line {
  const tokens: Token[] = [];
  let i = 0;

  const comment = (depth: number): string => {
    while (i < line.length) {
      const close = line.indexOf('*/', i);
      const open = spec.nested ? line.indexOf('/*', i) : -1;
      if (close < 0) {
        push(tokens, 'c', line.slice(i));
        i = line.length;
        return `c${depth}`;
      }
      if (open >= 0 && open < close) {
        push(tokens, 'c', line.slice(i, open + 2));
        i = open + 2;
        depth++;
        continue;
      }
      push(tokens, 'c', line.slice(i, close + 2));
      i = close + 2;
      if (--depth === 0) return '';
    }
    return `c${depth}`;
  };
  const rawString = (hashes: number): string => {
    const terminator = `"${'#'.repeat(hashes)}`;
    const end = line.indexOf(terminator, i);
    push(tokens, 's', end < 0 ? line.slice(i) : line.slice(i, end + terminator.length));
    i = end < 0 ? line.length : end + terminator.length;
    return end < 0 ? `r${hashes}` : '';
  };
  const string = (quote: string, from: number): string => {
    const end = stringEnd(line, from, quote);
    push(tokens, 's', end < 0 ? line.slice(i) : line.slice(i, end));
    i = end < 0 ? line.length : end;
    return end < 0 && spec.multiline.includes(quote) ? `s${quote}` : '';
  };

  if (state[0] === 'c') state = comment(Number(state.slice(1)) || 1);
  else if (state[0] === 'r') state = rawString(Number(state.slice(1)));
  else if (state[0] === 's') state = string(state.slice(1), -state.length + 1);
  if (state) return { tokens, state };

  while (i < line.length) {
    const ch = line[i]!;
    const space = match(SPACE, line, i);
    if (space) {
      push(tokens, '', space);
      i += space.length;
    } else if (line.startsWith(spec.lineComment, i)) {
      push(tokens, 'c', line.slice(i));
      i = line.length;
    } else if (line.startsWith('/*', i)) {
      push(tokens, 'c', '/*');
      i += 2;
      state = comment(1);
      if (state) break;
    } else if (spec.lifetimes && ch === 'r' && /^r#*"/.test(line.slice(i, i + 12))) {
      const hashes = line.slice(i + 1).search(/[^#]/);
      push(tokens, 's', line.slice(i, i + hashes + 2));
      i += hashes + 2;
      state = rawString(hashes);
      if (state) break;
    } else if (spec.lifetimes && ch === "'") {
      // 'x' and '\n' are characters; 'a is a lifetime.
      const char = /^'(?:[^'\\]|\\.[^']*)'/.exec(line.slice(i, i + 12))?.[0];
      const text = char ?? /^'[A-Za-z_]\w*/.exec(line.slice(i))?.[0] ?? "'";
      push(tokens, char ? 's' : 't', text);
      i += text.length;
    } else if (ch === '"' || ch === "'" || ch === '`') {
      state = string(ch, i);
      if (state) break;
    } else if (ch >= '0' && ch <= '9') {
      const number = match(NUMBER, line, i)!;
      push(tokens, 'n', number);
      i += number.length;
    } else {
      const ident = match(IDENT, line, i);
      if (ident) {
        const next = line[i + ident.length];
        let cls = '';
        if (spec.keywords.has(ident)) cls = 'k';
        else if (spec.literals.has(ident)) cls = 'n';
        else if (spec.types?.has(ident)) cls = 't';
        else if (next === '(' || (spec.macros && next === '!')) cls = 'f';
        else if (ident[0]! >= 'A' && ident[0]! <= 'Z') cls = 't';
        push(tokens, cls, ident);
        i += ident.length;
      } else {
        const operator = match(OPERATOR, line, i) ?? ch;
        push(tokens, 'o', operator);
        i += operator.length;
      }
    }
  }
  return { tokens, state };
}

/** Python. State: '' | '"""' | "'''" (inside a triple-quoted string). */
function python(line: string, state: string): Line {
  const tokens: Token[] = [];
  let i = 0;
  const triple = (quote: string, from: number): string => {
    const end = line.indexOf(quote, from);
    push(tokens, 's', end < 0 ? line.slice(i) : line.slice(i, end + 3));
    i = end < 0 ? line.length : end + 3;
    return end < 0 ? quote : '';
  };
  if (state) state = triple(state, 0);
  if (state) return { tokens, state };

  while (i < line.length) {
    const ch = line[i]!;
    const space = match(SPACE, line, i);
    if (space) {
      push(tokens, '', space);
      i += space.length;
    } else if (ch === '#') {
      push(tokens, 'c', line.slice(i));
      i = line.length;
    } else if (ch === '@' && /^\s*$/.test(line.slice(0, i))) {
      const decorator = /^@[\w.]*/.exec(line.slice(i))![0];
      push(tokens, 'f', decorator);
      i += decorator.length;
    } else {
      // An optional string prefix (r, b, f, u and combinations).
      const prefix = /^[rbfuRBFU]{0,2}(?=['"])/.exec(line.slice(i, i + 3))?.[0];
      if (prefix !== undefined) {
        const at = i + prefix.length;
        const quote = line.startsWith('"""', at) ? '"""' : line.startsWith("'''", at) ? "'''" : line[at]!;
        if (quote.length === 3) {
          state = triple(quote, at + 3);
          if (state) break;
        } else {
          const end = stringEnd(line, at, quote);
          push(tokens, 's', end < 0 ? line.slice(i) : line.slice(i, end));
          i = end < 0 ? line.length : end;
        }
      } else if (ch >= '0' && ch <= '9') {
        const number = match(NUMBER, line, i)!;
        push(tokens, 'n', number);
        i += number.length;
      } else {
        const ident = match(IDENT, line, i);
        if (ident) {
          let cls = '';
          if (PY_KEYWORDS.has(ident)) cls = 'k';
          else if (PY_LITERALS.has(ident)) cls = 'n';
          else if (line[i + ident.length] === '(') cls = 'f';
          else if (ident[0]! >= 'A' && ident[0]! <= 'Z') cls = 't';
          push(tokens, cls, ident);
          i += ident.length;
        } else {
          const operator = match(OPERATOR, line, i) ?? ch;
          push(tokens, 'o', operator);
          i += operator.length;
        }
      }
    }
  }
  return { tokens, state };
}

function json(line: string): Line {
  const tokens: Token[] = [];
  let i = 0;
  while (i < line.length) {
    const ch = line[i]!;
    const space = match(SPACE, line, i);
    if (space) {
      push(tokens, '', space);
      i += space.length;
    } else if (ch === '"') {
      const end = stringEnd(line, i, '"');
      const text = end < 0 ? line.slice(i) : line.slice(i, end);
      // A string followed by a colon is a key.
      push(tokens, end > 0 && /^\s*:/.test(line.slice(end)) ? 'p' : 's', text);
      i += text.length;
    } else if (line.startsWith('//', i)) {
      push(tokens, 'c', line.slice(i));
      i = line.length;
    } else if (ch === '-' || (ch >= '0' && ch <= '9')) {
      const number = /^-?\d[\d.eE+-]*/.exec(line.slice(i))?.[0] ?? ch;
      push(tokens, 'n', number);
      i += number.length;
    } else {
      const word = match(IDENT, line, i);
      if (word) {
        push(tokens, word === 'true' || word === 'false' || word === 'null' ? 'k' : '', word);
        i += word.length;
      } else {
        push(tokens, 'o', ch);
        i++;
      }
    }
  }
  return { tokens, state: '' };
}

const YAML_KEY = /^(\s*(?:-\s+)*)((?:"[^"]*"|'[^']*'|[^\s#:'"&*!|>{[\]-][^:#]*?))(\s*:)(?=\s|$)/;

function yaml(line: string): Line {
  const tokens: Token[] = [];
  let rest = line;
  const key = YAML_KEY.exec(line);
  if (key) {
    push(tokens, 'o', key[1]!);
    push(tokens, 'p', key[2]!);
    push(tokens, 'o', key[3]!);
    rest = line.slice(key[0].length);
  } else {
    const lead = /^\s*(?:-\s+)*(?:---|\.\.\.)?/.exec(line)![0];
    push(tokens, 'o', lead);
    rest = line.slice(lead.length);
  }
  let i = 0;
  while (i < rest.length) {
    const ch = rest[i]!;
    const space = match(SPACE, rest, i);
    if (space) {
      push(tokens, '', space);
      i += space.length;
    } else if (ch === '#' && (i === 0 || /\s/.test(rest[i - 1]!) || tokens.length === 0)) {
      push(tokens, 'c', rest.slice(i));
      i = rest.length;
    } else if (ch === '"' || ch === "'") {
      const end = stringEnd(rest, i, ch);
      const text = end < 0 ? rest.slice(i) : rest.slice(i, end);
      push(tokens, 's', text);
      i += text.length;
    } else if (ch === '&' || ch === '*' || ch === '!') {
      const anchor = /^[&*!][\w!-]*/.exec(rest.slice(i))![0];
      push(tokens, 't', anchor);
      i += anchor.length;
    } else {
      // A plain scalar runs to a comment or the end of the line.
      const scalar = /^(?:[^\s#]|\s(?!#))+/.exec(rest.slice(i))?.[0] ?? ch;
      const trimmed = scalar.trim();
      const cls = /^(?:true|false|null|yes|no|on|off|~)$/i.test(trimmed) ? 'k' : /^-?\d[\d._]*(?:e[+-]?\d+)?$/i.test(trimmed) ? 'n' : /^[|>][+-]?$|^[[\]{},]+$/.test(trimmed) ? 'o' : 's';
      push(tokens, cls, scalar);
      i += scalar.length;
    }
  }
  return { tokens, state: '' };
}

const MD_INLINE = /(`+)(?:[^`]|[^`].*?[^`])\1(?!`)|\*\*[^*\n]+?\*\*|__[^_\n]+?__|\*[^*\s][^*\n]*?\*|\b_[^_\s][^_\n]*?_\b|!?\[[^\]\n]*\]\([^)\s]*\)|<!--.*?-->|https?:\/\/[^\s<>()]+/g;

/** Markdown. State: '' | 'f<fence>' (inside a fenced code block). */
function markdown(line: string, state: string): Line {
  const fence = /^\s*(`{3,}|~{3,})/.exec(line)?.[1];
  if (state[0] === 'f') {
    const closes = fence !== undefined && fence[0] === state[1] && fence.length >= state.length - 1 && line.trim() === fence;
    return { tokens: [[closes ? 'o' : 's', line]], state: closes ? '' : state };
  }
  if (fence) return { tokens: [['o', line]], state: `f${fence}` };
  if (/^#{1,6}\s/.test(line)) return { tokens: [['h', line]], state: '' };
  if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) return { tokens: [['o', line]], state: '' };

  const tokens: Token[] = [];
  const marker = /^\s*(?:>\s?)*(?:[-*+]\s(?:\[[ xX]\]\s)?|\d{1,3}[.)]\s)?/.exec(line)![0];
  push(tokens, marker.trim() ? 'k' : '', marker);
  let last = marker.length;
  MD_INLINE.lastIndex = last;
  for (let found = MD_INLINE.exec(line); found; found = MD_INLINE.exec(line)) {
    push(tokens, '', line.slice(last, found.index));
    const text = found[0];
    const link = /^(!?\[[^\]]*\])(\(.*\))$/.exec(text);
    if (link) {
      push(tokens, 'f', link[1]!);
      push(tokens, 's', link[2]!);
    } else {
      push(tokens, text[0] === '`' ? 's' : text.startsWith('**') || text.startsWith('__') ? 'b' : text[0] === '<' ? 'c' : text.startsWith('http') ? 'f' : 'i', text);
    }
    last = found.index + text.length;
  }
  push(tokens, '', line.slice(last));
  return { tokens, state: '' };
}

/** CSV/TSV: each column gets its own colour, which makes rows scannable. */
function csv(line: string): Line {
  const delimiter = line.includes('\t') ? '\t' : (line.match(/;/g)?.length ?? 0) > (line.match(/,/g)?.length ?? 0) ? ';' : ',';
  const tokens: Token[] = [];
  let column = 0;
  let i = 0;
  while (i <= line.length) {
    let end = i;
    if (line[i] === '"') {
      // A quoted field ends at a quote that is not doubled.
      end = i + 1;
      while (end < line.length && !(line[end] === '"' && line[end + 1] !== '"')) end += line[end] === '"' ? 2 : 1;
      end = Math.min(end + 1, line.length);
    }
    const next = line.indexOf(delimiter, end);
    end = next < 0 ? line.length : next;
    push(tokens, String(column % 6), line.slice(i, end));
    if (next < 0) break;
    tokens.push(['o', delimiter]);
    column++;
    i = end + 1;
  }
  return { tokens, state: '' };
}

function tokenize(lang: Lang, line: string, state: string): Line {
  switch (lang) {
    case 'js':
      return cLike(JS, line, state);
    case 'rust':
      return cLike(RUST, line, state);
    case 'py':
      return python(line, state);
    case 'json':
      return json(line);
    case 'yaml':
      return yaml(line);
    case 'md':
      return markdown(line, state);
    case 'csv':
      return csv(line);
    default:
      return { tokens: [['', line]], state: '' };
  }
}

/** Lines longer than this are shown plain: colouring them costs more than it gives. */
const MAX_LINE = 2000;

/** Tokens of one line, given the state the previous line ended in. */
export function highlightLine(lang: Lang, line: string, state: string): Line {
  if (lang === 'text' || line.length > MAX_LINE) return { tokens: [['', line]], state: line.length > MAX_LINE ? state : '' };
  return tokenize(lang, line, state);
}

/** The lines of a text and the state each of them starts in. */
export interface Starts {
  lang: Lang;
  lines: string[];
  states: string[];
}

/**
 * The state every line starts in. Of a text that was changed, only the lines
 * that changed are looked at, and those after them until the states are what
 * they were: a keystroke costs the same in a short and in a long file, and
 * nothing is kept but the states.
 */
export function lineStarts(lang: Lang, lines: string[], before: Starts | null): Starts {
  const old = before?.lang === lang ? before : null;
  const states: string[] = new Array(lines.length);
  let i = 0;
  let state = '';
  if (old) {
    const shared = Math.min(lines.length, old.lines.length);
    while (i < shared && lines[i] === old.lines[i]) {
      states[i] = old.states[i]!;
      i++;
    }
    if (i > 0) state = i < old.states.length ? old.states[i]! : highlightLine(lang, lines[i - 1]!, states[i - 1]!).state;
  }
  /** Where the lines that are the same at the end begin, and how far they moved. */
  const shift = old ? lines.length - old.lines.length : 0;
  let tail = lines.length;
  if (old) while (tail > i && tail - shift > i && lines[tail - 1] === old.lines[tail - shift - 1]) tail--;
  for (; i < lines.length; i++) {
    if (old && i >= tail && old.states[i - shift] === state) {
      for (; i < lines.length; i++) states[i] = old.states[i - shift]!;
      break;
    }
    states[i] = state;
    state = highlightLine(lang, lines[i]!, state).state;
  }
  return { lang, lines, states };
}

/** Highlight a whole text (for code blocks). */
export function highlight(lang: Lang, text: string): Token[][] {
  let state = '';
  return text.split('\n').map((line) => {
    const result = highlightLine(lang, line, state);
    state = result.state;
    return result.tokens;
  });
}
