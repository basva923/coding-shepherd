// A small Markdown renderer that produces React elements directly.
// No HTML is ever parsed or injected, so model output cannot inject markup.
// Supported: fenced code, headings, lists (nested by indentation), block
// quotes, tables, horizontal rules, paragraphs; inline code, bold, italic,
// strikethrough and links (http, https and mailto only). A fenced `mermaid`
// block is drawn as a diagram (see components/Diagram.tsx). A picture is shown
// when it is a file of the session the text belongs to; one from elsewhere
// is a link, so that reading a text never fetches anything from anywhere.

import { createContext, memo, useContext, useMemo, useState, type ReactNode } from 'react';
import { Diagram } from './components/Diagram';
import { Picture } from './components/Picture';
import { highlight, languageOf, type Token } from './highlight';
import { copyText, filePath, pictureType } from './lib';
import { worktreeQuery } from './worktrees';

/**
 * The session whose files a text talks about. Inside it, a code span such
 * as `src/app.py:42` links to that line in the session's Files view.
 */
export const FileLinks = createContext<string | null>(null);

/**
 * The folder of that session the text itself is in, which is where its
 * pictures are looked for: empty for what an agent says (the session's own
 * folder), `docs` for the preview of `docs/guide.md`.
 */
export const FileFolder = createContext('');

/** The worktree of that session's repository the text is in, when it is not the session's own. */
export const FileWorktree = createContext('');

/** The file of the session a picture in a text names, or null when it is not one (an address, a way out of the folder). */
export function embeddedPath(folder: string, src: string): string | null {
  if (/^[a-z][a-z0-9+.-]*:/i.test(src) || src.startsWith('//')) return null;
  let path = src.replace(/[?#].*$/, '');
  try {
    path = decodeURIComponent(path);
  } catch {
    /* a percent sign that is just a percent sign */
  }
  // A leading slash is the top of the session's folder, as it is the top of a repository.
  const parts = path.startsWith('/') ? [] : folder.split('/').filter(Boolean);
  for (const part of path.split('/')) {
    if (part === '..') {
      if (!parts.length) return null;
      parts.pop();
    } else if (part && part !== '.') parts.push(part);
  }
  return parts.length ? parts.join('/') : null;
}

/** `![alt](src)`: the picture when it is one of the session's files, else what was written. */
function Embedded({ alt, src, whole }: { alt: string; src: string; whole: string }) {
  const session = useContext(FileLinks);
  const folder = useContext(FileFolder);
  const worktree = useContext(FileWorktree);
  const url = safeHref(src);
  if (url)
    return (
      <a href={url} target="_blank" rel="noreferrer noopener">
        {alt || url}
      </a>
    );
  const path = session ? embeddedPath(folder, src) : null;
  const type = path ? pictureType(path) : undefined;
  if (!session || !path || !type) return <>{whole}</>;
  return <Picture src={`/api/sessions/${session}/files/raw?path=${encodeURIComponent(path)}${worktreeQuery(worktree, '&')}`} type={type} alt={alt || path} className="picture-thumb" />;
}

/** `path/to/file.ext:12` or `file.ext:12-18`: a file with an extension, and a line. */
const FILE_REF = /^((?:[\w@.+-]+\/)*[\w@.+-]+\.[A-Za-z0-9]{1,8}):(\d+)(?:-\d+)?$/;

const INLINE = /(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)|\*\*([^*\n]+?)\*\*|__([^_\n]+?)__|~~([^~\n]+?)~~|\*([^*\s][^*\n]*?)\*|\b_([^_\s][^_\n]*?)_\b|\[([^\]\n]+)\]\(([^)\s]+)\)|(https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"])|!\[([^\]\n]*)\]\(([^)\s]+)(?:\s+"[^"\n]*")?\)/g;

const safeHref = (href: string) => (/^(https?:|mailto:)/i.test(href) ? href : undefined);

