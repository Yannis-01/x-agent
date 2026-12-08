// TS cannot infer trailing type arguments once a caller supplies a leading
// argument explicitly. Literal overloads keep that syntax and its result types.
// The inferred-options overload handles widened variables without claiming that
// an optional setting was actually supplied.
const parsers = [
  "auto",
  "json",
  "text",
  "blob",
  "formData",
  "arrayBuffer",
  "stream",
];
const quote = (s) => "'" + s + "'";
export function rawCalls(requiredMethod) {
  const base =
    "Omit<RequestOptions<D,ResponseStyle,boolean>,'method'>" +
    (requiredMethod ? " & {method:NonNullable<RequestOptions['method']>}" : "");
  const out = [
    `<D,E,T extends boolean,S extends ResponseStyle,P extends ParseAs>(options:${base} & {throwOnError:T;responseStyle:S;parseAs:P}):HttpResult<D,E,T,S,P>;`,
  ];
  // Generic order D,E,T,S,P is part of the public transport API. Use a
  // mandatory property when an explicit argument excludes the runtime default.
  for (const style of ["data", "fields", null]) {
    for (const parse of [...parsers, null]) {
      for (const flag of [true, false, null]) {
        const S = style ? quote(style) : "DS",
          P = parse ? quote(parse) : "DP",
          T = flag === null ? "DT" : String(flag);
        const opts = `{responseStyle${style ? "" : "?"}:${S};parseAs${parse ? "" : "?"}:${P};throwOnError${flag === null ? "?" : ""}:${T}}`;
        out.push(
          `<D=unknown,E=unknown>(options:${base} & ${opts}):HttpResult<D,E,${T},${S},${P}>;`,
        );
      }
    }
  }
  out.push(
    `<D=unknown,E=unknown,T extends boolean=DT,S extends ResponseStyle=DS,P extends ParseAs=DP>(options:${base} & Supplied<'throwOnError',T,DT> & Supplied<'responseStyle',S,DS> & Supplied<'parseAs',P,DP>):HttpResult<D,E,T,S,P>;`,
  );
  // Variable options may select any subset of the defaults. When D/E were
  // specified and the remaining options cannot be inferred, keep both outcomes.
  out.push(
    `<D=unknown,E=unknown,T extends boolean=boolean,S extends ResponseStyle=ResponseStyle,P extends ParseAs=ParseAs>(options:${base} & {throwOnError?:T;responseStyle?:S;parseAs?:P}):HttpResult<D,E,T|DT,S|DS,P|DP>;`,
  );
  return out.join("\n");
}

export function resourceCalls({ name, params, data, error, parameterAlias }) {
  const prefix = parameterAlias ? `parameters:${parameterAlias}, ` : "";
  const optionalPrefix = parameterAlias
    ? `parameters${params.startsWith("parameters?:") ? "?" : ""}:${parameterAlias}, `
    : "";
  const opts = "Options<never,boolean,ResponseStyle>";
  const result = (t, s, p) => `HttpResult<${data},${error},${t},${s},${p}>`;
  const signature = (generics, argumentList, returns) =>
    `    public ${name}<${generics}>(${argumentList}):${returns};`;
  const out = [
    signature(
      `const O extends ${opts} | undefined`,
      prefix + "options:O",
      result(
        "Effective<O,'throwOnError',DefaultThrow>",
        "Effective<O,'responseStyle','data'>",
        "Effective<O,'parseAs',DefaultParse>",
      ),
    ),
  ];
  for (const style of ["fields", "data", null]) {
    for (const parse of [...parsers, null]) {
      const s = quote(style ?? "data"),
        p = parse ? quote(parse) : "DefaultParse";
      const modes = `responseStyle${style ? "" : "?"}:${s};parseAs${parse ? "" : "?"}:${p}`;
      out.push(
        signature(
          "T extends boolean=DefaultThrow",
          prefix + `options:${opts} & {throwOnError:T;${modes}}`,
          result("T", s, p),
        ),
      );
      const optional = !style && !parse;
      out.push(
        signature(
          "T extends boolean=DefaultThrow",
          (optional ? optionalPrefix : prefix) +
            `options${optional ? "?" : ""}:${opts} & {throwOnError?:T;${modes}}`,
          result("T|DefaultThrow", s, p),
        ),
      );
    }
  }
  const generic =
    "T extends boolean=DefaultThrow,S extends ResponseStyle='data',P extends ParseAs=DefaultParse";
  out.push(
    signature(
      generic,
      prefix +
        `options:${opts} & Supplied<'throwOnError',T,DefaultThrow> & Supplied<'responseStyle',S,'data'> & Supplied<'parseAs',P,DefaultParse>`,
      result("T", "S", "P"),
    ),
  );
  out.push(
    signature(
      "T extends boolean=boolean,S extends ResponseStyle=ResponseStyle,P extends ParseAs=ParseAs",
      optionalPrefix +
        `options?:${opts} & {throwOnError?:T;responseStyle?:S;parseAs?:P}`,
      result("T|DefaultThrow", "S|'data'", "P|DefaultParse"),
    ),
  );
  return out.join("\n");
}
