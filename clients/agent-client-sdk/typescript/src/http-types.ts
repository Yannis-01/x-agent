export type ParseAs =
  | "auto"
  | "json"
  | "text"
  | "blob"
  | "arrayBuffer"
  | "formData"
  | "stream";
export type Style = "fields" | "data";

type Digit = 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9;
type StatusCode = `${1 | 2 | 3 | 4 | 5}${Digit}${Digit}`;
type IsStatusKey<K> = K extends number
  ? number extends K ? true : IsStatusKey<`${K}`>
  : K extends StatusCode ? true : false;

// Only a nonempty map keyed by HTTP status codes represents alternate bodies.
type ResponseBody<T> = T extends object
  ? keyof T extends never
    ? T
    : IsStatusKey<keyof T> extends true
      ? T[keyof T]
      : T
  : T;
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
          : ResponseBody<T>;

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
                error: ResponseBody<E>;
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
