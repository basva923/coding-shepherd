// The screen of a terminal: what the bytes a program prints look like.
//
// It knows what the programs people run in a terminal use (shells, editors,
// pagers, top, git, test runners): colours, moving the cursor, scrolling,
// the second screen. It is not a complete terminal, on purpose. What a
// program prints may come from a hostile file, so this is all it can do:
// put characters on a grid. In particular
//
// - nothing it prints reaches the clipboard, the title, a link or the
//   file system: those sequences are read to their end and dropped;
// - the only answers it can cause are where the cursor is and what kind of
//   terminal this is — numbers of ours, never a text it chose. An answer is
//   typed into the shell, which is how terminals have been made to run
//   commands by looking at a file;
// - marks that turn the order of text around are dropped, so that a line
//   reads as what it is;
// - every number in a sequence is bounded, and so is all that is kept.
//
// No DOM here: `components/Terminal.tsx` draws it, as text.

/** 0: the default colour. 1 + n: colour n of 256. RGB + r<<16 | g<<8 | b. */
export type Color = number;
export const RGB = 0x1000000;

export const BOLD = 1;
export const DIM = 2;
export const ITALIC = 4;
export const UNDERLINE = 8;
export const INVERSE = 16;
export const HIDDEN = 32;
export const STRIKE = 64;

/** Characters in a row that look the same. */
export interface Span {
  text: string;
  fg: Color;
  bg: Color;
  flags: number;
}

/** Lines kept that scrolled off the top. */
export const MAX_HISTORY = 2000;
const MAX_PARAMS = 32;
/** Marks on one character (accents); more are dropped. */
const MAX_MARKS = 6;

/** The line-drawing characters programs switch to for boxes, from "`" on. */
const DRAWING = '◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·';

const MARK = /^\p{M}$/u;
const WIDE = /^(?:\p{Emoji_Presentation}|[\u1100-\u115f\u2e80-\u303e\u3041-\u33ff\u3400-\u4dbf\u4e00-\u9fff\ua000-\ua4cf\uac00-\ud7a3\uf900-\ufaff\ufe30-\ufe6f\uff00-\uff60\uffe0-\uffe6]|[\u{20000}-\u{3fffd}])$/u;

/** Cells a character takes; -1 for one that is not shown at all. */
function widthOf(char: string, code: number): number {
  if (code < 0x300) return 1;
  // Direction marks and overrides, and what else has no shape of its own.
  if ((code >= 0x200b && code <= 0x200f) || (code >= 0x2028 && code <= 0x202e) || (code >= 0x2060 && code <= 0x206f) || code === 0x61c || code === 0xfeff) return -1;
  if (MARK.test(char)) return 0;
  return WIDE.test(char) ? 2 : 1;
}

/** Whether a character takes two cells. */
export const isWide = (char: string) => char >= '\u1100' && widthOf(char, char.codePointAt(0)!) === 2;

class Row {
  /** One entry per cell; a wide character has an empty one after it. */
  chars: string[];
  fg: Uint32Array;
  bg: Uint32Array;
  flags: Uint8Array;
  /** Another number after every change, for whoever draws it. */
  version = 0;
  private drawn: { version: number; spans: Span[] } | null = null;

  constructor(cols: number, bg: Color) {
    this.chars = new Array<string>(cols).fill(' ');
    this.fg = new Uint32Array(cols);
    this.bg = new Uint32Array(cols).fill(bg);
    this.flags = new Uint8Array(cols);
  }

  set(at: number, char: string, fg: Color, bg: Color, flags: number) {
    this.chars[at] = char;
    this.fg[at] = fg;
    this.bg[at] = bg;
    this.flags[at] = flags;
  }

  clear(from: number, to: number, bg: Color) {
    this.chars.fill(' ', from, to);
    this.fg.fill(0, from, to);
    this.bg.fill(bg, from, to);
    this.flags.fill(0, from, to);
    this.version++;
  }

