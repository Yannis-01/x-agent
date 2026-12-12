use super::*;

#[test]
fn only_regular_media_files_without_aliases_are_served() {
    let home = tempfile::tempdir().unwrap();
    let path = home
        .path()
        .join("projects/project/session/media/image/image.png");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![7u8; 2 * 1024 * 1024]).unwrap();
    assert_eq!(
        open_media(&path).unwrap().metadata().unwrap().len(),
        2 * 1024 * 1024
    );
    std::fs::hard_link(&path, home.path().join("alias")).unwrap();
    assert!(open_media(&path).is_err());
    assert!(open_media(path.parent().unwrap()).is_err());
    #[cfg(unix)]
    {
        let link = path.with_file_name("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_media(&link).is_err());
    }
}
