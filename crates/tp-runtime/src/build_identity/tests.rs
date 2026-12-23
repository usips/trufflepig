use super::*;

#[test]
fn a_build_id_read_after_replacement_describes_the_running_image() {
    tp_test_support::unlinked_executable::run_unlinked(
        "build_identity::tests::replaced_image_child_entry",
    );
}

#[test]
fn replaced_image_child_entry() {
    let Some(child) = tp_test_support::unlinked_executable::unlinked_child() else {
        return;
    };
    // The parent runs the binary this child was copied from.
    let parent = format!("/proc/{}/exe", std::os::unix::process::parent_id());
    let original = blake3::hash(&std::fs::read(parent).unwrap()).to_hex();
    let installed_path = child.root.with_file_name("copied-test-binary");
    assert!(!installed_path.exists());
    std::fs::write(&installed_path, b"a newer binary").unwrap();

    BuildIdentity::install_current_exe("1.2.3");
    let identity = BuildIdentity::current();
    assert!(identity.build_id.get().is_none(), "nothing read the id yet");
    assert_eq!(identity.build_id(), original.as_str());
    assert_eq!(identity.version(), "1.2.3");
}

#[test]
fn an_explicit_build_id_is_kept() {
    assert_eq!(BuildIdentity::new("0", "fixture").build_id(), "fixture");
}
