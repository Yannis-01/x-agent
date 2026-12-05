use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::memory::MemoryFilesQuery;
use core_wire::responses::memory::MemoryFilesResponse200;

/// `GET /memory/files` — List memory files for a directory.
pub const MEMORY_FILES: Contract = Contract {
    id: "memory.files",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::Void,
    responseType: "MemoryFileArray",
    method: "GET",
    path: "/memory/files",
    tags: &["memory"],
    summary: "List memory files for a directory",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("memory:read"),
    },
    paramsSchema: None,
    querySchema: Some(Schema::derived::<MemoryFilesQuery>()),
    response: Response {
        kind: "json",
        status: 200,
        description: "Memory file list (Managed/User/Project/Local/AutoMem)",
        schema: Some(Schema::derived::<MemoryFilesResponse200>()),
    },
    capability: Capability {
        resource: "memory",
        action: "list",
    },
};
