#!/usr/bin/env python3
"""shepherd-forward: ports of your Coding Shepherd workers, as localhost here.

For a computer on which a worker cannot be installed. This script does one
thing: it listens on 127.0.0.1 for the ports you forwarded to this computer
in the Shepherd UI (Workers -> Port forwarding) and carries each connection,
over one outgoing HTTPS connection to your server, to that port on the
worker's own machine. It runs nothing, reads no files but its own
configuration, and opens nothing that another computer can reach.

Needs Python 3.8 or later and nothing else.

  First time, with the one-time code from the UI:
      python3 shepherd-forward.py https://shepherd.example.com --code <code>
  Afterwards:
      python3 shepherd-forward.py

The code is traded for a token, kept in a file only you can read
(~/.config/shepherd-forward/config.json, or --config). Removing this computer
in the UI makes the token worthless. Stop with Ctrl-C.

A proxy is used when the system or HTTPS_PROXY names one. A server with a
certificate of your own authority: --cafile <pem>, or SSL_CERT_FILE.
"""

import argparse
import asyncio
import base64
import hashlib
import json
import os
import secrets
import socket
import ssl
import struct
import sys
import urllib.error
import urllib.parse
import urllib.request

# The same numbers as the server and the workers (crates/protocol/src/forward.rs).
WINDOW = 256 * 1024  # bytes of a connection that may be on their way, unconfirmed
MAX_CHUNK = 32 * 1024  # bytes in one message
CREDIT_EVERY = WINDOW // 4  # confirm what was written once it comes to this
MIN_PORT = 1024
MAX_STREAMS = 256
MAX_MESSAGE = 1024 * 1024  # nothing the server says is larger
SILENCE = 70  # seconds without a word (the server pings every 25): the link is dead
LOCAL_HOSTS = ("localhost", "127.0.0.1", "::1")


class Fatal(Exception):
    """Something only the person at the keyboard can put right."""


class LinkLost(Exception):
    """The connection to the server is gone; it is made again."""


class Ended(Exception):
    """The other side is done with a connection."""


def say(text):
    print(text, flush=True)


def plain(text, limit=200):
    """Text from the server, safe to print: one line, nothing a terminal acts on."""
    return "".join(c for c in str(text) if c.isprintable())[:limit]


# ---- configuration ------------------------------------------------------------


def default_config():
    if os.name == "nt":
        base = os.environ.get("APPDATA") or os.path.expanduser("~")
    else:
        base = os.environ.get("XDG_CONFIG_HOME") or os.path.join(os.path.expanduser("~"), ".config")
    return os.path.join(base, "shepherd-forward", "config.json")


def load_config(path):
    try:
        with open(path, encoding="utf-8") as file:
            config = json.load(file)
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as error:
        raise Fatal("cannot read %s: %s" % (path, error))
    if not isinstance(config, dict) or not isinstance(config.get("url"), str) or not isinstance(config.get("token"), str):
        raise Fatal("%s is not a configuration of this script" % path)
    return config


def save_config(path, config):
    """Written so that only this user can read it: it holds the token."""
    folder = os.path.dirname(path)
    os.makedirs(folder, mode=0o700, exist_ok=True)
    temporary = path + ".new"
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as file:
        json.dump(config, file, indent=2)
        file.write("\n")
    os.replace(temporary, path)


class Server:
    """Where the server is, from its address."""

    def __init__(self, url, insecure=False):
        parts = urllib.parse.urlsplit(url.strip().rstrip("/"))
        if parts.scheme not in ("http", "https") or not parts.hostname or parts.username or parts.query or parts.fragment:
            raise Fatal("%r is not the address of a server (https://...)" % url)
        self.tls = parts.scheme == "https"
        self.host = parts.hostname
        self.port = parts.port or (443 if self.tls else 80)
        self.path = parts.path.rstrip("/")
        self.local = self.host in LOCAL_HOSTS
        self.url = "%s://%s%s" % (parts.scheme, parts.netloc, self.path)
        # Without TLS the token, and everything forwarded, is readable and
        # changeable by whoever is on the network in between.
        if not self.tls and not self.local and not insecure:
            raise Fatal("%s is not https. Use the https address of your server (or --insecure, if you know what that means)" % self.url)

    def proxy(self):
        """The HTTP proxy to reach the server through, if any: (host, port, credentials)."""
        if self.local:
            return None
        try:
            if urllib.request.proxy_bypass(self.host):
                return None
            address = urllib.request.getproxies().get("https" if self.tls else "http")
        except Exception:
            return None
        if not address:
            return None
        parts = urllib.parse.urlsplit(address if "://" in address else "http://" + address)
        if parts.scheme != "http" or not parts.hostname:
            raise Fatal("the proxy %r is not an http:// proxy, the only kind this script supports" % plain(address))
        credentials = None
        if parts.username:
            pair = "%s:%s" % (urllib.parse.unquote(parts.username), urllib.parse.unquote(parts.password or ""))
            credentials = base64.b64encode(pair.encode()).decode()
        return parts.hostname, parts.port or 80, credentials


