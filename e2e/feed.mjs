// A stand-in release feed for the update tests: it announces a version far
// ahead of whatever is being tested, with release notes.
import http from 'node:http';

const release = {
  version: '99.0.0',
  notes: '### Added\n\n- A feature from the future, announced by the test feed.\n\n### Fixed\n\n- Everything.',
};

http
  .createServer((req, res) => {
    if (req.url === '/release.json') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify(release));
    } else {
      res.writeHead(404);
      res.end('not found');
    }
  })
  .listen(Number(process.argv[2]), '127.0.0.1');
