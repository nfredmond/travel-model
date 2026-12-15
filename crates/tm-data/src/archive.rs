//! Small helpers for reading zip archives.

use std::io::{Read, Seek};

/// Member names that decode as text, in archive order.
pub(crate) fn member_names<R: Read + Seek>(zip: &zip::ZipArchive<R>) -> Vec<String> {
    zip.file_names()
        .filter_map(|r| r.ok().map(|c| c.into_owned()))
        .collect()
}

/// The first member whose lowercase name ends with `ext`.
pub(crate) fn find_member<R: Read + Seek>(zip: &zip::ZipArchive<R>, ext: &str) -> Option<String> {
    member_names(zip)
        .into_iter()
        .find(|n| n.to_ascii_lowercase().ends_with(ext))
}
