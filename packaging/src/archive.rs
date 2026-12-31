//! Packs files into a `.zip` or `.tar.gz`. Dates and owners are fixed, so that
//! the same files give the same archive.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use zip::write::SimpleFileOptions;

use crate::Result;

#[cfg(test)]
mod tests;

/// One file of an archive.
pub struct Packed {
    /// Its name, without a folder.
    name: String,
    /// What is in it.
    data: Vec<u8>,
    /// Whether Linux may run it.
    executable: bool,
}

impl Packed {
    /// A file to read.
    pub fn file(name: String, data: Vec<u8>) -> Self {
        Self { name, data, executable: false }
    }

    /// A file to run.
    pub fn program(name: String, data: Vec<u8>) -> Self {
        Self { name, data, executable: true }
    }
}

/// Writes the archive, with all files in one folder. The name's ending says
/// which kind it is.
pub fn pack(path: &Path, folder: &str, files: &[Packed]) -> Result<()> {
    if path.extension().is_some_and(|e| e == "zip") { zip(path, folder, files) } else { tar_gz(path, folder, files) }
}

/// For Windows, which unpacks it without another program.
fn zip(path: &Path, folder: &str, files: &[Packed]) -> Result<()> {
    let options = SimpleFileOptions::default().compression_level(Some(9)).last_modified_time(zip::DateTime::default());
    let mut archive = zip::ZipWriter::new(File::create(path)?);
    for file in files {
        archive.start_file(format!("{folder}/{}", file.name), options)?;
        archive.write_all(&file.data)?;
    }
    archive.finish()?;
    Ok(())
}

/// For Linux: it keeps which files can be run.
fn tar_gz(path: &Path, folder: &str, files: &[Packed]) -> Result<()> {
    let mut archive = tar::Builder::new(GzEncoder::new(File::create(path)?, Compression::best()));
    for file in files {
        let mut header = tar::Header::new_ustar(); // date and owner are 0
        header.set_size(u64::try_from(file.data.len())?);
        header.set_mode(if file.executable { 0o755 } else { 0o644 });
        archive.append_data(&mut header, format!("{folder}/{}", file.name), file.data.as_slice())?;
    }
    archive.into_inner()?.finish()?;
    Ok(())
}