  /** Move the cells from `from` on by `by`; what comes in is empty. */
  shift(from: number, by: number, bg: Color) {
    const cols = this.chars.length;
    if (by > 0) {
      const n = Math.min(by, cols - from);
      this.chars.copyWithin(from + n, from, cols - n);
      for (const cells of [this.fg, this.bg, this.flags]) cells.copyWithin(from + n, from, cols - n);
      this.clear(from, from + n, bg);
    } else {
      const n = Math.min(-by, cols - from);
      this.chars.copyWithin(from, from + n, cols);
      for (const cells of [this.fg, this.bg, this.flags]) cells.copyWithin(from, from + n, cols);
      this.clear(cols - n, cols, bg);
    }
  }

  resize(cols: number) {
    const from = Math.min(cols, this.chars.length);
    const grown = new Row(cols, 0);
    for (let i = 0; i < from; i++) grown.set(i, this.chars[i]!, this.fg[i]!, this.bg[i]!, this.flags[i]!);
    this.chars = grown.chars;
    this.fg = grown.fg;
    this.bg = grown.bg;
    this.flags = grown.flags;
    this.version++;
  }

  spans(): Span[] {
    if (this.drawn?.version === this.version) return this.drawn.spans;
    // Empty cells at the end are not worth drawing.
    let end = this.chars.length;
    while (end > 0 && this.chars[end - 1] === ' ' && this.bg[end - 1] === 0 && this.flags[end - 1] === 0) end--;
    const spans: Span[] = [];
    let last: Span | undefined;
    for (let i = 0; i < end; i++) {
      const [fg, bg, flags] = [this.fg[i]!, this.bg[i]!, this.flags[i]!];
      if (last && last.fg === fg && last.bg === bg && last.flags === flags) last.text += this.chars[i];
      else spans.push((last = { text: this.chars[i]!, fg, bg, flags }));
    }
    this.drawn = { version: this.version, spans };
    return spans;
  }
}

interface Cursor {
  x: number;
  y: number;
  fg: Color;
  bg: Color;
  flags: number;
  /** Which character sets draw lines, and which of the two is in use. */
  drawing: [boolean, boolean];
  shift: 0 | 1;
}

const home = (): Cursor => ({ x: 0, y: 0, fg: 0, bg: 0, flags: 0, drawing: [false, false], shift: 0 });

enum In {
  Text,
  Escape,
  /** After `ESC (` and the like: one more character. */
  Charset,
  Sequence,
  /** Something for the terminal program (a title, the clipboard, …): dropped. */
  String,
  StringEscape,
}

export class Screen {
  rows: Row[] = [];
  /** What scrolled off the top, oldest first, and how many lines did in all. */
  history: Span[][] = [];
  scrolled = 0;
  cursorShown = true;
  /** The arrow keys are to be told in the way of full-screen programs. */
  appKeys = false;
  /** What is pasted is to be marked as such. */
  marksPaste = false;
  /** Another number after everything written. */
  version = 0;

  private cursor = home();
  private saved = home();
  /** The first screen, while a program uses the second. */
  private first: { rows: Row[]; cursor: Cursor } | null = null;
  private top = 0;
  private bottom: number;
  private wraps = true;
  private inserts = false;
  private origin = false;
  /** The cursor is past the last column: the next character begins a line. */
  private wrapNext = false;
  private tabs = new Set<number>();
  private last = '';

  private state: In = In.Text;
  private params = '';
  private high = '';
  private charset = 0;

  constructor(
    public cols: number,
    public height: number,
    /** Type an answer into the shell. */
    private answer: (text: string) => void = () => {},
  ) {
    this.bottom = height - 1;
    this.reset();
  }

  get x() {
    return Math.min(this.cursor.x, this.cols - 1);
  }
  get y() {
    return this.cursor.y;
  }

  private row = () => this.rows[this.cursor.y]!;
  private blank = () => new Row(this.cols, this.cursor.bg);

  /** As it was at first, without what was printed before. */
  reset() {
    this.cursor = home();
    this.saved = home();
    this.first = null;
    this.rows = Array.from({ length: this.height }, this.blank);
    this.history = [];
    this.scrolled = 0;
    [this.top, this.bottom] = [0, this.height - 1];
    [this.wraps, this.inserts, this.origin, this.wrapNext] = [true, false, false, false];
    [this.cursorShown, this.appKeys, this.marksPaste] = [true, false, false];
    this.tabs = new Set(Array.from({ length: Math.ceil(500 / 8) }, (_, i) => i * 8));
    this.state = In.Text;
    this.params = '';
    this.high = '';
    this.last = '';
    this.version++;
  }

