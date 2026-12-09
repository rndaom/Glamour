import {
  AUTH_HEADER_PUBKEY,
  AUTH_HEADER_SIG,
  AUTH_HEADER_TS,
  AUTH_REPLAY_WINDOW_SECONDS,
  type AuthAction,
  buildAuthMessage,
  getHeaderWithLegacy,
  isHexOfLength,
  isValidSha256,
} from "./protocol";

const textEncoder = new TextEncoder();

export interface DeviceKeypair {
  publicKey: CryptoKey;
  privateKey: CryptoKey;
  pubKeyHex: string;
  deviceId: string;
}

export interface VerifySignedRequestParams {
  pubKeyHex: string;
  ts: number;
  sigHex: string;
  action: AuthAction;
  payloadSha256: string;
  expectedDeviceId?: string;
  nowSeconds?: number;
  replayWindowSeconds?: number;
}

export type AuthVerificationResult =
  | {
      ok: true;
      deviceId: string;
      pubKeyHex: string;
      ts: number;
    }
  | {
      ok: false;
      status: 400 | 401;
      error: string;
    };

export function hexToBytes(hex: string): Uint8Array<ArrayBuffer> | null {
  if (hex.length === 0 || hex.length % 2 !== 0 || !/^[0-9a-f]+$/i.test(hex)) {
    return null;
  }
  const out = new Uint8Array(new ArrayBuffer(hex.length / 2));
  for (let i = 0; i < out.length; i++) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

function toArrayBufferView(data: Uint8Array | ArrayBuffer | string): Uint8Array<ArrayBuffer> {
  if (typeof data === "string") {
    const encoded = textEncoder.encode(data);
    if (encoded.buffer instanceof ArrayBuffer) {
      return encoded as Uint8Array<ArrayBuffer>;
    }
    const copy = new Uint8Array(new ArrayBuffer(encoded.byteLength));
    copy.set(encoded);
    return copy;
  }
  if (data instanceof ArrayBuffer) {
    return new Uint8Array(data);
  }
  if (data.buffer instanceof ArrayBuffer) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  const copy = new Uint8Array(new ArrayBuffer(data.byteLength));
  copy.set(data);
  return copy;
}

export async function sha256Hex(data: Uint8Array | ArrayBuffer | string): Promise<string> {
  const bytes = toArrayBufferView(data);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return bytesToHex(new Uint8Array(digest));
}

export async function deriveDeviceId(pubKeyHex: string): Promise<string> {
  if (!isHexOfLength(pubKeyHex, 64)) {
    throw new Error("Invalid Ed25519 public key hex");
  }
  const pubKeyBytes = hexToBytes(pubKeyHex);
  if (!pubKeyBytes || pubKeyBytes.byteLength !== 32) {
    throw new Error("Invalid Ed25519 public key length");
  }
  return sha256Hex(pubKeyBytes);
}

export async function generateDeviceKeypair(): Promise<DeviceKeypair> {
  const pair = (await crypto.subtle.generateKey(
    { name: "Ed25519" },
    true,
    ["sign", "verify"],
  )) as CryptoKeyPair;
  const exported = (await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer;
  const rawPubKey = new Uint8Array(exported);
  const pubKeyHex = bytesToHex(rawPubKey);
  const deviceId = await sha256Hex(rawPubKey);
  return {
    publicKey: pair.publicKey,
    privateKey: pair.privateKey,
    pubKeyHex,
    deviceId,
  };
}

export async function signAuthMessage(
  privateKey: CryptoKey,
  ts: number,
  action: AuthAction,
  payloadSha256: string,
): Promise<string> {
  const message = buildAuthMessage(ts, action, payloadSha256);
  const signature = await crypto.subtle.sign(
    { name: "Ed25519" },
    privateKey,
    toArrayBufferView(message),
  );
  return bytesToHex(new Uint8Array(signature));
}

export async function buildSignedAuthHeaders(
  privateKey: CryptoKey,
  pubKeyHex: string,
  ts: number,
  action: AuthAction,
  payloadSha256: string,
): Promise<Record<string, string>> {
  const sig = await signAuthMessage(privateKey, ts, action, payloadSha256);
  return {
    [AUTH_HEADER_PUBKEY]: pubKeyHex.toLowerCase(),
    [AUTH_HEADER_TS]: String(ts),
    [AUTH_HEADER_SIG]: sig,
  };
}

export async function verifyEd25519Signature(
  pubKeyHex: string,
  message: string,
  sigHex: string,
): Promise<boolean> {
  if (!isHexOfLength(pubKeyHex, 64) || !isHexOfLength(sigHex, 128)) {
    return false;
  }
  const pubKeyBytes = hexToBytes(pubKeyHex);
  const sigBytes = hexToBytes(sigHex);
  if (!pubKeyBytes || pubKeyBytes.byteLength !== 32 || !sigBytes || sigBytes.byteLength !== 64) {
    return false;
  }

  try {
    const key = await crypto.subtle.importKey(
      "raw",
      pubKeyBytes,
      { name: "Ed25519" },
      false,
      ["verify"],
    );
    return await crypto.subtle.verify(
      { name: "Ed25519" },
      key,
      sigBytes,
      toArrayBufferView(message),
    );
  } catch {
    return false;
  }
}

export async function verifySignedRequest(
  params: VerifySignedRequestParams,
): Promise<AuthVerificationResult> {
  const {
    pubKeyHex,
    ts,
    sigHex,
    action,
    payloadSha256,
    expectedDeviceId,
    nowSeconds = Math.floor(Date.now() / 1000),
    replayWindowSeconds = AUTH_REPLAY_WINDOW_SECONDS,
  } = params;

  if (!Number.isInteger(ts) || ts <= 0) {
    return { ok: false, status: 401, error: "Invalid authentication timestamp" };
  }

  if (Math.abs(nowSeconds - ts) > replayWindowSeconds) {
    return { ok: false, status: 401, error: "Authentication timestamp outside replay window" };
  }

  if (!isHexOfLength(pubKeyHex, 64)) {
    return { ok: false, status: 401, error: "Invalid Ed25519 public key" };
  }

  if (!isHexOfLength(sigHex, 128)) {
    return { ok: false, status: 401, error: "Invalid Ed25519 signature format" };
  }

  if (!isValidSha256(payloadSha256)) {
    return { ok: false, status: 400, error: "Invalid payload SHA-256" };
  }

  const normalizedPubKey = pubKeyHex.toLowerCase();
  const deviceId = await deriveDeviceId(normalizedPubKey);

  if (expectedDeviceId !== undefined) {
    if (!isValidSha256(expectedDeviceId) || expectedDeviceId.toLowerCase() !== deviceId) {
      return { ok: false, status: 401, error: "Device ID does not match public key" };
    }
  }

  const message = buildAuthMessage(ts, action, payloadSha256.toLowerCase());
  const valid = await verifyEd25519Signature(normalizedPubKey, message, sigHex);
  if (!valid) {
    return { ok: false, status: 401, error: "Invalid Ed25519 signature" };
  }

  return {
    ok: true,
    deviceId,
    pubKeyHex: normalizedPubKey,
    ts,
  };
}

export type PrecheckAuthResult =
  | {
      ok: true;
      pubKeyHex: string;
      ts: number;
      sigHex: string;
      deviceId: string;
    }
  | {
      ok: false;
      status: 401;
      error: string;
    };

/**
 * Validates HTTP auth header syntax, replay window, and derives `deviceId`
 * BEFORE reading or buffering potentially large request bodies.
 */
export async function precheckHttpAuthHeaders(
  request: Request,
  nowSeconds = Math.floor(Date.now() / 1000),
  replayWindowSeconds = AUTH_REPLAY_WINDOW_SECONDS,
): Promise<PrecheckAuthResult> {
  const pubKeyHex = getHeaderWithLegacy(request.headers, AUTH_HEADER_PUBKEY)?.trim() ?? "";
  const tsRaw = getHeaderWithLegacy(request.headers, AUTH_HEADER_TS)?.trim() ?? "";
  const sigHex = getHeaderWithLegacy(request.headers, AUTH_HEADER_SIG)?.trim() ?? "";

  if (!pubKeyHex || !tsRaw || !sigHex) {
    return { ok: false, status: 401, error: "Missing Glamour authentication headers" };
  }

  if (!/^\d+$/.test(tsRaw)) {
    return { ok: false, status: 401, error: "Invalid X-Glamour-Ts header" };
  }

  const ts = Number.parseInt(tsRaw, 10);
  if (!Number.isInteger(ts) || ts <= 0) {
    return { ok: false, status: 401, error: "Invalid authentication timestamp" };
  }

  if (Math.abs(nowSeconds - ts) > replayWindowSeconds) {
    return { ok: false, status: 401, error: "Authentication timestamp outside replay window" };
  }

  if (!isHexOfLength(pubKeyHex, 64)) {
    return { ok: false, status: 401, error: "Invalid Ed25519 public key" };
  }

  if (!isHexOfLength(sigHex, 128)) {
    return { ok: false, status: 401, error: "Invalid Ed25519 signature format" };
  }

  const normalizedPubKey = pubKeyHex.toLowerCase();
  const deviceId = await deriveDeviceId(normalizedPubKey);

  return {
    ok: true,
    pubKeyHex: normalizedPubKey,
    ts,
    sigHex,
    deviceId,
  };
}

export async function verifyHttpRequestAuth(
  request: Request,
  action: AuthAction,
  payloadSha256: string,
  nowSeconds?: number,
  replayWindowSeconds?: number,
): Promise<AuthVerificationResult> {
  const pubKeyHex = getHeaderWithLegacy(request.headers, AUTH_HEADER_PUBKEY)?.trim() ?? "";
  const tsRaw = getHeaderWithLegacy(request.headers, AUTH_HEADER_TS)?.trim() ?? "";
  const sigHex = getHeaderWithLegacy(request.headers, AUTH_HEADER_SIG)?.trim() ?? "";

  if (!pubKeyHex || !tsRaw || !sigHex) {
    return { ok: false, status: 401, error: "Missing Glamour authentication headers" };
  }

  if (!/^\d+$/.test(tsRaw)) {
    return { ok: false, status: 401, error: "Invalid X-Glamour-Ts header" };
  }

  const ts = Number.parseInt(tsRaw, 10);
  return verifySignedRequest({
    pubKeyHex,
    ts,
    sigHex,
    action,
    payloadSha256,
    nowSeconds,
    replayWindowSeconds,
  });
}
