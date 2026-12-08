import {
  createCipheriv,
  createDecipheriv,
  randomBytes,
  randomUUID,
  scrypt,
} from "node:crypto";
import { mkdir, open, readFile, rename, rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import { homedir } from "node:os";

type ErrorType =
  | "ENCRYPT_FAILED"
  | "DECRYPT_FAILED"
  | "INVALID_FORMAT"
  | "KEY_MISSING"
  | "STORAGE_ERROR"
  | "PLATFORM_UNSUPPORTED";
export class CryptoError extends Error {
  constructor(
    readonly type: ErrorType,
    message: string,
    cause?: unknown,
  ) {
    super(message, { cause });
    this.name = "CryptoError";
  }
}
const files = [
  "mapper/config.txt",
  "icons/base.svg",
  "mock-tools/get-message.js",
  "images/config-base.png",
] as const;
const missing = (e: unknown) => (e as NodeJS.ErrnoException)?.code === "ENOENT";

async function store<T>(action: (root: string) => Promise<T>, create: boolean) {
  const root = join(
    process.env.CODEAGENT3_CONFIG_DIR || join(homedir(), ".cac"),
    "secure",
  );
  try {
    if (create) await mkdir(root, { recursive: true, mode: 0o700 });
    const lock = await open(join(root, ".rust-sdk.lock"), "a+", 0o600).catch(
      (e) => {
        if (!create && missing(e)) return undefined;
        throw e;
      },
    );
    let release: (() => void) | undefined;
    try {
      if (lock) {
        const { lockStore } = await import("./store-lock.js");
        release = await lockStore(lock.fd, join(root, ".rust-sdk.lock"));
      }
      return await action(root);
    } finally {
      release?.();
      await lock?.close();
    }
  } catch (e) {
    if (e instanceof CryptoError) throw e;
    throw new CryptoError("STORAGE_ERROR", "Credential storage failed", e);
  }
}
async function entries(path: string): Promise<Record<string, string>> {
  let input: string;
  try {
    input = await readFile(path, "utf8");
  } catch (e) {
    if (missing(e)) return Object.create(null);
    throw e;
  }
  try {
    const record = JSON.parse(Buffer.from(input, "base64").toString());
    if (
      !record ||
      typeof record !== "object" ||
      Array.isArray(record) ||
      Object.values(record).some((v) => typeof v !== "string")
    )
      throw Error();
    return Object.assign(Object.create(null), record);
  } catch (e) {
    throw new CryptoError("INVALID_FORMAT", "Invalid credential map", e);
  }
}
async function save(path: string, record: Record<string, string>) {
  await mkdir(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = path + "." + randomUUID();
  const handle = await open(tmp, "wx", 0o600);
  try {
    try {
      await handle.writeFile(
        Buffer.from(JSON.stringify(record)).toString("base64"),
      );
      await handle.sync();
    } finally {
      await handle.close();
    }
    await rename(tmp, path);
  } finally {
    await rm(tmp, { force: true });
  }
}
async function keyFrom(salt: Buffer, a: Buffer, b: Buffer) {
  if (salt.length !== 16 || a.length !== 32 || b.length !== 16)
    throw new CryptoError("INVALID_FORMAT", "Invalid credential shards");
  const combined = Buffer.from(a);
  for (let i = 0; i < b.length; i++) combined[i] ^= b[i];
  try {
    return await new Promise<Buffer>((resolve, reject) =>
      scrypt(combined, salt, 32, { N: 16384, r: 1, p: 8 }, (err, key) =>
        err ? reject(err) : resolve(key),
      ),
    );
  } finally {
    combined.fill(0);
  }
}
async function dpapi(input: string, protect: boolean) {
  if (process.platform !== "win32") return;
  const { transform } = await import("./windows-crypto.js");
  return transform(input, protect);
}
function seal(key: Buffer, text: string) {
  const iv = randomBytes(16);
  const cipher = createCipheriv("aes-256-gcm", key, iv);
  const data = Buffer.concat([cipher.update(text, "utf8"), cipher.final()]);
  return [iv, cipher.getAuthTag(), data]
    .map((v) => v.toString("hex"))
    .join(":");
}
function unseal(key: Buffer, iv: Buffer, tag: Buffer, data: Buffer) {
  const cipher = createDecipheriv("aes-256-gcm", key, iv);
  cipher.setAuthTag(tag);
  return Buffer.concat([cipher.update(data), cipher.final()]).toString();
}
export async function encrypt(text: string) {
  if (!text) throw new CryptoError("ENCRYPT_FAILED", "Credential is empty");
  if (process.platform !== "win32") return encryptStored(text);
  try {
    const protectedText = await dpapi(text, true);
    if (protectedText) return protectedText;
  } catch {
    // An unavailable DPAPI provider falls back to the shared file format.
  }
  try {
    return await encryptStored(text);
  } catch {
    // Preserve the Windows SDK contract when both encryption providers fail.
    return text;
  }
}
async function encryptStored(text: string) {
  const id = randomUUID(),
    salt = randomBytes(16),
    a = randomBytes(32),
    b = randomBytes(16),
    key = await keyFrom(salt, a, b);
  try {
    const values = [
      salt.toString("base64"),
      a.toString("base64"),
      b.toString("base64"),
      seal(key, text),
    ];
    await store(async (root) => {
      const written: string[] = [];
      try {
        for (const [i, file] of files.entries()) {
          const path = join(root, file),
            record = await entries(path);
          record[id] = values[i];
          await save(path, record);
          written.push(path);
        }
      } catch (e) {
        for (const path of written) {
          const record = await entries(path);
          delete record[id];
          await save(path, record);
        }
        throw e;
      }
    }, true);
    return id;
  } finally {
    key.fill(0);
    a.fill(0);
    b.fill(0);
  }
}
function isWindowsBlob(id: string) {
  return process.platform === "win32" && /^[A-Za-z0-9+/]+={0,2}$/.test(id);
}

async function decryptWindowsBlob(id: string): Promise<string> {
  try {
    const plain = await dpapi(id, false);
    if (plain !== undefined) return plain;
  } catch (cause) {
    throw new CryptoError(
      "DECRYPT_FAILED",
      "Windows credential decryption failed",
      cause,
    );
  }
  throw new CryptoError(
    "DECRYPT_FAILED",
    "Windows credential decryption failed",
  );
}

export async function decrypt(id: string) {
  if (!id) throw new CryptoError("DECRYPT_FAILED", "Credential ID is required");
  if (isWindowsBlob(id)) return decryptWindowsBlob(id);
  return store(async (root) => {
    const [salt, a, b, encoded] = await Promise.all(
      files.map(async (file) => {
        const value = (await entries(join(root, file)))[id];
        if (value === undefined)
          throw new CryptoError("KEY_MISSING", "Credential is missing");
        return value;
      }),
    );
    if (!/^[0-9a-f]{32}:[0-9a-f]{32}:(?:[0-9a-f]{2})*$/i.test(encoded))
      throw new CryptoError("INVALID_FORMAT", "Invalid credential ciphertext");
    const [iv, tag, data] = encoded
      .split(":")
      .map((v) => Buffer.from(v, "hex"));
    const derive = () =>
      keyFrom(
        Buffer.from(salt, "base64"),
        Buffer.from(a, "base64"),
        Buffer.from(b, "base64"),
      );
    const key = await derive();
    try {
      try {
        return unseal(key, iv, tag, data);
      } catch {
        // The historical SDK used the same r=1,p=8 profile as today's default.
      }
      const legacyKey = await derive();
      let text: string;
      try {
        text = unseal(legacyKey, iv, tag, data);
      } catch (error) {
        throw new CryptoError(
          "DECRYPT_FAILED",
          "Credential decryption failed",
          error,
        );
      } finally {
        legacyKey.fill(0);
      }
      const path = join(root, files[3]),
        record = await entries(path);
      record[id] = seal(key, text);
      await save(path, record);
      return text;
    } finally {
      key.fill(0);
    }
  }, false);
}
export async function clean(id: string) {
  if (!id) throw new CryptoError("STORAGE_ERROR", "Credential ID is required");
  if (process.platform === "win32") return;
  await store(async (root) => {
    for (const file of [...files].reverse()) {
      const path = join(root, file),
        record = await entries(path);
      if (Object.hasOwn(record, id)) {
        delete record[id];
        await save(path, record);
      }
    }
    const legacy = join(root, "request-utils/base.js"),
      record = await entries(legacy);
    if (Object.hasOwn(record, id)) {
      delete record[id];
      await save(legacy, record);
    }
  }, false);
}
export async function exists(id: string) {
  if (!id) return false;
  if (isWindowsBlob(id)) {
    try {
      await decryptWindowsBlob(id);
      return true;
    } catch {
      return false;
    }
  }
  return store(
    async (root) => Object.hasOwn(await entries(join(root, files[3])), id),
    false,
  );
}
export const cryptoUtil = Object.freeze({ encrypt, decrypt, clean, exists });
