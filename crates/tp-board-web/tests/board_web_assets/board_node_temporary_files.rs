use std::{
    env, io,
    path::{Path, PathBuf},
};

pub(crate) fn node_temporary_directory() -> io::Result<PathBuf> {
    let directory = env::var_os("TMPDIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(tp_test_support::scratch_parent);
    disk_directory(&directory)
}

fn disk_directory(directory: &Path) -> io::Result<PathBuf> {
    let ancestor = directory
        .ancestors()
        .find(|path| path.exists())
        .ok_or_else(|| io::Error::other("Node scratch directory has no existing ancestor"))?;
    if ancestor.canonicalize()?.starts_with("/tmp") {
        return Err(io::Error::other(
            "Node scratch files cannot use RAM-backed /tmp",
        ));
    }
    std::fs::create_dir_all(directory)?;
    directory.canonicalize()
}

#[test]
fn node_scratch_refuses_ram_backed_tmp() {
    if Path::new("/tmp").is_dir() {
        assert!(disk_directory(Path::new("/tmp")).is_err());
    }
}
