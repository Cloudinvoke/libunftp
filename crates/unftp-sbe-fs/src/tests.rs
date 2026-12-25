use super::*;
use pretty_assertions::assert_eq;
use std::{fs::File, io::prelude::*};
use tokio::runtime::Runtime;
use unftp_core::auth::DefaultUser;

#[test]
fn fs_strip_prefixes() {
    assert_eq!(strip_prefixes(Path::new("foo/bar")), Path::new("foo/bar"));
    assert_eq!(strip_prefixes(Path::new("/foo/bar")), Path::new("foo/bar"));
    assert_eq!(strip_prefixes(Path::new("/")), Path::new("."));
}

#[test]
fn fs_stat() {
    let root = std::env::temp_dir();

    // Create a temp file and get it's metadata
    let file = tempfile::NamedTempFile::new_in(&root).unwrap();
    let path = file.path();
    let file = file.as_file();
    let meta = file.metadata().unwrap();

    // Create a filesystem StorageBackend with the directory containing our temp file as root
    let fs = Filesystem::new(&root).unwrap();

    // Since the filesystem backend is based on futures, we need a runtime to run it
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let filename = path.file_name().unwrap();
    let my_meta = rt.block_on(fs.metadata(&DefaultUser {}, filename)).unwrap();

    assert_eq!(meta.is_dir(), my_meta.is_dir());
    assert_eq!(meta.is_file(), my_meta.is_file());
    assert_eq!(meta.file_type().is_symlink(), my_meta.is_symlink());
    assert_eq!(meta.len(), my_meta.len());
    assert_eq!(meta.modified().unwrap(), my_meta.modified().unwrap());
}

#[test]
fn fs_list() {
    // Create a temp directory and create some files in it
    let root = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new_in(root.path()).unwrap();
    let path = file.path();
    let relpath = path.strip_prefix(root.path()).unwrap();
    let file = file.as_file();
    let meta = file.metadata().unwrap();

    // Create a filesystem StorageBackend with our root dir
    let fs = Filesystem::new(root.path()).unwrap();

    // Since the filesystem backend is based on futures, we need a runtime to run it
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let my_list = rt.block_on(fs.list(&DefaultUser {}, "/")).unwrap();

    assert_eq!(my_list.len(), 1);

    let my_fileinfo = &my_list[0];
    assert_eq!(my_fileinfo.path, relpath);
    assert_eq!(my_fileinfo.metadata.is_dir(), meta.is_dir());
    assert_eq!(my_fileinfo.metadata.is_file(), meta.is_file());
    assert_eq!(my_fileinfo.metadata.is_symlink(), meta.file_type().is_symlink());
    assert_eq!(my_fileinfo.metadata.len(), meta.len());
    assert_eq!(my_fileinfo.metadata.modified().unwrap(), meta.modified().unwrap());
}

/// A root with `hello.txt` (11 bytes) and `subdir`, links to both, a dangling link, and a link to
/// a file outside the root. Returns the root and the directory holding it.
#[cfg(unix)]
fn root_with_symlinks() -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::symlink;

    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    std::fs::create_dir_all(root.join("subdir")).unwrap();
    std::fs::write(root.join("hello.txt"), b"hello world").unwrap();
    std::fs::write(outer.path().join("outside.txt"), b"outside").unwrap();
    symlink("hello.txt", root.join("link_to_file")).unwrap();
    symlink("subdir", root.join("link_to_dir")).unwrap();
    symlink("missing.txt", root.join("dangling")).unwrap();
    symlink("../outside.txt", root.join("escaping")).unwrap();
    (outer, root)
}

