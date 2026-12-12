use crate::{Auth, Response, SdkContract};
use core_wire::requests::memory::MemoryFilesQuery;
use core_wire::responses::memory::MemoryFilesResponse200;

/// `GET /memory/files` — List memory files for a directory.
pub const MEMORY_FILES: SdkContract = SdkContract::v2("memory.files")
    .get("/memory/files")
    .internal()
    .auth(Auth::scope("memory:read"))
    .query::<MemoryFilesQuery>()
    .tags(&["memory"])
    .capability("memory", "list")
    .summary("List memory files for a directory")
    .returns(Response::json::<MemoryFilesResponse200>(
        200,
        "MemoryFileArray",
        "Memory file list (Managed/User/Project/Local/AutoMem)",
    ));