  resize(cols: number, height: number) {
    if (cols === this.cols && height === this.height) return;
    const fit = (rows: Row[], cursor: Cursor, keep: boolean) => {
      // The cursor's line stays: what is above it goes, then what is below.
      while (rows.length > height) {
        if (cursor.y < rows.length - 1) rows.pop();
        else {
          const gone = rows.shift()!;
          if (keep) this.keep(gone);
          cursor.y--;
        }
      }
      if (cols !== this.cols) rows.forEach((row) => row.resize(cols));
      while (rows.length < height) rows.push(new Row(cols, 0));
      cursor.x = Math.min(cursor.x, cols - 1);
    };
    fit(this.rows, this.cursor, !this.first);
    if (this.first) fit(this.first.rows, this.first.cursor, true);
    this.cols = cols;
    this.height = height;
    [this.top, this.bottom] = [0, height - 1];
    this.wrapNext = false;
    this.version++;
  }

  private keep(row: Row) {
    this.history.push(row.spans());
    this.scrolled++;
    // In steps: taking one off the front of a long list costs all of it.
    if (this.history.length > MAX_HISTORY + 500) this.history.splice(0, this.history.length - MAX_HISTORY);
  }

  write(text: string) {
    let i = 0;
    if (this.high) {
      text = this.high + text;
      this.high = '';
    }
    while (i < text.length) {
      const code = text.charCodeAt(i);
      if (this.state === In.Text && code >= 0x20 && code !== 0x7f) {
        if (code < 0x80 || code < 0xd800 || code > 0xdbff) {
          // 0x80 to 0x9f are control characters of another age.
          if (code < 0x80 || code > 0x9f) this.put(text[i]!, code);
          i++;
          continue;
        }
        if (i + 1 === text.length) {
          this.high = text[i]!;
          break;
        }
        const point = text.codePointAt(i)!;
        this.put(String.fromCodePoint(point), point);
        i += point > 0xffff ? 2 : 1;
        continue;
      }
      this.step(text[i]!, code);
      i++;
    }
    this.version++;
  }

  private step(char: string, code: number) {
    if (this.state === In.String || this.state === In.StringEscape) {
      const ended = code === 7 || code === 0x18 || code === 0x1a || (this.state === In.StringEscape && char === '\\');
      if (ended) this.state = In.Text;
      else if (code === 0x1b) this.state = In.StringEscape;
      else if (this.state === In.StringEscape) {
        // Not its end but the start of something else, which it breaks off.
        this.state = In.Escape;
        this.step(char, code);
      }
      return;
    }
    if (code < 0x20 || code === 0x7f) return this.control(code);
    if (this.state === In.Escape) return this.escape(char);
    if (this.state === In.Charset) {
      if (this.charset < 2) this.cursor.drawing[this.charset as 0 | 1] = char === '0';
      this.state = In.Text;
      return;
    }
    if (this.state === In.Sequence) {
      if (code >= 0x40) {
        this.state = In.Text;
        this.sequence(char, this.params);
      } else if (this.params.length < 256) this.params += char;
    }
  }

  private control(code: number) {
    switch (code) {
      case 0x08:
        this.moveTo(this.x - 1, this.cursor.y);
        break;
      case 0x09: {
        let x = this.x + 1;
        while (x < this.cols - 1 && !this.tabs.has(x)) x++;
        this.moveTo(x, this.cursor.y);
        break;
      }
      case 0x0a:
      case 0x0b:
      case 0x0c:
        this.lineFeed();
        break;
      case 0x0d:
        this.moveTo(0, this.cursor.y);
        break;
      case 0x0e:
        this.cursor.shift = 1;
        break;
      case 0x0f:
        this.cursor.shift = 0;
        break;
      case 0x18:
      case 0x1a:
        this.state = In.Text;
        break;
      case 0x1b:
        this.state = In.Escape;
        break;
    }
  }