def tls_context(cafile):
    try:
        return ssl.create_default_context(cafile=cafile or None)
    except (OSError, ssl.SSLError) as error:
        raise Fatal("cannot read the certificates in %s: %s" % (cafile, error))


def enroll(server, code, context):
    """Trade the one-time code for this computer's token."""
    request = urllib.request.Request(
        server.url + "/forward/enroll",
        data=json.dumps({"code": code}).encode(),
        headers={"content-type": "application/json", "user-agent": "shepherd-forward"},
        method="POST",
    )
    handlers = [urllib.request.HTTPSHandler(context=context)]
    if server.local:
        handlers.append(urllib.request.ProxyHandler({}))
    try:
        with urllib.request.build_opener(*handlers).open(request, timeout=30) as response:
            answer = json.loads(response.read(65536))
    except urllib.error.HTTPError as error:
        try:
            reason = json.loads(error.read(65536)).get("error")
        except Exception:
            reason = None
        raise Fatal("the server refused: %s" % plain(reason or "HTTP %s" % error.code))
    except (OSError, ValueError) as error:
        reason = getattr(error, "reason", error)
        if isinstance(reason, ssl.SSLCertVerificationError):
            raise Fatal(
                "the certificate of %s is not trusted here: %s\n  If it is from an authority of your own, name its certificate with --cafile <pem>."
                % (server.host, reason.verify_message)
            )
        raise Fatal("cannot reach %s: %s" % (server.url, reason))
    token = answer.get("token") if isinstance(answer, dict) else None
    if not isinstance(token, str) or not token:
        raise Fatal("the server gave an answer this script does not understand")
    return token


# ---- the link: one WebSocket to the server ----------------------------------------


def connect_through(proxy, host, port):
    """A TCP connection to host:port through an HTTP proxy (CONNECT)."""
    proxy_host, proxy_port, credentials = proxy
    sock = socket.create_connection((proxy_host, proxy_port), timeout=20)
    try:
        target = "%s:%d" % ("[%s]" % host if ":" in host else host, port)
        request = "CONNECT %s HTTP/1.1\r\nHost: %s\r\n" % (target, target)
        if credentials:
            request += "Proxy-Authorization: Basic %s\r\n" % credentials
        sock.sendall((request + "\r\n").encode("ascii"))
        head = b""
        # Byte by byte: what follows the answer belongs to the tunnel.
        while not head.endswith(b"\r\n\r\n"):
            byte = sock.recv(1)
            if not byte or len(head) > 16384:
                raise LinkLost("the proxy %s:%s closed the connection" % (proxy_host, proxy_port))
            head += byte
        status = head.split(b"\r\n", 1)[0].decode("latin-1")
        if len(status.split()) < 2 or status.split()[1] != "200":
            raise LinkLost("the proxy %s:%s refused: %s" % (proxy_host, proxy_port, plain(status)))
        sock.settimeout(None)
        return sock
    except BaseException:
        sock.close()
        raise


