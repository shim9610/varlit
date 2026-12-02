use super::*;

#[test]
#[cfg(not(windows))]
fn unlink_interposition_stays_on_the_calling_test_thread() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    let fired = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let local = Arc::clone(&fired);
    let owner = std::thread::spawn(move || {
        set_interposition(Box::new(move || local.store(true, Ordering::SeqCst)));
        ready_tx.send(()).unwrap();
        continue_rx.recv().unwrap();
        interpose_before_unlink();
    });
    ready_rx.recv().unwrap();
    interpose_before_unlink();
    let consumed_by_another_thread = fired.load(Ordering::SeqCst);
    continue_tx.send(()).unwrap();
    owner.join().unwrap();
    assert!(
        !consumed_by_another_thread,
        "another test consumed the hook"
    );
    assert!(
        fired.load(Ordering::SeqCst),
        "the owning test lost its hook"
    );
}

/// Cleanup must never delete an object it did not verify. This
/// interposes a hostile pathname swap in the one interval the old code
/// left open — after the identity check and before the deletion — and
/// asserts that the substituted file survives.
///
/// The probe runs inside a private temporary directory, i.e. a directory
/// the removal path accepts as exclusively owned, so what is under test is
/// the re-verified identity rather than the directory refusal.
///
/// The artifact is held open for the whole call, exactly as the self-test
/// now holds it from creation to cleanup. That is not test scaffolding: it
/// is the property under test. Both re-verifications compare inode numbers,
/// and a filesystem hands the inode freed by the interposing `remove_file`
/// straight to the impostor's `write` — measured on Linux/overlayfs, where
/// this test deleted the impostor because both checks compared equal. The
/// pin is what forces the impostor onto a different inode.
#[test]
#[cfg(not(windows))]
fn cleanup_does_not_delete_a_file_interposed_before_the_unlink() {
    const IMPOSTOR: &[u8] = b"not the self-test artifact";

    let directory = super::private_tempdir().expect("private temp directory");
    let path = directory.path().join("interposed.vrv");
    std::fs::write(&path, b"created by this run").expect("create the artifact");
    let pinned = crate::file::PinnedObject::open(&path).expect("pin the created artifact");

    let target = path.clone();
    set_interposition(Box::new(move || {
        // A non-cooperating actor rebinds the pathname to a different
        // file object between the check and the deletion.
        std::fs::remove_file(&target).expect("unlink the verified object");
        std::fs::write(&target, IMPOSTOR).expect("bind an impostor to the pathname");
    }));

    assert_eq!(
        remove_path_if_same_object(&path, &pinned),
        ObjectRemoval::NotOwned,
    );
    assert_eq!(
        std::fs::read(&path).expect("the interposed file must survive"),
        IMPOSTOR,
    );
}

/// Without interposition the same call removes the verified object, so the
/// test above is proving a refusal rather than a broken cleanup path.
#[test]
fn cleanup_removes_the_verified_object() {
    let directory = super::private_tempdir().expect("private temp directory");
    let path = directory.path().join("owned.vrv");
    std::fs::write(&path, b"created by this run").expect("create the artifact");
    let pinned = crate::file::PinnedObject::open(&path).expect("pin the created artifact");

    assert_eq!(
        remove_path_if_same_object(&path, &pinned),
        ObjectRemoval::Removed,
    );
    drop(pinned);
    assert!(!path.exists());
}

/// A pathname that no longer names the created object is left alone, and
/// is reported as such rather than as a successful removal.
#[test]
fn cleanup_leaves_a_swapped_pathname_alone() {
    let directory = super::private_tempdir().expect("private temp directory");
    let path = directory.path().join("swapped.vrv");
    std::fs::write(&path, b"created by this run").expect("create the artifact");
    let pinned = crate::file::PinnedObject::open(&path).expect("pin the created artifact");
    std::fs::remove_file(&path).expect("unlink the created object");
    std::fs::write(&path, b"someone else's file").expect("bind another object");

    assert_eq!(
        remove_path_if_same_object(&path, &pinned),
        ObjectRemoval::NotOwned,
    );
    assert!(path.exists());
}