  private escape(char: string) {
    this.state = In.Text;
    switch (char) {
      case '[':
        this.params = '';
        this.state = In.Sequence;
        break;
      case ']':
      case 'P':
      case 'X':
      case '^':
      case '_':
        this.state = In.String;
        break;
      case '(':
      case ')':
      case '*':
      case '+':
      case '#':
      case ' ':
      case '%':
        this.charset = '()'.indexOf(char) < 0 ? 2 : '()'.indexOf(char);
        this.state = In.Charset;
        break;
      case '7':
        this.save();
        break;
      case '8':
        this.restore();
        break;
      case 'D':
        this.lineFeed();
        break;
      case 'E':
        this.moveTo(0, this.cursor.y);
        this.lineFeed();
        break;
      case 'H':
        this.tabs.add(this.x);
        break;
      case 'M':
        this.wrapNext = false;
        if (this.cursor.y === this.top) this.scroll(-1);
        else if (this.cursor.y > 0) this.cursor.y--;
        break;
      case 'c': {
        // A program may clear the screen, not what scrolled off it before.
        const { history, scrolled } = this;
        this.reset();
        Object.assign(this, { history, scrolled });
        break;
      }
    }
  }

  private save() {
    this.saved = { ...this.cursor, drawing: [...this.cursor.drawing] };
  }

  private restore() {
    this.cursor = { ...this.saved, drawing: [...this.saved.drawing] };
    this.moveTo(this.cursor.x, this.cursor.y);
  }

  private moveTo(x: number, y: number) {
    this.wrapNext = false;
    this.cursor.x = Math.max(0, Math.min(this.cols - 1, x));
    this.cursor.y = Math.max(0, Math.min(this.height - 1, y));
  }

  /** Up or down, not across the edge of what scrolls when inside it. */
  private moveBy(rows: number) {
    const { y } = this.cursor;
    const to = rows < 0 ? Math.max(y >= this.top ? this.top : 0, y + rows) : Math.min(y <= this.bottom ? this.bottom : this.height - 1, y + rows);
    this.moveTo(this.x, to);
  }

  private lineFeed() {
    this.wrapNext = false;
    if (this.cursor.y === this.bottom) this.scroll(1);
    else if (this.cursor.y < this.height - 1) this.cursor.y++;
  }

  /** Scroll what is between the edges, up when positive. */
  private scroll(by: number, from = this.top) {
    const n = Math.min(Math.abs(by), this.bottom - from + 1);
    for (let i = 0; i < n; i++) {
      if (by > 0) {
        const [gone] = this.rows.splice(from, 1);
        if (from === 0 && !this.first) this.keep(gone!);
        this.rows.splice(this.bottom, 0, this.blank());
      } else {
        this.rows.splice(this.bottom, 1);
        this.rows.splice(from, 0, this.blank());
      }
    }
  }

  private put(char: string, code: number) {
    const { cursor } = this;
    if (cursor.drawing[cursor.shift] && code >= 0x60 && code <= 0x7e) char = DRAWING[code - 0x60]!;
    const width = widthOf(char, code);
    if (width < 0) return;
    if (width === 0) {
      // A mark goes on the character before it.
      const row = this.row();
      let at = this.wrapNext ? cursor.x : cursor.x - 1;
      if (at > 0 && row.chars[at] === '') at--;
      if (at >= 0 && row.chars[at]!.length <= MAX_MARKS) {
        row.chars[at] += char;
        row.version++;
      }
      return;
    }
    if (this.wrapNext || cursor.x + width > this.cols) {
      if (this.wraps) {
        cursor.x = 0;
        this.lineFeed();
      } else cursor.x = this.cols - width;
      this.wrapNext = false;
    }
    const row = this.row();
    if (this.inserts) row.shift(cursor.x, width, cursor.bg);
    // Half of a wide character that is written over goes altogether.
    if (row.chars[cursor.x] === '' && cursor.x > 0) row.chars[cursor.x - 1] = ' ';
    if (row.chars[cursor.x + width] === '') row.chars[cursor.x + width] = ' ';
    row.set(cursor.x, char, cursor.fg, cursor.bg, cursor.flags);
    if (width === 2) row.set(cursor.x + 1, '', cursor.fg, cursor.bg, cursor.flags);
    row.version++;
    this.last = char;
    if (cursor.x + width >= this.cols) {
      cursor.x = this.cols - 1;
      this.wrapNext = true;
    } else cursor.x += width;
  }

