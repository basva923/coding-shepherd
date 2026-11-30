// A minimal software authenticator: an independent WebAuthn implementation
// on Node's crypto, enough to register and sign in without a browser. Used
// by the API smoke test and by the browser tests' set-up.

import crypto from 'node:crypto';

const b64 = (buf) => Buffer.from(buf).toString('base64url');

function cborHead(major, n) {
  if (n < 24) return Buffer.from([(major << 5) | n]);
  if (n < 256) return Buffer.from([(major << 5) | 24, n]);
  return Buffer.from([(major << 5) | 25, n >> 8, n & 255]);
}
const cborInt = (n) => (n >= 0 ? cborHead(0, n) : cborHead(1, -1 - n));
const cborBytes = (b) => Buffer.concat([cborHead(2, b.length), b]);
const cborText = (s) => Buffer.concat([cborHead(3, Buffer.byteLength(s)), Buffer.from(s)]);
const cborMap = (entries) => Buffer.concat([cborHead(5, entries.length), ...entries.flat()]);

export class Passkey {
  /** `origin` is the address of the server the passkey is for, e.g. `http://localhost:7700`. */
  constructor(origin) {
    this.origin = origin;
    this.rpId = new URL(origin).hostname;
    const { publicKey, privateKey } = crypto.generateKeyPairSync('ec', { namedCurve: 'P-256' });
    this.privateKey = privateKey;
    const jwk = publicKey.export({ format: 'jwk' });
    this.x = Buffer.from(jwk.x, 'base64url');
    this.y = Buffer.from(jwk.y, 'base64url');
    this.id = crypto.randomBytes(16);
    this.counter = 0;
  }
  authData(attested, flags = 0x05) {
    const head = Buffer.concat([crypto.createHash('sha256').update(this.rpId).digest(), Buffer.from([flags | (attested ? 0x40 : 0)]), Buffer.alloc(4)]);
    head.writeUInt32BE(this.counter, 33);
    if (!attested) return head;
    const cose = cborMap([[cborInt(1), cborInt(2)], [cborInt(3), cborInt(-7)], [cborInt(-1), cborInt(1)], [cborInt(-2), cborBytes(this.x)], [cborInt(-3), cborBytes(this.y)]]);
    const idLen = Buffer.alloc(2);
    idLen.writeUInt16BE(this.id.length);
    return Buffer.concat([head, Buffer.alloc(16), idLen, this.id, cose]);
  }
  clientData(type, challenge, from = this.origin) {
    return Buffer.from(JSON.stringify({ type, challenge, origin: from, crossOrigin: false }));
  }
  /** Answer a registration ceremony. `from` fakes another origin (phishing). */
  create(options, from) {
    const attestation = cborMap([[cborText('fmt'), cborText('none')], [cborText('attStmt'), cborMap([])], [cborText('authData'), cborBytes(this.authData(true))]]);
    return { client_data: b64(this.clientData('webauthn.create', options.challenge, from)), attestation: b64(attestation) };
  }
  /** Answer a sign-in ceremony. */
  get(options, from) {
    this.counter += 1;
    const clientData = this.clientData('webauthn.get', options.challenge, from);
    const authData = this.authData(false);
    const signature = crypto.sign('sha256', Buffer.concat([authData, crypto.createHash('sha256').update(clientData).digest()]), this.privateKey);
    return { id: b64(this.id), client_data: b64(clientData), authenticator_data: b64(authData), signature: b64(signature) };
  }
}
