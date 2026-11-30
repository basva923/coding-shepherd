#!/usr/bin/env node
// The release notes of one version, taken from CHANGELOG.md.
//
//   node scripts/release-notes.mjs 0.3.0           the notes, as Markdown
//   node scripts/release-notes.mjs 0.3.0 --json    release.json for the release feed
//
// release.json is what a running server reads to learn that a newer version
// exists and what changed in it.

import fs from 'node:fs';
import path from 'node:path';

const version = (process.argv[2] ?? '').replace(/^v/, '');
if (!/^\d+\.\d+\.\d+$/.test(version)) {
  console.error('usage: release-notes.mjs <version> [--json]');
  process.exit(1);
}
const changelog = fs.readFileSync(path.join(import.meta.dirname, '..', 'CHANGELOG.md'), 'utf8');
const lines = changelog.split('\n');
const start = lines.findIndex((line) => new RegExp(`^## \\[?${version.replaceAll('.', '\\.')}\\]?`).test(line));
if (start < 0) {
  console.error(`CHANGELOG.md has no section for ${version}`);
  process.exit(1);
}
const length = lines.slice(start + 1).findIndex((line) => /^## /.test(line) || /^\[[^\]]+\]: /.test(line));
const notes = lines
  .slice(start + 1, length < 0 ? undefined : start + 1 + length)
  .join('\n')
  .trim();

if (process.argv.includes('--json')) console.log(JSON.stringify({ version, notes }, null, 2));
else console.log(notes);