def mask(data, key):
    """A client's frames are masked (RFC 6455); done as one big number, which is fast."""
    count = len(data)
    if not count:
        return data
    repeated = (key * (count // 4 + 1))[:count]
    return (int.from_bytes(data, "big") ^ int.from_bytes(repeated, "big")).to_bytes(count, "big")


class Link:
    def __init__(self, reader, writer):
        self.reader = reader
        self.writer = writer

    @classmethod
    async def open(cls, server, token, context):
        loop = asyncio.get_event_loop()
        proxy = server.proxy()
        secure = context if server.tls else None
        try:
            if proxy:
                sock = await loop.run_in_executor(None, connect_through, proxy, server.host, server.port)
                reader, writer = await asyncio.open_connection(sock=sock, ssl=secure, server_hostname=server.host if secure else None)
            else:
                reader, writer = await asyncio.wait_for(asyncio.open_connection(server.host, server.port, ssl=secure), 30)
        except ssl.SSLCertVerificationError as error:
            raise Fatal(
                "the certificate of %s is not trusted here: %s\n  If it is from an authority of your own, name its certificate with --cafile <pem>."
                % (server.host, error.verify_message)
            )
        except (OSError, asyncio.TimeoutError) as error:
            raise LinkLost("cannot connect to %s: %s" % (server.url, error or "timed out"))
        link = cls(reader, writer)
        try:
            await asyncio.wait_for(link.handshake(server, token), 30)
        except (OSError, asyncio.TimeoutError, asyncio.IncompleteReadError, asyncio.LimitOverrunError) as error:
            link.close()
            raise LinkLost("%s did not answer as a Shepherd server: %s" % (server.url, error or "timed out"))
        except BaseException:
            link.close()
            raise
        return link

    async def handshake(self, server, token):
        key = base64.b64encode(os.urandom(16)).decode()
        default = 443 if server.tls else 80
        host = "[%s]" % server.host if ":" in server.host else server.host
        request = (
            "GET %s/forward/ws HTTP/1.1\r\n"
            "Host: %s\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            "Sec-WebSocket-Key: %s\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            "Authorization: Bearer %s\r\n"
            "User-Agent: shepherd-forward\r\n\r\n"
        ) % (server.path, host if server.port == default else "%s:%d" % (host, server.port), key, token)
        self.writer.write(request.encode("ascii"))
        await self.writer.drain()
        head = (await self.reader.readuntil(b"\r\n\r\n")).decode("latin-1")
        lines = head.split("\r\n")
        status = lines[0].split(" ", 2)
        code = status[1] if len(status) > 1 else ""
        if code == "401":
            raise Fatal("the server no longer knows this computer (was it removed there?). Add it again in the UI and run the new command.")
        if code != "101":
            raise LinkLost("%s answered %s" % (server.url, plain(lines[0])))
        headers = dict((name.strip().lower(), value.strip()) for name, _, value in (line.partition(":") for line in lines[1:]))
        expected = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
        if headers.get("sec-websocket-accept") != expected:
            raise LinkLost("%s did not answer as a WebSocket server" % server.url)

    def close(self):
        try:
            self.writer.transport.abort()
        except Exception:
            pass

    def frame(self, opcode, payload):
        key = os.urandom(4)
        count = len(payload)
        if count < 126:
            head = struct.pack("!BB", 0x80 | opcode, 0x80 | count)
        elif count < 65536:
            head = struct.pack("!BBH", 0x80 | opcode, 0x80 | 126, count)
        else:
            head = struct.pack("!BBQ", 0x80 | opcode, 0x80 | 127, count)
        self.writer.write(head + key + mask(payload, key))

    async def receive(self):
        """The next message from the server, as text."""
        message = b""
        while True:
            first, second = await self.reader.readexactly(2)
            opcode, count = first & 0x0F, second & 0x7F
            if count == 126:
                (count,) = struct.unpack("!H", await self.reader.readexactly(2))
            elif count == 127:
                (count,) = struct.unpack("!Q", await self.reader.readexactly(8))
            if count + len(message) > MAX_MESSAGE:
                raise LinkLost("the server sent something too large to be a message")
            key = await self.reader.readexactly(4) if second & 0x80 else None
            payload = await self.reader.readexactly(count)
            if key:
                payload = mask(payload, key)
            if opcode == 0x8:
                raise LinkLost("the server closed the connection")
            if opcode == 0x9:
                self.frame(0xA, payload)
                continue
            if opcode in (0x0, 0x1, 0x2):
                message += payload
                if first & 0x80:
                    return message.decode("utf-8", "replace")


# ---- forwarding -----------------------------------------------------------------


class Stream:
    """One forwarded connection."""

    def __init__(self):
        self.credit = WINDOW  # bytes this side may still send
        self.credited = asyncio.Event()
        self.incoming = asyncio.Queue()  # what arrives, in order
        self.pending = 0  # arrived, not written to the socket yet
        self.tasks = ()

    def stop(self):
        for task in self.tasks:
            task.cancel()


class Forwarder:
    def __init__(self):
        self.outgoing = None  # messages for the server, while the link is up
        self.listeners = {}  # forward id -> (port, servers, error)
        self.streams = {}

    def tell(self, **message):
        if self.outgoing is not None:
            self.outgoing.put_nowait(json.dumps(message, separators=(",", ":")))

    # -- listening

    async def listen(self, wanted):
        """Listen for exactly these forwards, and say for each how that went."""
        wanted = [f for f in wanted if isinstance(f, dict) and isinstance(f.get("id"), str) and isinstance(f.get("port"), int)][:64]
        ports = dict((f["id"], f["port"]) for f in wanted)
        for forward in [f for f in self.listeners if ports.get(f) != self.listeners[f][0]]:
            port, servers, error = self.listeners.pop(forward)
            for server in servers:
                server.close()
            if not error:
                say("  no longer forwarding localhost:%d" % port)
        for forward in wanted:
            identity, port = forward["id"], forward["port"]
            known = self.listeners.get(identity)
            # One that failed is tried again: the port may be free now.
            if known is None or known[2]:
                servers, error = await self.bind(identity, port)
                self.listeners[identity] = (port, servers, error)
                if error:
                    say("  cannot forward localhost:%d: %s" % (port, error))
                else:
                    say("  http://localhost:%d  ->  %s" % (port, plain(forward.get("label") or "a worker")))
            error = self.listeners[identity][2]
            if error:
                self.tell(f="listening", id=identity, error=error)
            else:
                self.tell(f="listening", id=identity)

    async def bind(self, identity, port):
        if not MIN_PORT <= port <= 65535:
            return [], "port %d is below %d: those belong to the system" % (port, MIN_PORT)

        def accepted(reader, writer):
            return self.carry(identity, reader, writer)

        # On this computer only: never on an address others can reach.
        try:
            servers = [await asyncio.start_server(accepted, "127.0.0.1", port)]
        except OSError as error:
            in_use = error.errno in (98, 48, 10048)
            return [], "port %d is in use on this computer" % port if in_use else "cannot listen on port %d: %s" % (port, error.strerror or error)
        # `localhost` is also ::1, and some programs try only that.
        try:
            servers.append(await asyncio.start_server(accepted, "::1", port))
        except OSError:
            pass
        return servers, None

    # -- one connection

    async def carry(self, forward, reader, writer):
        stream = Stream()
        identity = secrets.token_urlsafe(15)
        if self.outgoing is None or len(self.streams) >= MAX_STREAMS:
            writer.transport.abort()
            return
        self.streams[identity] = stream
        self.tell(f="open", stream=identity, forward=forward)
        stream.tasks = (asyncio.ensure_future(self.up(identity, stream, reader)), asyncio.ensure_future(self.down(identity, stream, writer)))
        error = None
        try:
            # Both directions, neither waiting for the other; over when both
            # are done, or when one fails.
            await asyncio.gather(*stream.tasks)
        except (Ended, asyncio.CancelledError):
            pass
        except OSError as failure:
            error = str(failure)
        finally:
            stream.stop()
            writer.transport.abort() if error else writer.close()
            # Unless the other side, or the link, ended it meanwhile.
            if self.streams.get(identity) is stream:
                del self.streams[identity]
                if error:
                    self.tell(f="close", stream=identity, error=error)
                else:
                    self.tell(f="close", stream=identity)

    async def up(self, identity, stream, reader):
        """This computer's program -> the worker, as far as the window allows."""
        while True:
            while stream.credit <= 0:
                stream.credited.clear()
                await stream.credited.wait()
            data = await reader.read(min(MAX_CHUNK, stream.credit))
            if not data:
                self.tell(f="eof", stream=identity)
                return
            stream.credit -= len(data)
            self.tell(f="data", stream=identity, data=base64.b64encode(data).decode("ascii"))

    async def down(self, identity, stream, writer):
        """The worker -> this computer's program, confirming what was written."""
        written = 0
        while True:
            kind, data = await stream.incoming.get()
            if kind == "close":
                raise Ended()
            if kind == "eof":
                if writer.can_write_eof():
                    writer.write_eof()
                return
            writer.write(data)
            await writer.drain()
            stream.pending -= len(data)
            written += len(data)
            if written >= CREDIT_EVERY:
                self.tell(f="credit", stream=identity, bytes=written)
                written = 0

    def end(self, identity, error=None):
        """End a connection from this side, at once."""
        stream = self.streams.pop(identity, None)
        if stream:
            stream.stop()
            if error:
                self.tell(f="close", stream=identity, error=error)

    # -- what the server says

    async def hear(self, message):
        kind = message.get("f")
        if kind == "listen":
            forwards = message.get("forwards")
            await self.listen(forwards if isinstance(forwards, list) else [])
            return
        identity = message.get("stream")
        stream = self.streams.get(identity) if isinstance(identity, str) else None
        if stream is None:
            return
        if kind == "data":
            try:
                text = message.get("data")
                data = base64.b64decode(text.replace("-", "+").replace("_", "/") + "=" * (-len(text) % 4))
            except Exception:
                data = None
            # More than the window allows: the other end does not keep to the
            # rules, and memory is not its to fill.
            if data is None or len(data) > MAX_CHUNK or stream.pending + len(data) > WINDOW:
                self.end(identity, "the connection sent more than it may")
                return
            stream.pending += len(data)
            stream.incoming.put_nowait(("data", data))
        elif kind == "credit":
            amount = message.get("bytes")
            if isinstance(amount, int) and amount > 0:
                stream.credit = min(stream.credit + amount, WINDOW)
                stream.credited.set()
        elif kind == "eof":
            stream.incoming.put_nowait(("eof", None))
        elif kind == "close":
            if message.get("error"):
                self.end(identity)
            else:
                # In good order: after what is still to be written.
                stream.incoming.put_nowait(("close", None))

    # -- the link

    async def session(self, server, token, context):
        """One connection to the server; returns (by raising) when it ends."""
        link = await Link.open(server, token, context)
        say("Connected to %s" % server.url)
        self.outgoing = asyncio.Queue()

        async def write():
            while True:
                link.frame(0x1, (await self.outgoing.get()).encode())
                await link.writer.drain()

        writer = asyncio.ensure_future(write())
        try:
            while True:
                text = await asyncio.wait_for(link.receive(), SILENCE)
                try:
                    message = json.loads(text)
                except ValueError:
                    continue
                if isinstance(message, dict):
                    await self.hear(message)
        except asyncio.TimeoutError:
            raise LinkLost("the connection went silent")
        except (OSError, asyncio.IncompleteReadError) as error:
            raise LinkLost(str(error) or "the server closed the connection")
        finally:
            # Every connection that went over the link is over. What is
            # listened for stays, and is confirmed when the link is back.
            self.outgoing = None
            writer.cancel()
            link.close()
            for stream in self.streams.values():
                stream.stop()
            self.streams.clear()

    async def run(self, server, token, context):
        delay = 1
        while True:
            started = asyncio.get_event_loop().time()
            try:
                await self.session(server, token, context)
            except LinkLost as lost:
                say("Not connected: %s. Trying again." % plain(lost))
            if asyncio.get_event_loop().time() - started > 30:
                delay = 1
            await asyncio.sleep(delay + secrets.randbelow(1000) / 1000)
            delay = min(delay * 2, 30)


def main():
    parser = argparse.ArgumentParser(
        prog="shepherd-forward.py",
        description="Ports of your Coding Shepherd workers, as localhost on this computer.",
        epilog="Which ports are forwarded here is decided in the Shepherd UI: Workers -> Port forwarding.",
    )
    parser.add_argument("url", nargs="?", help="address of your Shepherd server (needed the first time)")
    parser.add_argument("--code", help="the one-time code from the UI (the first time)")
    parser.add_argument("--config", default=default_config(), help="where the token is kept [%(default)s]")
    parser.add_argument("--cafile", help="certificate (PEM) of the authority that signed the server's, if it is one of your own")
    parser.add_argument("--insecure", action="store_true", help="accept a server address that is not https")
    arguments = parser.parse_args()
    try:
        config = load_config(arguments.config)
        if arguments.code:
            if not arguments.url:
                raise Fatal("with --code, give the address of the server as well")
            server = Server(arguments.url, arguments.insecure)
            cafile = os.path.abspath(arguments.cafile) if arguments.cafile else ""
            token = enroll(server, arguments.code.strip(), tls_context(cafile))
            config = {"url": server.url, "token": token, "cafile": cafile, "insecure": bool(arguments.insecure)}
            save_config(arguments.config, config)
            say("This computer is set up. From now on: python3 %s" % os.path.basename(sys.argv[0]))
        elif config is None:
            raise Fatal("this computer is not set up yet. In the Shepherd UI: Workers -> Port forwarding -> Add a computer, and run the command it shows.")
        elif arguments.url and Server(arguments.url, True).url != config["url"]:
            raise Fatal("this computer is set up for %s. For another server, use another --config." % plain(config["url"]))
        server = Server(config["url"], bool(config.get("insecure")) or arguments.insecure)
        context = tls_context(arguments.cafile or config.get("cafile") or "")
        asyncio.run(Forwarder().run(server, config["token"], context))
    except Fatal as fatal:
        print("error: %s" % fatal, file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 0
    return 0


if __name__ == "__main__":
    sys.exit(main())
