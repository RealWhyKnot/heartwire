use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn staging_path(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file name"))?;
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut staged_name = OsString::from(".");
    staged_name.push(name);
    staged_name.push(format!(".{}.{sequence}.tmp", std::process::id()));
    Ok(path.with_file_name(staged_name))
}

pub(crate) fn write(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let staged = staging_path(path)?;
    if let Err(error) =
        std::fs::write(&staged, contents).and_then(|()| std::fs::rename(&staged, path))
    {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let root = std::env::temp_dir()
                .join(format!("heartwire-atomic-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Scratch(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn creates_parents_and_leaves_no_temp_file() {
        let scratch = Scratch::new("create");
        let target = scratch.0.join("nested").join("config.json");
        write(&target, b"first\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first\n");
        assert_eq!(entries(target.parent().unwrap()), vec!["config.json"]);
    }

    #[test]
    fn replaces_existing_file_without_leaving_temp_files() {
        let scratch = Scratch::new("replace");
        let target = scratch.0.join("entry.desktop");
        write(&target, b"old").unwrap();
        write(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(entries(&scratch.0), vec!["entry.desktop"]);
    }

    #[test]
    fn cleans_up_temp_file_when_rename_fails() {
        let scratch = Scratch::new("cleanup");
        let target = scratch.0.join("is-a-dir");
        std::fs::create_dir_all(&target).unwrap();
        assert!(write(&target, b"data").is_err());
        assert_eq!(entries(&scratch.0), vec!["is-a-dir"]);
    }

    #[test]
    fn rejects_path_without_file_name() {
        let err = write(Path::new(""), b"data").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