  private sequence(char: string, raw: string) {
    // `?25`, `>`, `!`: marks around the numbers that make it another sequence.
    const mark = /^[<-?]/.exec(raw)?.[0] ?? '';
    const middle = /[ -/]+$/.exec(raw)?.[0] ?? '';
    const list = raw.slice(mark.length, raw.length - middle.length);
    if (middle) {
      if (middle === '!' && char === 'p') this.soften();
      return;
    }
    if (char === 'm') return mark ? undefined : this.style(list);
    const numbers = list.split(';', MAX_PARAMS).map((part) => Math.min(65535, parseInt(part, 10) || 0));
    if (mark === '?') {
      if (char === 'h' || char === 'l') for (const mode of numbers) this.mode(mode, char === 'h');
      return;
    }
    if (mark) {
      if (mark === '>' && char === 'c') this.answer('\x1b[>0;0;0c');
      return;
    }
    const n = Math.max(1, numbers[0]!);
    const { cursor } = this;
    const base = this.origin ? this.top : 0;
    switch (char) {
      case '@':
        this.row().shift(this.x, n, cursor.bg);
        break;
      case 'A':
        this.moveBy(-n);
        break;
      case 'B':
      case 'e':
        this.moveBy(n);
        break;
      case 'C':
      case 'a':
        this.moveTo(this.x + n, cursor.y);
        break;
      case 'D':
        this.moveTo(this.x - n, cursor.y);
        break;
      case 'E':
        this.moveBy(n);
        cursor.x = 0;
        break;
      case 'F':
        this.moveBy(-n);
        cursor.x = 0;
        break;
      case 'G':
      case '`':
        this.moveTo(n - 1, cursor.y);
        break;
      case 'H':
      case 'f':
        this.moveTo(Math.max(1, numbers[1] ?? 1) - 1, base + n - 1);
        break;
      case 'I':
        for (let i = 0; i < Math.min(n, this.cols); i++) this.control(0x09);
        break;
      case 'Z': {
        let { x } = this;
        for (let i = 0; i < Math.min(n, this.cols) && x > 0; i++) do x--; while (x > 0 && !this.tabs.has(x));
        this.moveTo(x, cursor.y);
        break;
      }
      case 'J':
        this.erase(numbers[0]!);
        break;
      case 'K':
        this.wrapNext = false;
        this.row().clear(numbers[0] === 0 ? this.x : 0, numbers[0] === 1 ? this.x + 1 : this.cols, cursor.bg);
        break;
      case 'L':
        if (cursor.y >= this.top && cursor.y <= this.bottom) this.scroll(-n, cursor.y);
        break;
      case 'M':
        if (cursor.y >= this.top && cursor.y <= this.bottom) this.removeLines(n);
        break;
      case 'P':
        this.row().shift(this.x, -n, cursor.bg);
        break;
      case 'S':
        this.scroll(n);
        break;
      case 'T':
        this.scroll(-n);
        break;
      case 'X':
        this.row().clear(this.x, Math.min(this.cols, this.x + n), cursor.bg);
        break;
      case 'b':
        // At most a screen of them, whatever is asked for.
        if (this.last) for (let i = 0; i < Math.min(n, this.cols * this.height); i++) this.put(this.last, this.last.codePointAt(0)!);
        break;
      case 'c':
        if (numbers[0] === 0) this.answer('\x1b[?6c');
        break;
      case 'd':
        this.moveTo(this.x, base + n - 1);
        break;
      case 'g':
        if (numbers[0] === 3) this.tabs.clear();
        else if (numbers[0] === 0) this.tabs.delete(this.x);
        break;
      case 'h':
      case 'l':
        if (numbers.includes(4)) this.inserts = char === 'h';
        break;
      case 'n':
        if (numbers[0] === 5) this.answer('\x1b[0n');
        else if (numbers[0] === 6) this.answer(`\x1b[${cursor.y - base + 1};${this.x + 1}R`);
        break;
      case 'r': {
        const top = n - 1;
        const bottom = Math.min(this.height, numbers[1] || this.height) - 1;
        if (top < bottom) {
          [this.top, this.bottom] = [top, bottom];
          this.moveTo(0, this.origin ? top : 0);
        }
        break;
      }
      case 's':
        this.save();
        break;
      case 'u':
        this.restore();
        break;
    }
  }

