export * from "./v1/index.js";
export {
  CodeAgentApiV2,
  createCodeAgentClient as createCodeAgentClientV2,
  createCodeAgentDataClient as createCodeAgentDataClientV2,
  createCodeAgentFetchClient as createCodeAgentFetchClientV2,
} from "./v2/index.js";
export type {
  LogCallback,
  LogLevel,
  Message,
  MessageError,
} from "./support.js";
export { connect, type ConnectionOptions } from "./connection.js";
