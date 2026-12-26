// oxlint-disable effecttsgo/node-builtin-import -- keys, signatures and key identifiers come from node:crypto.
import * as DateTime from "effect/DateTime";
import * as NodeCrypto from "node:crypto";
import * as NodeUtil from "node:util";

/**
 * The certificates of one thread's Docker endpoint on Windows. Docker clients authenticate only
 * with X.509, and Node signs but cannot encode it, so this writes the few DER structures needed:
 * an authority nobody keeps, and the one server and one client certificate it ever signs.
 */
export interface DockerCertificates {
  /** The authority's certificate: all either side trusts. */
  readonly ca: string;
  readonly server: { readonly cert: string; readonly key: string };
  readonly client: { readonly cert: string; readonly key: string };
}

const generateKeyPair = NodeUtil.promisify(NodeCrypto.generateKeyPair);
const newKeyPair = () => generateKeyPair("ec", { namedCurve: "P-256" });
type KeyPair = Awaited<ReturnType<typeof newKeyPair>>;

const VALID_YEARS = 10;
const DAY_MS = 24 * 60 * 60 * 1000;

function der(tag: number, ...parts: ReadonlyArray<Uint8Array>): Buffer {
  const body = Buffer.concat(parts);
  if (body.length < 0x80) return Buffer.concat([Buffer.from([tag, body.length]), body]);
  // The fewest bytes that hold it: Go refuses any other spelling.
  const length = Buffer.from(
    body.length > 0xff ? [body.length >> 8, body.length & 0xff] : [body.length],
  );
  return Buffer.concat([Buffer.from([tag, 0x80 | length.length]), length, body]);
}

const sequence = (...parts: ReadonlyArray<Uint8Array>) => der(0x30, ...parts);
const octets = (value: Uint8Array) => der(0x04, value);
const bits = (value: Uint8Array, unused = 0) => der(0x03, Buffer.from([unused]), value);
/** An object identifier from its encoded arcs. */
const oid = (arcs: string) => der(0x06, Buffer.from(arcs, "hex"));
const TRUE = der(0x01, Buffer.from([0xff]));

const ECDSA_WITH_SHA256 = sequence(oid("2a8648ce3d040302"));
const COMMON_NAME = oid("550403");
const SERVER_AUTH = oid("2b06010505070301");
const CLIENT_AUTH = oid("2b06010505070302");

const extension = (arcs: string, critical: boolean, value: Uint8Array) =>
  sequence(oid(arcs), ...(critical ? [TRUE] : []), octets(value));
const basicConstraints = (authority: boolean) =>
  extension("551d13", true, sequence(...(authority ? [TRUE] : [])));
/** keyCertSign for the authority, digitalSignature for the rest. */
const keyUsage = (authority: boolean) =>
  extension(
    "551d0f",
    true,
    authority ? bits(Buffer.from([0x04]), 2) : bits(Buffer.from([0x80]), 7),
  );
const LOOPBACK_ONLY = extension("551d11", false, sequence(der(0x87, Buffer.from([127, 0, 0, 1]))));

const nameOf = (commonName: string) =>
  sequence(der(0x31, sequence(COMMON_NAME, der(0x0c, Buffer.from(commonName, "utf8")))));
/** GeneralizedTime, `YYYYMMDDHHMMSSZ`. */
const timeOf = (ms: number) =>
  der(
    0x18,
    Buffer.from(
      `${DateTime.formatIso(DateTime.makeUnsafe(ms)).replace(/[-:T]/g, "").slice(0, 14)}Z`,
    ),
  );

const publicKeyInfo = (pair: KeyPair) => pair.publicKey.export({ type: "spki", format: "der" });
const keyIdentifier = (pair: KeyPair) =>
  NodeCrypto.createHash("sha256").update(publicKeyInfo(pair)).digest().subarray(0, 20);

function certificate(input: {
  readonly subject: string;
  readonly keys: KeyPair;
  readonly issuer: string;
  readonly issuerKeys: KeyPair;
  readonly nowMs: number;
  readonly extensions: ReadonlyArray<Buffer>;
}): string {
  const serial = NodeCrypto.randomBytes(16);
  // Positive, and never encoded with a leading zero.
  serial[0] = (serial[0]! & 0x7f) | 0x40;
  const signed = sequence(
    der(0xa0, der(0x02, Buffer.from([2]))),
    der(0x02, serial),
    ECDSA_WITH_SHA256,
    nameOf(input.issuer),
    sequence(
      // A day back, for a client whose clock is behind.
      timeOf(input.nowMs - DAY_MS),
      timeOf(input.nowMs + VALID_YEARS * 365 * DAY_MS),
    ),
    nameOf(input.subject),
    publicKeyInfo(input.keys),
    der(
      0xa3,
      sequence(
        ...input.extensions,
        extension("551d0e", false, octets(keyIdentifier(input.keys))),
        extension("551d23", false, sequence(der(0x80, keyIdentifier(input.issuerKeys)))),
      ),
    ),
  );
  const signature = NodeCrypto.sign("sha256", signed, input.issuerKeys.privateKey);
  const body = sequence(signed, ECDSA_WITH_SHA256, bits(signature)).toString("base64");
  return `-----BEGIN CERTIFICATE-----\n${body.replace(/.{64}(?!$)/g, "$&\n")}\n-----END CERTIFICATE-----\n`;
}

const pem = (pair: KeyPair) => pair.privateKey.export({ type: "pkcs8", format: "pem" }).toString();

export async function mintDockerCertificates(nowMs: number): Promise<DockerCertificates> {
  const [authority, server, client] = await Promise.all([newKeyPair(), newKeyPair(), newKeyPair()]);
  const issuer = "Noli Docker endpoint";
  const issued = (subject: string, keys: KeyPair, extensions: ReadonlyArray<Buffer>) =>
    certificate({ subject, keys, issuer, issuerKeys: authority, nowMs, extensions });
  return {
    ca: issued(issuer, authority, [basicConstraints(true), keyUsage(true)]),
    server: {
      cert: issued("Noli", server, [
        basicConstraints(false),
        keyUsage(false),
        extension("551d25", false, sequence(SERVER_AUTH)),
        LOOPBACK_ONLY,
      ]),
      key: pem(server),
    },
    client: {
      cert: issued("Noli thread", client, [
        basicConstraints(false),
        keyUsage(false),
        extension("551d25", false, sequence(CLIENT_AUTH)),
      ]),
      key: pem(client),
    },
  };
}
