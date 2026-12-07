import { createRequire } from "node:module";

export const sdkVersion: string = createRequire(import.meta.url)(
  "../package.json",
).version;
export const userAgent = "codeagent-sdk/" + sdkVersion;

const common =
  /^\/(?:file(?:\/(?:content|status))?|find(?:\/(?:file|symbol))?|vcs\/(?:status|diff(?:\/raw)?|apply)|provider(?:\/auth|\/[^/]+\/oauth\/(?:authorize|callback))?|config(?:\/providers)?|mcp(?:\/[^/]+(?:\/(?:auth(?:\/(?:callback|authenticate))?|connect|disconnect))?)?|(?:agent|command)(?:\/[^/]+(?:\/[^/]+)?)?|skill(?:\/[^/]+)?)$/;
const v2 = /^\/(?:hooks|(?:plugin|session)(?:\/[^/]+)?)$/;

export function usesDirectory(version: string, path: string) {
  return common.test(path) || (version === "v2" && v2.test(path));
}

export function persistentRequest(path: string) {
  return /^\/(?:event|global\/event|update\/download|(?:session\/)?[^/]+\/review\/[^/]+\/events|session\/[^/]+\/(?:command|diff|working-tree-diff|turn-diffs))$/.test(
    path,
  );
}