function inline(text: string, keyPrefix = '', session: string | null = null): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(INLINE)) {
    const start = match.index ?? 0;
    if (start > last) out.push(text.slice(last, start));
    const key = `${keyPrefix}${index++}`;
    const [whole, , code, bold1, bold2, strike, em1, em2, label, href, bare, alt, src] = match;
    const ref = code !== undefined && session ? FILE_REF.exec(code) : null;
    if (ref)
      out.push(
        <a key={key} className="file-ref" href={`#${filePath(session!, ref[1]!, Number(ref[2]))}`}>
          <code>{code}</code>
        </a>,
      );
    else if (code !== undefined) out.push(<code key={key}>{code}</code>);
    else if (bold1 ?? bold2) out.push(<strong key={key}>{inline((bold1 ?? bold2)!, `${key}.`, session)}</strong>);
    else if (strike) out.push(<del key={key}>{inline(strike, `${key}.`, session)}</del>);
    else if (em1 ?? em2) out.push(<em key={key}>{inline((em1 ?? em2)!, `${key}.`, session)}</em>);
    else if (label && href) {
      const url = safeHref(href);
      out.push(
        url ? (
          <a key={key} href={url} target="_blank" rel="noreferrer noopener">
            {inline(label, `${key}.`)}
          </a>
        ) : (
          whole
        ),
      );
    } else if (src) {
      out.push(<Embedded key={key} alt={alt ?? ''} src={src} whole={whole} />);
    } else if (bare) {
      out.push(
        <a key={key} href={bare} target="_blank" rel="noreferrer noopener">
          {bare}
        </a>,
      );
    }
    last = start + whole.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

/** Highlighted source lines as elements. */
export function renderTokens(tokens: Token[]): ReactNode[] {
  return tokens.map(([cls, text], index) => (cls ? <span key={index} className={`t-${cls}`}>{text}</span> : text));
}

export function CodeBlock({ code, language }: { code: string; language?: string }) {
  const [copied, setCopied] = useState(false);
  // Very large blocks are shown plain: colouring them is not worth the time.
  const lines = useMemo(() => (code.length < 60_000 ? highlight(languageOf(language ?? ''), code) : null), [code, language]);
  return (
    <div className="codeblock">
      <div className="codeblock-bar">
        <span>{language || 'text'}</span>
        <button
          type="button"
          onClick={async () => {
            if (await copyText(code)) {
              setCopied(true);
              setTimeout(() => setCopied(false), 1500);
            }
          }}
        >
          {copied ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre>
        <code>{lines ? lines.map((tokens, index) => <span key={index}>{renderTokens(tokens)}{index < lines.length - 1 ? '\n' : ''}</span>) : code}</code>
      </pre>
    </div>
  );
}

interface ListItem {
  indent: number;
  ordered: boolean;
  text: string;
}

function renderList(items: ListItem[], key: string, session: string | null): ReactNode {
  // Group by indentation: deeper items nest under the item before them.
  const base = Math.min(...items.map((i) => i.indent));
  const groups: { item: ListItem; children: ListItem[] }[] = [];
  for (const item of items) {
    if (item.indent <= base || groups.length === 0) groups.push({ item, children: [] });
    else groups[groups.length - 1]!.children.push(item);
  }
  const Tag = items[0]!.ordered ? 'ol' : 'ul';
  return (
    <Tag key={key}>
      {groups.map((group, i) => (
        <li key={i}>
          {inline(group.item.text, '', session)}
          {group.children.length > 0 && renderList(group.children, `${key}.${i}`, session)}
        </li>
      ))}
    </Tag>
  );
}

const LIST = /^(\s*)([-*+]|\d{1,3}[.)])\s+(.*)$/;
const splitRow = (line: string) =>
  line
    .trim()
    .replace(/^\||\|$/g, '')
    .split('|')
    .map((cell) => cell.trim());

function blocks(source: string, session: string | null): ReactNode[] {
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  const out: ReactNode[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i]!;
    const key = `b${i}`;
    if (!line.trim()) {
      i++;
      continue;
    }
    const fence = line.match(/^\s*(`{3,}|~{3,})\s*([\w+#.-]*)/);
    if (fence) {
      const body: string[] = [];
      i++;
      // An unterminated fence (still streaming) runs to the end.
      while (i < lines.length && !lines[i]!.trim().startsWith(fence[1]!)) body.push(lines[i++]!);
      const closed = i < lines.length;
      i++;
      // A diagram is drawn once its block is complete; until then it is code.
      if (closed && fence[2]!.toLowerCase() === 'mermaid') out.push(<Diagram key={key} code={body.join('\n')} />);
      else out.push(<CodeBlock key={key} code={body.join('\n')} language={fence[2]} />);
      continue;
    }
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    if (heading) {
      const level = Math.min(heading[1]!.length + 2, 6) as 3 | 4 | 5 | 6;
      const Tag = `h${level}` as const;
      out.push(<Tag key={key}>{inline(heading[2]!.replace(/\s+#+\s*$/, ''), '', session)}</Tag>);
      i++;
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      out.push(<hr key={key} />);
      i++;
      continue;
    }
    if (line.trimStart().startsWith('>')) {
      const body: string[] = [];
      while (i < lines.length && lines[i]!.trimStart().startsWith('>')) body.push(lines[i++]!.replace(/^\s*>\s?/, ''));
      out.push(<blockquote key={key}>{blocks(body.join('\n'), session)}</blockquote>);
      continue;
    }
    if (line.includes('|') && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(lines[i + 1] ?? '')) {
      const head = splitRow(line);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i]!.includes('|') && lines[i]!.trim()) rows.push(splitRow(lines[i++]!));
      out.push(
        <div className="table-wrap" key={key}>
          <table>
            <thead>
              <tr>
                {head.map((cell, c) => (
                  <th key={c}>{inline(cell, '', session)}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((row, r) => (
                <tr key={r}>
                  {head.map((_, c) => (
                    <td key={c}>{inline(row[c] ?? '', '', session)}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      continue;
    }
    if (LIST.test(line)) {
      const items: ListItem[] = [];
      while (i < lines.length) {
        const match = lines[i]!.match(LIST);
        if (match) {
          items.push({ indent: match[1]!.length, ordered: /\d/.test(match[2]!), text: match[3]! });
        } else if (lines[i]!.trim() && /^\s{2,}/.test(lines[i]!) && items.length > 0) {
          // Continuation line of the previous item.
          items[items.length - 1]!.text += ` ${lines[i]!.trim()}`;
        } else {
          break;
        }
        i++;
      }
      out.push(renderList(items, key, session));
      continue;
    }
    const paragraph: string[] = [];
    while (i < lines.length && lines[i]!.trim() && !/^\s*(`{3,}|~{3,}|#{1,6}\s|>)/.test(lines[i]!) && !LIST.test(lines[i]!)) paragraph.push(lines[i++]!);
    // As in CommonMark, a single line break inside a paragraph is a space
    // (text wrapped in the source flows on); only a line that ends in two
    // spaces or a backslash breaks the line there.
    out.push(
      <p key={key}>
        {paragraph.flatMap((text, n) => {
          const last = n === paragraph.length - 1;
          const hard = !last && /( {2,}|\\)$/.test(text);
          const line = n === 0 ? text : text.trimStart();
          const words = inline(last ? line : line.replace(/\s*\\?$/, ''), `${n}.`, session);
          return last ? words : [...words, hard ? <br key={`br${n}`} /> : ' '];
        })}
      </p>,
    );
  }
  return out;
}

export const Markdown = memo(function Markdown({ text }: { text: string }) {
  const session = useContext(FileLinks);
  return <div className="md">{blocks(text, session)}</div>;
});
