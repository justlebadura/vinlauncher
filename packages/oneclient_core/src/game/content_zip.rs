//! Exporting a cluster's content folder as a plain `.zip` of its files, so the
//! jars of a modpack can be pulled into another launcher

use std::path::Path;

use futures_lite::AsyncWriteExt;
use oneclient_cluster::Cluster;
use oneclient_common::domain::ContentType;
use oneclient_common::paths;
use tokio::io::AsyncReadExt;

use crate::LauncherResult;

const COPY_CHUNK: usize = 256 * 1024;

/// Zips every regular file directly inside `dir` into `dest`, flat by file name.
/// Subdirectories (folder packs) are skipped. Returns the number of files written.
pub async fn export_folder_zip(dir: &Path, dest: &Path) -> LauncherResult<u32> {
    let file = tokio::fs::File::create(dest).await?;
    let mut writer = async_zip::tokio::write::ZipFileWriter::with_tokio(file);
    let mut count = 0u32;

    let mut entries = tokio::fs::read_dir(dir).await.map_err(|err| missing_dir(dir, err))?;
    while let Some(entry) = entries.next_entry().await.map_err(|err| missing_dir(dir, err))? {
        // follow symlinks: cluster content is symlinked into the package store
        let Ok(meta) = tokio::fs::metadata(entry.path()).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        // record real unix permissions, or unzippers on other hosts extract
        // unreadable (000) files; default to rw-r--r--
        let mode = (std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777) as u16;
        let mode = if mode == 0 { 0o644 } else { mode };
        let builder = async_zip::ZipEntryBuilder::new(name.into(), async_zip::Compression::Stored)
            .unix_permissions(mode);
        let mut out = writer
            .write_entry_stream(builder)
            .await
            .map_err(zip_error)?;
        let mut source = tokio::fs::File::open(entry.path()).await?;
        let mut buffer = vec![0u8; COPY_CHUNK];
        loop {
            let read = source.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read]).await?;
        }
        out.close().await.map_err(zip_error)?;
        count += 1;
    }

    writer.close().await.map_err(zip_error)?;
    Ok(count)
}

/// async_zip errors surface as plain IO errors, matching how the file writes above behave
fn zip_error(error: async_zip::error::ZipError) -> std::io::Error {
    std::io::Error::other(error)
}

/// IO errors from scanning get the folder path attached, so a missing
/// content folder (or shared group) names itself instead of a bare `os error 2`
fn missing_dir(dir: &Path, err: std::io::Error) -> crate::LauncherError {
    if err.kind() == std::io::ErrorKind::NotFound {
        crate::game::error::GameError::ContentFolderMissing {
            path: dir.to_string_lossy().into_owned(),
        }
        .into()
    } else {
        err.into()
    }
}

/// Zips every file in the cluster's folder for `content_type` into `dest`.
///
/// Shared groups are followed: mods resolve through the symlink and global
/// types (resource packs, shaders) live at the group root when the cluster
/// shares them.
pub async fn export_content_zip(
    cluster: &Cluster,
    content_type: ContentType,
    dest: &Path,
) -> LauncherResult<u32> {
    // cluster_mods_dir already ends in `mods`; don't join it twice
    let root = if content_type == ContentType::Mod {
        paths::cluster_mods_dir(&cluster.folder_name)?
    } else if cluster.shares_content(content_type) {
        paths::cluster_shared_dir(&cluster.folder_name)?.join(content_type.folder_name())
    } else {
        cluster.dir()?.join(content_type.folder_name())
    };
    export_folder_zip(&root, dest).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn zips_every_top_level_file_flat_and_skips_folders() {
        let scratch = polyio::testing::ScratchDir::new("content-zip");
        let mods = scratch.path().join("mods");
        std::fs::create_dir(&mods).unwrap();
        std::fs::write(mods.join("a.jar"), b"a").unwrap();
        std::fs::write(mods.join("b.jar"), b"bb").unwrap();
        std::fs::create_dir(mods.join("nested")).unwrap();
        std::fs::write(mods.join("nested/c.jar"), b"c").unwrap();
        std::fs::write(scratch.path().join("real.jar"), b"symlinked").unwrap();
        std::os::unix::fs::symlink(scratch.path().join("real.jar"), mods.join("linked.jar")).unwrap();

        let dest = scratch.path().join("mods.zip");
        let count = export_folder_zip(&mods, &dest).await.unwrap();
        assert_eq!(count, 3);

        let reader = async_zip::tokio::read::fs::ZipFileReader::new(&dest)
            .await
            .unwrap();
        let mut names: Vec<String> = reader
            .file()
            .entries()
            .iter()
            .map(|entry| String::from_utf8_lossy(entry.filename().as_bytes()).to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a.jar", "b.jar", "linked.jar"]);
    }
}
