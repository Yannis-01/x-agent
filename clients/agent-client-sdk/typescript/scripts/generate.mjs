import { specializeResources } from "./resource-types.mjs";
import { createClient } from "@hey-api/openapi-ts";
import { mkdir, copyFile } from "node:fs/promises";
for (const version of ["v1", "v2"]) {
  const input = "../../../contracts/openapi/openapi-" + version + ".json";
  await createClient({
    input,
    output: { path: "src/" + version + "/gen", clean: true },
    plugins: [
      "@hey-api/typescript",
      {
        name: "@hey-api/sdk",
        operations: {
          strategy: "single",
          containerName: version === "v1" ? "CodeAgentApi" : "CodeAgentApiV2",
          methods: "instance",
        },
        auth: false,
        paramsStructure: "flat",
        responseStyle: "data",
      },
      { name: "@hey-api/client-fetch", throwOnError: true },
    ],
  });
  await specializeResources("src/" + version + "/gen");
  if (version === "v2") {
    await mkdir("dist", { recursive: true });
    await copyFile(input, "dist/openapi.json");
  }
}
