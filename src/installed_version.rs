#[cfg(windows)]
pub(crate) const PRODUCT_DIR: &str = "Workbench";

#[cfg(windows)]
pub(crate) const DATA_DIR: &str = "YangmaoWorkbenchData";

pub(crate) fn version(value: &str) -> Option<[u32; 3]> {
    let mut parts = value.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty()
            || part.len() > 9
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

pub(crate) fn rollback_selection(value: &str) -> Option<(&str, &str)> {
    let mut lines = value.lines();
    let (stable, departed) = (lines.next()?, lines.next()?);
    (lines.next().is_none() && version(stable)? < version(departed)?).then_some((stable, departed))
}

#[cfg(windows)]
pub(crate) fn next_shell(
    versions: &std::path::Path,
    current: &str,
    selected: &str,
) -> Option<std::path::PathBuf> {
    if version(selected)? <= version(current)? {
        return None;
    }
    shell(versions, selected)
}

#[cfg(windows)]
pub(crate) fn rollback_shell(
    versions: &std::path::Path,
    current: &str,
    active: &str,
    record: &str,
) -> Option<std::path::PathBuf> {
    let (stable, departed) = rollback_selection(record)?;
    if active != stable
        || version(current)? <= version(stable)?
        || version(current)? > version(departed)?
    {
        return None;
    }
    shell(versions, stable)
}

#[cfg(windows)]
fn shell(versions: &std::path::Path, selected: &str) -> Option<std::path::PathBuf> {
    use std::{fs, os::windows::fs::MetadataExt};
    let dir = versions.join(selected);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0) {
        return None;
    }
    let shell = dir.join("yangmao-ops-shell.exe");
    fs::symlink_metadata(&shell)
        .is_ok_and(|m| m.is_file() && m.file_attributes() & 0x400 == 0)
        .then_some(shell)
}
