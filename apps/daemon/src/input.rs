use crate::Failure;
use std::{fs::File, io::Read, path::Path};
pub(crate) use terminal_runtime::input::Object;

pub(crate) fn read_limited(path: &Path, limit: usize, overflow: &str) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() > limit {
        return Err(format!("{}: {overflow}", path.display()).into());
    }
    Ok(bytes)
}