  /** Lines taken out of the middle did not scroll off the top: they are gone. */
  private removeLines(n: number) {
    const count = Math.min(n, this.bottom - this.cursor.y + 1);
    this.rows.splice(this.cursor.y, count);
    this.rows.splice(this.bottom - count + 1, 0, ...Array.from({ length: count }, this.blank));
  }

  private erase(what: number) {
    const { bg, y } = this.cursor;
    this.wrapNext = false;
    if (what === 3) {
      this.history = [];
      return;
    }
    if (what === 0) this.row().clear(this.x, this.cols, bg);
    if (what === 1) this.row().clear(0, this.x + 1, bg);
    const [from, to] = what === 0 ? [y + 1, this.height] : what === 1 ? [0, y] : what === 2 ? [0, this.height] : [0, 0];
    for (let i = from; i < to; i++) this.rows[i]!.clear(0, this.cols, bg);
  }

  private soften() {
    [this.top, this.bottom] = [0, this.height - 1];
    [this.wraps, this.inserts, this.origin, this.cursorShown, this.appKeys] = [true, false, false, true, false];
    Object.assign(this.cursor, { fg: 0, bg: 0, flags: 0, drawing: [false, false], shift: 0 });
  }

  private mode(mode: number, on: boolean) {
    switch (mode) {
      case 1:
        this.appKeys = on;
        break;
      case 6:
        this.origin = on;
        this.moveTo(0, on ? this.top : 0);
        break;
      case 7:
        this.wraps = on;
        break;
      case 25:
        this.cursorShown = on;
        break;
      case 2004:
        this.marksPaste = on;
        break;
      case 47:
      case 1047:
      case 1049:
        if (on && !this.first) {
          this.first = { rows: this.rows, cursor: { ...this.cursor, drawing: [...this.cursor.drawing] } };
          this.rows = Array.from({ length: this.height }, this.blank);
        } else if (!on && this.first) {
          this.rows = this.first.rows;
          if (mode === 1049) this.cursor = this.first.cursor;
          this.first = null;
        }
        [this.top, this.bottom] = [0, this.height - 1];
        this.moveTo(this.cursor.x, this.cursor.y);
        break;
    }
  }

  private style(list: string) {
    const { cursor } = this;
    // `38:2::r:g:b` is one parameter with parts, `38;2;r;g;b` five of them.
    const parts = list.split(/[;]/, MAX_PARAMS);
    for (let i = 0; i < parts.length; i++) {
      const sub = parts[i]!.split(':');
      const n = parseInt(sub[0]!, 10) || 0;
      if (n === 0) Object.assign(cursor, { fg: 0, bg: 0, flags: 0 });
      else if (n === 1) cursor.flags |= BOLD;
      else if (n === 2) cursor.flags |= DIM;
      else if (n === 3) cursor.flags |= ITALIC;
      else if (n === 4) cursor.flags = sub[1] === '0' ? cursor.flags & ~UNDERLINE : cursor.flags | UNDERLINE;
      else if (n === 7) cursor.flags |= INVERSE;
      else if (n === 8) cursor.flags |= HIDDEN;
      else if (n === 9) cursor.flags |= STRIKE;
      else if (n === 21) cursor.flags |= UNDERLINE;
      else if (n === 22) cursor.flags &= ~(BOLD | DIM);
      else if (n === 23) cursor.flags &= ~ITALIC;
      else if (n === 24) cursor.flags &= ~UNDERLINE;
      else if (n === 27) cursor.flags &= ~INVERSE;
      else if (n === 28) cursor.flags &= ~HIDDEN;
      else if (n === 29) cursor.flags &= ~STRIKE;
      else if (n >= 30 && n <= 37) cursor.fg = n - 29;
      else if (n === 39) cursor.fg = 0;
      else if (n >= 40 && n <= 47) cursor.bg = n - 39;
      else if (n === 49) cursor.bg = 0;
      else if (n >= 90 && n <= 97) cursor.fg = n - 81;
      else if (n >= 100 && n <= 107) cursor.bg = n - 91;
      else if (n === 38 || n === 48) {
        const rest = sub.length > 1 ? sub.slice(1) : parts.slice(i + 1, i + 5);
        const kind = rest[0];
        const byte = (text: string | undefined) => Math.min(255, parseInt(text ?? '', 10) || 0);
        let color: Color | null = null;
        if (kind === '5') color = 1 + byte(rest[1]);
        // With parts there may be a colour space before the colour.
        else if (kind === '2') color = RGB + rest.slice(sub.length > 4 + 1 ? 2 : 1).slice(0, 3).reduce((all, part) => all * 256 + byte(part), 0);
        if (sub.length === 1) i += kind === '5' ? 2 : kind === '2' ? 4 : 0;
        if (color !== null) cursor[n === 38 ? 'fg' : 'bg'] = color;
      }
    }
  }
}

