// Use the same file and whole-file lock as Rust's File::lock.
import koffi from "koffi";
import { setTimeout as wait } from "node:timers/promises";

const kernel =
  process.platform === "win32" ? koffi.load("kernel32.dll") : undefined;
const openFile = kernel?.func(
  "intptr_t __stdcall CreateFileW(str16,uint32_t,uint32_t,void *,uint32_t,uint32_t,void *)",
);
const lock = kernel?.func(
  "int __stdcall LockFileEx(intptr_t,uint32_t,uint32_t,uint32_t,uint32_t,void *)",
);
const close = kernel?.func("int __stdcall CloseHandle(intptr_t)");
const flock = kernel ? undefined : koffi.load(null).func("int flock(int,int)");

export async function lockStore(fd: number, path: string) {
  if (openFile && lock && close) {
    // Node file descriptors belong to Node's CRT. Open a native HANDLE directly.
    const handle = openFile(path, 0xc0000000, 7, null, 3, 0x80, null);
    if (BigInt(handle) === -1n) throw Error("Could not open credential lock");
    try {
      await new Promise<void>((resolve, reject) =>
        lock.async(
          handle,
          2,
          0,
          0xffffffff,
          0xffffffff,
          Buffer.alloc(32),
          (err: Error | null, ok: number) =>
            err || !ok
              ? reject(err ?? Error("Could not lock credential store"))
              : resolve(),
        ),
      );
    } catch (e) {
      close(handle);
      throw e;
    }
    return () => {
      close(handle);
    };
  }
  for (;;) {
    if (flock!(fd, 6) === 0) return () => {}; // LOCK_EX | LOCK_NB, released on fd close.
    const err = koffi.errno();
    if (err !== koffi.os.errno.EAGAIN && err !== koffi.os.errno.EINTR)
      throw Error("Could not lock credential store");
    await wait(10);
  }
}
