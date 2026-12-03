use crate::storage::ArtifactDirectory;
use std::{io, path::Path};
use tool_execution_contracts::services::{
    ArtifactFileStore, ArtifactFiles, ArtifactPublicationError, BeforeArtifactPublish,
    MAX_ARTIFACT_BYTES,
};
struct Directory(ArtifactDirectory);
impl ArtifactFileStore for Directory {
    fn save(
        &self,
        id: &str,
        content: &[u8],
        before: BeforeArtifactPublish<'_>,
    ) -> Result<(), ArtifactPublicationError> {
        self.0.save_with_permit(id, content, before)
    }
    fn matches(&self, id: &str, digest: &str) -> io::Result<bool> {
        self.0.matches(id, digest, MAX_ARTIFACT_BYTES)
    }
}
pub fn open_artifact_files(path: &Path) -> io::Result<ArtifactFiles> {
    Ok(ArtifactFiles::new(Directory(ArtifactDirectory::open(
        path,
    )?)))
}
pub fn open_existing_artifact_files(path: &Path) -> io::Result<ArtifactFiles> {
    Ok(ArtifactFiles::new(Directory(
        ArtifactDirectory::open_existing(path)?,
    )))
}