// ---- what is typed ---------------------------------------------------------------------

export interface Key {
  key: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}

const ARROWS: Record<string, string> = { ArrowUp: 'A', ArrowDown: 'B', ArrowRight: 'C', ArrowLeft: 'D', Home: 'H', End: 'F' };
const EDITING: Record<string, number> = { Insert: 2, Delete: 3, PageUp: 5, PageDown: 6, F5: 15, F6: 17, F7: 18, F8: 19, F9: 20, F10: 21, F11: 23, F12: 24 };
const FIRST_KEYS: Record<string, string> = { F1: 'P', F2: 'Q', F3: 'R', F4: 'S' };

/** What a key types into a terminal; null when it is none of its keys. */
export function keyInput({ key, ctrlKey, altKey, shiftKey, metaKey }: Key, appKeys: boolean): string | null {
  if (metaKey) return null;
  const mods = 1 + (shiftKey ? 1 : 0) + (altKey ? 2 : 0) + (ctrlKey ? 4 : 0);
  if (ARROWS[key]) return mods > 1 ? `\x1b[1;${mods}${ARROWS[key]}` : `\x1b${appKeys ? 'O' : '['}${ARROWS[key]}`;
  if (EDITING[key]) return `\x1b[${EDITING[key]}${mods > 1 ? `;${mods}` : ''}~`;
  if (FIRST_KEYS[key]) return mods > 1 ? `\x1b[1;${mods}${FIRST_KEYS[key]}` : `\x1bO${FIRST_KEYS[key]}`;
  const alt = altKey ? '\x1b' : '';
  if (key === 'Enter') return `${alt}\r`;
  if (key === 'Backspace') return alt + (ctrlKey ? '\x08' : '\x7f');
  if (key === 'Tab') return shiftKey ? '\x1b[Z' : '\t';
  if (key === 'Escape') return `${alt}\x1b`;
  if ([...key].length !== 1) return null;
  // Both at once is AltGr on some systems: a character, not a command.
  if (ctrlKey && altKey) return key;
  if (ctrlKey) {
    if (key === ' ' || key === '@') return '\0';
    if (key === '/') return '\x1f';
    if (key === '?') return '\x7f';
    const code = key.toUpperCase().charCodeAt(0);
    return code >= 0x41 && code <= 0x5f ? String.fromCharCode(code - 0x40) : null;
  }
  return alt + key;
}

/**
 * What a pasted text types. Without control characters: a page can put an
 * escape sequence on the clipboard next to an innocent text, and one that
 * says "the paste ends here" would have the rest run as commands.
 */
export function pasteInput(text: string, marked: boolean): string {
  const clean = text.replace(/\r\n?|\n/g, '\r').replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '');
  return marked ? `\x1b[200~${clean}\x1b[201~` : clean;
}
