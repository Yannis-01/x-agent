/** Independently optional path, query and JSON body inputs. */
export interface OperationArgs {
  path?: object;
  query?: object;
  body?: unknown;
}

const verbs = ["get", "post", "put", "patch", "delete", "head"] as const;
export function operationTarget(descriptor: unknown, args: OperationArgs) {
  if (!Array.isArray(descriptor) || descriptor.length !== 2)
    throw new TypeError("Invalid operation descriptor");
  const [method, template] = descriptor;
  const verb = verbs.find(v => v.toUpperCase() === method);
  if (!verb || typeof template !== "string" || !template.startsWith("/") ||
      template.startsWith("//") || /[?#%\\]/.test(template) ||
      template.split("/").some(s => s === "." || s === ".."))
    throw new TypeError("Invalid operation route");
  const url = template.replace(/\{([^{}]+)\}/g, (_, name: string) => {
    const value = args.path && Object.hasOwn(args.path, name) ? Reflect.get(args.path, name) : undefined;
    if (!["string", "number", "boolean"].includes(typeof value) || ["", ".", ".."].includes(String(value)))
      throw new TypeError("Invalid path parameter " + name);
    return encodeURIComponent(String(value));
  });
  return { verb, url };
}
