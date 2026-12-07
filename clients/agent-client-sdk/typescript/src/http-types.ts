export type ParseAs =
  | "auto"
  | "json"
  | "text"
  | "blob"
  | "arrayBuffer"
  | "formData"
  | "stream";
export type Style = "fields" | "data";

type ValueOf<T> = T extends Record<string, unknown> ? T[keyof T] : T;
type Parsed<T, P> = P extends "text"
  ? string
  : P extends "blob"
    ? Blob
    : P extends "arrayBuffer"
      ? ArrayBuffer
      : P extends "formData"
        ? FormData
        : P extends "stream"
          ? ReadableStream<Uint8Array> | null
          : ValueOf<T>;

export type HttpResult<
  D,
  E,
  Throw extends boolean,
  S extends Style,
  P extends ParseAs = "auto",
> = Promise<
  S extends "data"
    ? Parsed<D, P> | (Throw extends true ? never : undefined)
    :
        | {
            data: Parsed<D, P>;
            error?: undefined;
            request: Request;
            response: Response;
          }
        | (Throw extends true
            ? never
            : {
                data?: undefined;
                error: ValueOf<E>;
                request: Request;
                response: Response | undefined;
              })
>;

// Optional properties (including properties from a union or a spread) may be
// absent at runtime. In that case the effective value is the enclosing default.
export type Effective<O, K extends PropertyKey, F> = O extends unknown
  ? K extends keyof O
    ? Exclude<O[K], undefined> | (undefined extends O[K] ? F : never)
    : F
  : never;

export type Supplied<K extends PropertyKey, V, F> = [F] extends [V]
  ? { [Key in K]?: V }
  : { [Key in K]: V };
