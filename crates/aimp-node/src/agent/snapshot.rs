use aimp_model::resolve_scoped_path;
use aimp_proto::{
    encode_base64, excluded_workspace_component, WorkspaceFile, WorkspaceImage,
    MAX_WORKSPACE_BYTES, MAX_WORKSPACE_DEPTH, MAX_WORKSPACE_FILES,
};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Restore only into a newly-created directory. A failed attempt cannot leave files
/// in a later attempt, and a new version can represent deletions without a merge.
pub(super) struct Checkout {
    directory: TempDir,
    attempt: u32,
}

impl Checkout {
    pub(super) async fn restore(root: PathBuf, image: WorkspaceImage) -> Result<Self, String> {
        tokio::task::spawn_blocking(move || Self::unpack(&root, image))
            .await
            .map_err(|_| "workspace restore interrupted".to_string())?
    }

    fn unpack(root: &Path, image: WorkspaceImage) -> Result<Self, String> {
        let decoded = image.decode()?;
        let directory = tempfile::Builder::new()
            .prefix("checkout-")
            .tempdir_in(root)
            .map_err(|_| "cannot create temporary workspace")?;
        for (file, bytes) in image.files.iter().zip(decoded) {
            let path = resolve_scoped_path(directory.path(), &file.path)?;
            fs::create_dir_all(path.parent().ok_or("invalid workspace path")?)
                .map_err(|_| "cannot create workspace directories")?;
            let mut target =
                fs::File::create_new(&path).map_err(|_| "cannot create workspace file")?;
            target
                .write_all(&bytes)
                .map_err(|_| "cannot write workspace file")?;
            #[cfg(unix)]
            if file.executable {
                use std::os::unix::fs::PermissionsExt;
                target
                    .set_permissions(fs::Permissions::from_mode(0o700))
                    .map_err(|_| "cannot set workspace file permissions")?;
            }
        }
        Ok(Self {
            directory,
            attempt: image.attempt,
        })
    }

    pub(super) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(super) async fn capture(self) -> Result<WorkspaceImage, String> {
        tokio::task::spawn_blocking(move || self.pack())
            .await
            .map_err(|_| "workspace capture interrupted".to_string())?
    }

    fn pack(&self) -> Result<WorkspaceImage, String> {
        let mut files = Vec::new();
        let mut remaining = MAX_WORKSPACE_BYTES;
        let root = self.path();
        let canonical = root.canonicalize().map_err(|_| "workspace disappeared")?;
        let mut dirs = vec![(String::new(), 0usize)];
        let mut entries = 0;
        while let Some((prefix, depth)) = dirs.pop() {
            let dir = resolve_scoped_path(root, &prefix)?;
            let meta = fs::symlink_metadata(&dir).map_err(|_| "cannot inspect workspace")?;
            if is_link(&meta) || !meta.is_dir() {
                return Err("workspace directory was replaced".into());
            }
            for entry in fs::read_dir(dir).map_err(|_| "cannot enumerate workspace")? {
                let entry = entry.map_err(|_| "cannot inspect workspace entry")?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "workspace file name is not UTF-8")?;
                if excluded_workspace_component(&name) {
                    continue;
                }
                entries += 1;
                if entries > 4096 || depth >= MAX_WORKSPACE_DEPTH || name.contains('\\') {
                    return Err(
                        "workspace tree is too large or contains a non-portable name".into(),
                    );
                }
                let path = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                let meta = fs::symlink_metadata(entry.path())
                    .map_err(|_| "cannot inspect workspace file")?;
                if is_link(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    dirs.push((path, depth + 1));
                    continue;
                }
                if !meta.is_file() {
                    continue;
                }
                if files.len() >= MAX_WORKSPACE_FILES || meta.len() > remaining as u64 {
                    return Err("workspace exceeds 256 files or 4 MiB".into());
                }
                let source = resolve_scoped_path(root, &path)?;
                if !source
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(&canonical))
                {
                    return Err("workspace file outside checkout".into());
                }
                let mut bytes = Vec::new();
                fs::File::open(source)
                    .map_err(|_| "cannot open workspace file")?
                    .take(remaining as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "cannot read workspace file")?;
                remaining = remaining
                    .checked_sub(bytes.len())
                    .ok_or("workspace exceeds 4 MiB")?;
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                files.push(WorkspaceFile {
                    path,
                    executable,
                    content_base64: encode_base64(&bytes),
                });
            }
        }
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let image = WorkspaceImage {
            attempt: self.attempt,
            files,
        };
        image.decode()?;
        Ok(image)
    }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty() -> WorkspaceImage {
        WorkspaceImage {
            attempt: 1,
            files: Vec::new(),
        }
    }

    #[tokio::test]
    async fn transfer_binary_files_and_deletions_without_merging_local_state() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let checkout = Checkout::unpack(first.path(), empty()).unwrap();
        fs::create_dir(checkout.path().join("docs")).unwrap();
        fs::write(checkout.path().join("docs/test.bin"), [0u8, 128, 255]).unwrap();
        fs::write(checkout.path().join(".ENV.local"), b"excluded").unwrap();
        fs::create_dir(checkout.path().join(".ssh")).unwrap();
        fs::write(checkout.path().join(".ssh/config"), b"excluded").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(first.path(), checkout.path().join("outside")).unwrap();
        let image = checkout.capture().await.unwrap();
        assert_eq!(image.files.len(), 1);
        fs::write(second.path().join("local.txt"), b"not in the project").unwrap();
        let next = Checkout::restore(second.path().to_owned(), image)
            .await
            .unwrap();
        let binary = next.path().join("docs/test.bin");
        assert_eq!(fs::read(&binary).unwrap(), [0u8, 128, 255]);
        assert!(!next.path().join("local.txt").exists());
        fs::remove_file(binary).unwrap();
        assert!(next.capture().await.unwrap().files.is_empty());
        assert_eq!(
            fs::read(second.path().join("local.txt")).unwrap(),
            b"not in the project"
        );
    }

    #[test]
    fn reject_invalid_paths_aliases_and_oversize_without_partial_snapshot() {
        let root = tempfile::tempdir().unwrap();
        for paths in [
            vec!["../outside"],
            vec!["C:/demo"],
            vec!["test\\file"],
            vec![".env"],
            vec!["docs/secret.pem"],
            vec!["src/App", "src/app"],
            vec!["A/x", "a/y"],
            vec!["file", "file/child"],
            vec!["dir/child", "dir"],
            vec!["x", "x"],
        ] {
            let mut image = empty();
            for path in paths {
                image.files.push(WorkspaceFile {
                    path: path.to_owned(),
                    content_base64: String::new(),
                    executable: false,
                });
            }
            assert!(Checkout::unpack(root.path(), image).is_err());
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        }
        let checkout = Checkout::unpack(root.path(), empty()).unwrap();
        fs::write(
            checkout.path().join("big"),
            vec![0u8; MAX_WORKSPACE_BYTES + 1],
        )
        .unwrap();
        assert!(checkout.pack().is_err());
    }
}
