# Security policy

Coding Shepherd lets people run coding agents on their machines, so its
security matters. Thank you for helping keep it safe.

## Reporting a vulnerability

Please **do not open a public issue** for security problems. Report them
privately through GitHub instead: open the repository's **Security** tab and
choose **Report a vulnerability**.

Include what you found, how to reproduce it, and the impact you expect. You
will get an acknowledgement within a few days, and a fix or a plan once the
problem is understood. Please give us a reasonable time to release a fix
before you disclose it.

## Supported versions

Only the latest release receives security fixes.

## Scope

The security model is described in
[docs/SECURITY-MODEL.md](docs/SECURITY-MODEL.md). Of particular interest:

- authentication bypasses (passkeys, registration tokens, session cookies);
- a worker reaching data or sessions of another worker, or acting after it
  was revoked;
- cross-origin requests or WebSocket connections that the server accepts;
- install scripts or downloads that can be tampered with.

By design, anyone signed in can run commands on every enrolled worker
through the agents, so that alone is not a vulnerability.