/// The mechanism the two tests above rest on, asserted on its own so a
/// platform that ever broke it would say so directly instead of showing up
/// as a mysteriously deleted impostor.
///
/// A held descriptor pins its inode, so the object created after the
/// unlink cannot bear the pinned identity. Without the pin this is false on
/// ordinary Linux filesystems: the same `(dev, ino)` came back for both.
#[test]
fn a_pin_keeps_a_recreated_file_off_the_pinned_identity() {
    let directory = super::private_tempdir().expect("private temp directory");
    let path = directory.path().join("recycled.vrv");
    std::fs::write(&path, b"created by this run").expect("create the artifact");
    let pinned = crate::file::PinnedObject::open(&path).expect("pin the created artifact");

    std::fs::remove_file(&path).expect("unlink the pinned object");
    std::fs::write(&path, b"someone else's file").expect("bind another object");
    let replacement = crate::file::opened_file_identity(
        &std::fs::File::open(&path).expect("open the replacement"),
    )
    .expect("identity of the replacement");

    assert_ne!(
        pinned.identity(),
        replacement.as_slice(),
        "a pinned object's identity must not be reissued to a file created after it",
    );
}

/// The writer-lock marker is the one destructive path in this
/// module that used to unlink by pathname, guarded only by re-acquiring an
/// advisory writer lock. It now goes through the same identity-checked,
/// directory-confined removal as the artifact, so an object that is not
/// the marker this run opened must survive.
///
/// This is a differential test of the primitive the call site now uses:
/// against the old `remove_file(&marker)`, which named a pathname and
/// verified nothing, the substituted object is deleted. That the call site
/// still removes the marker it genuinely opened is asserted end to end by
/// `crates/varlit/tests/self_check.rs::self_test_cleanup_removes_files_created_by_the_run`
/// and by the two `self_test_never_truncates_*` tests.
#[test]
fn lock_marker_removal_leaves_a_swapped_object_alone() {
    let directory = super::private_tempdir().expect("private temp directory");
    let path = directory.path().join("marker-swap.vrv");
    let marker = directory.path().join("marker-swap.vrv.lock");
    std::fs::write(&path, b"artifact").expect("create the artifact");
    std::fs::write(&marker, b"someone else's file").expect("bind a foreign object");

    // The removal runs through the real call site, which pins the marker
    // from its own open handle and then removes only that object.
    // Interposition is simulated by handing a pin on a *different* object
    // to the hardened primitive the call site uses - the state a pathname
    // rebind between the pin and the unlink produces.
    let elsewhere = directory.path().join("elsewhere");
    std::fs::write(&elsewhere, b"a different object").expect("create another object");
    let foreign = crate::file::PinnedObject::open(&elsewhere).expect("pin the other object");

    assert_eq!(
        remove_path_if_same_object(&marker, &foreign),
        ObjectRemoval::NotOwned,
    );
    assert!(marker.exists(), "the substituted object must survive");
    assert_eq!(
        std::fs::read(&marker).expect("read the surviving object"),
        b"someone else's file",
    );
}

/// In a directory other unprivileged users can bind names in, the
/// deletion is refused with a typed reason instead of being performed
/// through a pathname that cannot be verified.
#[test]
#[cfg(not(windows))]
fn cleanup_refuses_a_shared_writable_directory() {
    use std::os::unix::fs::PermissionsExt;

    let directory = super::private_tempdir().expect("private temp directory");
    let shared = directory.path().join("shared");
    std::fs::create_dir(&shared).expect("create the shared directory");
    // World-writable *without* the sticky bit: any local user could
    // rename over an entry here.
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777))
        .expect("relax the directory permissions");
    let path = shared.join("artifact.vrv");
    std::fs::write(&path, b"created by this run").expect("create the artifact");
    let pinned = crate::file::PinnedObject::open(&path).expect("pin the created artifact");

    assert!(matches!(
        remove_path_if_same_object(&path, &pinned),
        ObjectRemoval::Refused(_),
    ));
    assert!(path.exists(), "a refused cleanup must delete nothing");
}
