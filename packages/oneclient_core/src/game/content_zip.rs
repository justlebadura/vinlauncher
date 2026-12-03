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

    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let Ok(meta) = entry.metadata().await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let builder = async_zip::ZipEntryBuilder::new(name.into(), async_zip::Compression::Stored);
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
    let root = if content_type == ContentType::Mod {
        paths::cluster_mods_dir(&cluster.folder_name)?
    } else if cluster.shares_content(content_type) {
        paths::cluster_shared_dir(&cluster.folder_name)?
    } else {
        cluster.dir()?
    };
    export_folder_zip(&root.join(content_type.folder_name()), dest).await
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

        let dest = scratch.path().join("mods.zip");
        let count = export_folder_zip(&mods, &dest).await.unwrap();
        assert_eq!(count, 2);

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
        assert_eq!(names, ["a.jar", "b.jar"]);
    }
}
