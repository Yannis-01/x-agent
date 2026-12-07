import koffi from "koffi";
const crypt = koffi.load("crypt32.dll");
const blob = koffi.pointer(koffi.struct({ size: "uint32_t", data: "void *" }));
const signature = [
  blob,
  "void *",
  "void *",
  "void *",
  "void *",
  "uint32_t",
  koffi.out(blob),
];
const encrypt = crypt.func("__stdcall", "CryptProtectData", "int", signature);
const decrypt = crypt.func("__stdcall", "CryptUnprotectData", "int", signature);
const free = koffi
  .load("kernel32.dll")
  .func("void * __stdcall LocalFree(void *)");

export function transform(value: string, protect: boolean) {
  const bytes = Buffer.from(value, protect ? "utf8" : "base64");
  const output = { data: null, size: 0 };
  try {
    const ok = (protect ? encrypt : decrypt)(
      { size: bytes.length, data: bytes },
      null,
      null,
      null,
      null,
      1,
      output,
    );
    if (!ok) return undefined;
    try {
      const view = Buffer.from(koffi.view(output.data, output.size));
      return view.toString(protect ? "base64" : "utf8");
    } finally {
      free(output.data);
    }
  } finally {
    bytes.fill(0);
  }
}
