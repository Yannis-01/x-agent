use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::memory::MemoryFilesDeleteBody;
use core_wire::responses::memory::MemoryFilesDeleteResponse200;

/// `DELETE /memory/files` — Delete a memory file.
pub const MEMORY_FILES_DELETE: Contract = Contract {
    id: "memory.files.delete",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<MemoryFilesDeleteBody>("MemoryFileDelete", true),
    responseType: "MemoryFilesDeleteResponse200",
    method: "DELETE",
    path: "/memory/files",
    tags: &["memory"],
    summary: "Delete a memory file",
    description: Some(
        "Deletes a memory file by path. Managed files are protected and cannot be deleted.",
    ),
    auth: Auth {
        kind: "scope",
        scope: Some("memory:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "Deletion result",
        schema: Some(Schema::derived::<MemoryFilesDeleteResponse200>()),
    },
    capability: Capability {
        resource: "memory",
        action: "delete",
    },
};
