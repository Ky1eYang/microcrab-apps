import { test, expect } from "@playwright/test";
import { inspectOpenSshPrivateKey } from "../src/client/ssh-local-store";

function encodeOpenSshHeader(cipher: string, kdf: string): string {
  const enc = new TextEncoder();
  const magic = enc.encode("openssh-key-v1\0");
  const c = enc.encode(cipher);
  const k = enc.encode(kdf);
  const buf = new Uint8Array(magic.length + 4 + c.length + 4 + k.length + 12);
  let off = 0;
  buf.set(magic, off);
  off += magic.length;
  const view = new DataView(buf.buffer);
  view.setUint32(off, c.length, false);
  off += 4;
  buf.set(c, off);
  off += c.length;
  view.setUint32(off, k.length, false);
  off += 4;
  buf.set(k, off);
  let bin = "";
  for (const b of buf) bin += String.fromCharCode(b);
  return `-----BEGIN OPENSSH PRIVATE KEY-----\n${btoa(bin)}\n-----END OPENSSH PRIVATE KEY-----`;
}

test("inspectOpenSshPrivateKey enforces Policy 2A distinction between plaintext and encrypted keys", () => {
  const plainOpenSsh = encodeOpenSshHeader("none", "none");
  expect(inspectOpenSshPrivateKey(plainOpenSsh)).toEqual({
    valid: true,
    encrypted: false,
    reason: "plaintext_key",
  });

  const encOpenSsh = encodeOpenSshHeader("aes256-ctr", "bcrypt");
  expect(inspectOpenSshPrivateKey(encOpenSsh)).toEqual({
    valid: true,
    encrypted: true,
  });

  const encPkcs8 =
    "-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIF\n-----END ENCRYPTED PRIVATE KEY-----";
  expect(inspectOpenSshPrivateKey(encPkcs8)).toEqual({
    valid: true,
    encrypted: true,
  });

  const plainPkcs1 =
    "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQ\n-----END RSA PRIVATE KEY-----";
  expect(inspectOpenSshPrivateKey(plainPkcs1)).toEqual({
    valid: true,
    encrypted: false,
    reason: "plaintext_key",
  });

  expect(inspectOpenSshPrivateKey("")).toEqual({
    valid: false,
    encrypted: false,
    reason: "empty",
  });
  expect(inspectOpenSshPrivateKey("not a private key")).toEqual({
    valid: false,
    encrypted: false,
    reason: "unrecognized_format",
  });
});
