use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::memory::MemoryFilesDeleteBody;
use core_wire::responses::memory::MemoryFilesDeleteResponse200;

/// `DELETE /memory/files` — Delete a memory file.
pub const MEMORY_FILES_DELETE: SdkContract = SdkContract::v2("memory.files.delete")
    .delete("/memory/files")
    .internal()
    .auth(Auth::scope("memory:write"))
    .body(Body::required_json::<MemoryFilesDeleteBody>(
        "MemoryFileDelete",
    ))
    .tags(&["memory"])
    .capability("memory", "delete")
    .summary("Delete a memory file")
    .description(
        "Deletes a memory file by path. Managed files are protected and cannot be deleted.",
    )
    .returns(Response::json::<MemoryFilesDeleteResponse200>(
        200,
        "MemoryFilesDeleteResponse200",
        "Deletion result",
    ));