#[cfg(unix)]
#[test]
fn fs_metadata_follows_symlinks_inside_the_root() {
    let (_outer, root) = root_with_symlinks();
    let fs = Filesystem::new(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    let file = rt.block_on(fs.metadata(&DefaultUser {}, "link_to_file")).unwrap();
    assert!(file.is_file());
    assert!(!file.is_symlink());
    assert_eq!(file.len(), 11);

    let dir = rt.block_on(fs.metadata(&DefaultUser {}, "link_to_dir")).unwrap();
    assert!(dir.is_dir());

    for link in ["dangling", "escaping"] {
        let err = rt.block_on(fs.metadata(&DefaultUser {}, link)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermanentFileNotAvailable, "{link}");
    }
}

#[cfg(unix)]
#[test]
fn fs_list_still_shows_symlinks_as_links() {
    let (_outer, root) = root_with_symlinks();
    let fs = Filesystem::new(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    let listing = rt.block_on(fs.list(&DefaultUser {}, "/")).unwrap();
    let link = listing.iter().find(|info| info.path == Path::new("link_to_file")).unwrap();
    assert!(link.metadata.is_symlink());
    assert_eq!(link.metadata.readlink(), Some(Path::new("hello.txt")));
}

#[cfg(unix)]
#[test]
fn fs_symlink_metadata_describes_the_link_itself() {
    let (_outer, root) = root_with_symlinks();
    let fs = Filesystem::new(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    for link in ["link_to_file", "link_to_dir", "dangling", "escaping"] {
        let meta = rt.block_on(fs.symlink_metadata(&DefaultUser {}, link)).unwrap();
        assert!(meta.is_symlink(), "{link}");
    }
    assert!(rt.block_on(fs.symlink_metadata(&DefaultUser {}, "hello.txt")).unwrap().is_file());
    let err = rt.block_on(fs.symlink_metadata(&DefaultUser {}, "missing.txt")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermanentFileNotAvailable);
}

/// Renaming a link moves the link and leaves its target as it was, whether the target is a file,
/// a directory, missing, or outside the root.
#[cfg(unix)]
#[test]
fn fs_rename_moves_symlinks_not_their_targets() {
    let (outer, root) = root_with_symlinks();
    let fs = Filesystem::new(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    for (link, target) in [
        ("link_to_file", "hello.txt"),
        ("link_to_dir", "subdir"),
        ("dangling", "missing.txt"),
        ("escaping", "../outside.txt"),
    ] {
        let renamed = format!("renamed_{link}");
        rt.block_on(fs.rename(&DefaultUser {}, link, renamed.as_str())).unwrap();
        assert_eq!(std::fs::read_link(root.join(&renamed)).unwrap(), Path::new(target), "{link}");
        std::fs::symlink_metadata(root.join(link)).expect_err(link);
    }
    assert_eq!(std::fs::read(root.join("hello.txt")).unwrap(), b"hello world");
    assert!(root.join("subdir").is_dir());
    assert_eq!(std::fs::read(outer.path().join("outside.txt")).unwrap(), b"outside");
}

/// Neither side of a rename may leave the root, including through a parent directory that is a
/// link to outside it.
#[cfg(unix)]
#[test]
fn fs_rename_stays_inside_the_root() {
    let (outer, root) = root_with_symlinks();
    std::os::unix::fs::symlink("..", root.join("up")).unwrap();
    let fs = Filesystem::new(&root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    for (from, to) in [
        ("link_to_file", "up/moved"),
        ("link_to_file", "../moved"),
        ("up/outside.txt", "stolen"),
        ("../outside.txt", "stolen"),
    ] {
        let err = rt.block_on(fs.rename(&DefaultUser {}, from, to)).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermanentFileNotAvailable, "{from} -> {to}");
    }
    assert!(std::fs::symlink_metadata(root.join("link_to_file")).unwrap().is_symlink());
    assert!(outer.path().join("outside.txt").is_file());
    assert!(!outer.path().join("moved").exists());
    assert!(!root.join("stolen").exists());
}

#[test]
fn fs_list_fmt() {
    // Create a temp directory and create some files in it
    let root = tempfile::tempdir().unwrap();
    let file = tempfile::NamedTempFile::new_in(root.path()).unwrap();
    let path = file.path();
    let relpath = path.strip_prefix(root.path()).unwrap();

    // Create a filesystem StorageBackend with our root dir
    let fs = Filesystem::new(root.path()).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let my_list = rt.block_on(fs.list_fmt(&DefaultUser {}, "/")).unwrap();

    let my_list = std::string::String::from_utf8(my_list.into_inner()).unwrap();

    assert!(my_list.contains(relpath.to_str().unwrap()));
}

#[test]
fn fs_get() {
    let root = std::env::temp_dir();

    let mut file = tempfile::NamedTempFile::new_in(&root).unwrap();
    let path = file.path().to_owned();

    // Write some data to our test file
    let data = b"Koen was here\n";
    file.write_all(data).unwrap();

    let filename = path.file_name().unwrap();
    let fs = Filesystem::new(&root).unwrap();

    // Since the filesystem backend is based on futures, we need a runtime to run it
    let rt = Runtime::new().unwrap();
    let mut my_file = rt.block_on(fs.get(&DefaultUser {}, filename, 0)).unwrap();
    let mut my_content = Vec::new();
    rt.block_on(async move {
        let r = tokio::io::copy(&mut my_file, &mut my_content).await;
        if r.is_err() {
            return Err(());
        }
        assert_eq!(data.as_ref(), &*my_content);
        Ok(())
    })
    .unwrap();
}

#[test]
fn fs_put() {
    let root = std::env::temp_dir();
    let orig_content = b"hallo";
    let fs = Filesystem::new(&root).unwrap();

    // Since the Filesystem StorageBackend is based on futures, we need a runtime to run them
    // to completion
    let rt = Runtime::new().unwrap();

    rt.block_on(fs.put(&DefaultUser {}, orig_content.as_ref(), "greeting.txt", 0))
        .expect("Failed to `put` file");

    let mut written_content = Vec::new();
    let mut f = File::open(root.join("greeting.txt")).unwrap();
    f.read_to_end(&mut written_content).unwrap();

    assert_eq!(orig_content, written_content.as_slice());
}

#[test]
fn fileinfo_fmt() {
    struct MockMetadata {}
    impl Metadata for MockMetadata {
        fn len(&self) -> u64 {
            5
        }
        fn is_empty(&self) -> bool {
            false
        }
        fn is_dir(&self) -> bool {
            false
        }
        fn is_file(&self) -> bool {
            true
        }
        fn is_symlink(&self) -> bool {
            false
        }
        fn modified(&self) -> Result<SystemTime> {
            Ok(std::time::SystemTime::UNIX_EPOCH)
        }
        fn uid(&self) -> u32 {
            0
        }
        fn gid(&self) -> u32 {
            0
        }
    }

    let dir = std::env::temp_dir();
    let meta = MockMetadata {};
    let fileinfo = Fileinfo {
        path: dir.to_str().unwrap(),
        metadata: meta,
    };
    let my_format = format!("{}", fileinfo);
    let basename = std::path::Path::new(&dir).file_name().unwrap().to_string_lossy();
    let format = format!("-rwxr-xr-x            1            0            0              5  Jan 01 1970 {}", basename);
    assert_eq!(my_format, format);
}

#[test]
fn fs_mkd() {
    let root = tempfile::TempDir::new().unwrap().keep();
    let fs = Filesystem::new(&root).unwrap();
    let new_dir_name = "bla";

    // Since the Filesystem StorageBackend is based on futures, we need a runtime to run them
    // to completion
    let rt = Runtime::new().unwrap();

    rt.block_on(fs.mkd(&DefaultUser {}, new_dir_name)).expect("Failed to mkd");

    let full_path = root.join(new_dir_name);
    let metadata = std::fs::symlink_metadata(full_path).unwrap();
    assert!(metadata.is_dir());
}

#[test]
fn fs_rename_file() {
    let root = tempfile::TempDir::new().unwrap().keep();
    let file = tempfile::NamedTempFile::new_in(&root).unwrap();
    let old_filename = file.path().file_name().unwrap().to_str().unwrap();
    let new_filename = "hello.txt";

    // Since the Filesystem StorageBackend is based on futures, we need a runtime to run them
    // to completion
    let rt = Runtime::new().unwrap();

    let fs = Filesystem::new(&root).unwrap();
    let r = rt.block_on(fs.rename(&DefaultUser {}, &old_filename, &new_filename));
    assert!(r.is_ok());

    let new_full_path = root.join(new_filename);
    assert!(std::fs::metadata(new_full_path).expect("new filename not found").is_file());

    let old_full_path = root.join(old_filename);
    std::fs::symlink_metadata(old_full_path).expect_err("Old filename should not exists anymore");
}

#[test]
fn fs_rename_dir() {
    let root = tempfile::TempDir::new().unwrap().keep();
    let dir = tempfile::TempDir::new_in(&root).unwrap();
    let old_dir = dir.path().file_name().unwrap().to_str().unwrap();
    let new_dir = "new-dir";

    // Since the Filesystem StorageBackend is based on futures, we need a runtime to run them
    // to completion
    let rt = Runtime::new().unwrap();

    let fs = Filesystem::new(&root).unwrap();
    let r = rt.block_on(fs.rename(&DefaultUser {}, &old_dir, &new_dir));
    assert!(r.is_ok());

    let new_full_path = root.join(new_dir);
    assert!(std::fs::metadata(new_full_path).expect("new directory not found").is_dir());

    let old_full_path = root.join(old_dir);
    std::fs::symlink_metadata(old_full_path).expect_err("Old directory should not exists anymore");
}

#[test]
fn fs_md5() {
    let root = std::env::temp_dir();
    const DATA: &str = "Some known content.";

    // Create a temp file with known content
    let file = tempfile::NamedTempFile::new_in(&root).unwrap();
    let filename = file.path().file_name().unwrap();
    let mut file = file.as_file();

    // Create a filesystem StorageBackend with the directory containing our temp file as root
    let fs = Filesystem::new(&root).unwrap();
    file.write_all(DATA.as_bytes()).unwrap();

    // Since the filesystem backend is based on futures, we need a runtime to run it
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

    let my_md5 = rt.block_on(fs.md5(&DefaultUser {}, filename)).unwrap();

    assert_eq!("ced0b2edc3ec36e8d914320cb0268359", my_md5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_leaves_out_entries_that_vanish_meanwhile() {
    let root = tempfile::TempDir::new().unwrap();
    for i in 0..200 {
        std::fs::write(root.path().join(format!("stays-{i}")), "").unwrap();
    }
    let fs = Filesystem::new(root.path()).unwrap();
    let path = root.path().join("comes-and-goes");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let busy = std::thread::spawn({
        let done = done.clone();
        move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                std::fs::write(&path, "").unwrap();
                std::fs::remove_file(&path).unwrap();
            }
        }
    });
    let mut listings = Vec::new();
    for _ in 0..200 {
        listings.push(fs.list(&DefaultUser {}, "/").await);
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    busy.join().unwrap();
    for listing in listings {
        let stays = listing
            .unwrap()
            .iter()
            .filter(|entry| entry.path.to_string_lossy().starts_with("stays-"))
            .count();
        assert_eq!(stays, 200);
    }
}
